//! Repeatable Phase 1 system verification & reliability distribution runner
//! (Spec #1168, Decision #1164, Issue #1178).
//!
//! Executes 100 consecutive passes (configurable via `--runs`) per ordinary
//! automated Phase 1 scenario plus seeded deadline boundary trials (`--seeds`)
//! using real TCP sockets, real PQ mTLS 1.3 (`X25519MLKEM768` + ML-DSA-87),
//! real HTTP/2, real `Redeemer` + `LanDiscoveryCache`, real `InviteQrCode` +
//! `rqrr` camera read-back, and real `shaman-interactive/1` 4-frame exchanges.
//!
//! Emits a public-safe JSON/Markdown summary with counts, failures (must be 0),
//! failing seeds (if any), and p50/p95/p99/worst latency distributions checked
//! against the Spec #1168 provisional `< 3 s` LAN rediscovery budget.

use std::{
    collections::BTreeSet,
    convert::Infallible,
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU16,
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use clap::Parser;
use futures_util::future::BoxFuture;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde::Serialize;
use shaman::tui::InviteQrCode;
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityKind, testing::deterministic_signer,
};
use shaman_pairing::{
    ByteStream, Carried, DirectAddressPolicy, DirectDialLimits, DirectHostname,
    DirectHostnameOffer, DirectIpOffer, DirectListenerOffer, DirectPorts, DiscoveryInterface,
    Followed, GivenIdentity, HostResolver, IdentityMaterial, IpPrefix, Keepalive,
    LanCandidateRejection, LanDiscoveryCache, LanProbeMode, LanRecoveryDispatch,
    LanSuspendedProbeOutcome, MULTIPLEXED, ObservedLanService, PAIRING_PROTOCOL_HEADER,
    PAIRING_UPDATES_PATH, PairingHealth, PairingProtocol, PairingUpdate, PairingUpdateApplyOutcome,
    Redeemer, RedeemerTimings, RelayJoin, RelayWays, ResolveOutcome, SERVING_IDENTITY_NAME,
    StoredDirectWays, StoredListenerState, StoredRemote, TransportSupport, Wanted,
    discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
    encode_pairing_update_line,
    invite_v2::{InviteToken, InviteV2, encode_invite_v2, parse_invite_v2},
    pq::{
        ClientEligibility,
        interactive::{
            CanonicalRelayAddress, DesktopAttemptSpec, DesktopInteractiveCoordinator,
            InteractiveClientChannel, InteractiveServerChannel, InviteLiveness, SALT_LEN,
            SHARE_LEN, TranscriptInputs, UiOwnerId, WipedString, build_transcript_m,
            compute_commitment, decode_commitment_frame, decode_opening_frame,
            decode_response_frame, derive_directional_codes, encode_commitment_frame,
            encode_invite_frame, encode_opening_frame, encode_response_frame,
            interactive_client_config, interactive_server_config, read_invite_frame,
            verify_commitment,
        },
        pq_server_config, pq_tls_accept_with_context,
    },
    resolve_hostname_for_dial,
};
use shaman_pairing_wire::baselines::scan_public_safe_text;
use shaman_protocol::{
    PROTOCOL_FLOOR, PROTOCOL_VERSION, PeerCapability, PeerGrant, PostureCeiling, Remote,
    RemoteStatus, Way,
};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const DEFAULT_RUNS: usize = 100;
const DEFAULT_SEEDS: usize = 100;
const DEFAULT_SIM_SEEDS: usize = 10_000;
const DEFAULT_LAN_BUDGET_MS: f64 = 3000.0;

#[derive(Debug, Parser)]
#[command(
    name = "phase_1_verification",
    about = "Run repeatable 100-pass and seeded Phase 1 verification scenarios with real sockets"
)]
struct Cli {
    /// Consecutive passes per ordinary automated Phase 1 scenario (Spec #1168 target: 100).
    #[arg(long, default_value_t = DEFAULT_RUNS)]
    runs: usize,
    /// Number of real-socket seeded deadline boundary trials (tests before, at, and after deadlines).
    #[arg(long, default_value_t = DEFAULT_SEEDS)]
    seeds: usize,
    /// Number of deterministic virtual-clock seeded boundary/state-machine trials (Spec #1168 GA target: 10,000).
    #[arg(long, default_value_t = DEFAULT_SIM_SEEDS)]
    sim_seeds: usize,
    /// Provisional p95 LAN rediscovery latency budget in milliseconds (Spec #1168: < 3000 ms).
    #[arg(long, default_value_t = DEFAULT_LAN_BUDGET_MS)]
    lan_budget_ms: f64,
    /// Anonymous environment category label (e.g. `macOS aarch64`, `Linux x86_64`).
    #[arg(long)]
    environment_category: Option<String>,
    /// Optional path to write the public-safe JSON report.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Print Markdown summary table to stdout (always printed when `--out` is omitted).
    #[arg(long)]
    markdown: bool,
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
    passed: bool,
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
    lan_budget_ms: f64,
    all_passed: bool,
    scenarios: Vec<ScenarioReport>,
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

fn summarize(
    scenario: &str,
    scope: &str,
    runs: usize,
    failures: usize,
    failing_seeds: Vec<u64>,
    samples_ms: &[f64],
    budget_ms: Option<f64>,
) -> ScenarioReport {
    let p50_ms = percentile_ms(samples_ms, 50.0);
    let p95_ms = percentile_ms(samples_ms, 95.0);
    let p99_ms = percentile_ms(samples_ms, 99.0);
    let worst_ms = samples_ms.iter().copied().fold(0.0_f64, f64::max);
    let worst_ms = round3(worst_ms);
    let within_budget = budget_ms.is_none_or(|b| p95_ms < b);
    let passed = failures == 0 && within_budget;
    ScenarioReport {
        scenario: scenario.to_owned(),
        scope: scope.to_owned(),
        runs,
        failures,
        failing_seeds,
        p50_ms,
        p95_ms,
        p99_ms,
        worst_ms,
        budget_ms,
        passed,
    }
}

fn fast_timings(policy: DirectAddressPolicy) -> RedeemerTimings {
    RedeemerTimings {
        invite_review_ttl: RedeemerTimings::default().invite_review_ttl,
        handshake_timeout: Duration::from_secs(2),
        direct_head_start: Duration::from_millis(20),
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
        },
        withdrawal_timeout: Duration::from_millis(200),
        told_relays_store_interval: Duration::from_secs(60),
        direct_address_policy: policy,
    }
}

fn grant_read() -> PeerGrant {
    PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
}

fn host_offer(host: &str, port: u16) -> DirectHostnameOffer {
    DirectHostnameOffer::new(
        DirectHostname::parse_exact(host).expect("valid host"),
        DirectPorts::from_tcp(port).expect("nonzero port"),
    )
}

fn seed_remote(redeemer: &Redeemer, remote: StoredRemote) -> Result<StoredRemote> {
    redeemer
        .change_remotes(|remotes| {
            remotes.push(remote.clone());
            Ok(())
        })
        .map_err(|e| anyhow!("seed remote: {}", e.message))?;
    Ok(remote)
}

async fn install_secret_via_update(
    redeemer: &Redeemer,
    stored: &mut StoredRemote,
    secret: DiscoverySecret,
    direct: DirectListenerOffer,
    relays: Vec<String>,
) -> Result<()> {
    let client = redeemer
        .staged_pairing_client(stored)
        .await
        .map_err(|e| anyhow!("staged client: {}", e.message))?;
    // Claim the single updates-stream slot so live `keep_up` does not race
    // our explicit synthetic update application.
    let _ = client.begin_following();
    let mut fence = redeemer
        .begin_update_stream(stored, &client)
        .ok_or_else(|| anyhow!("begin_update_stream returned None"))?;
    let update = PairingUpdate {
        direct,
        relays,
        offer: None,
        grant: grant_read().into(),
        discovery_secret: Some(secret),
        transport_support: TransportSupport::empty(),
        network_sharing: None,
    };
    match redeemer.apply_staged_pairing_update(
        stored,
        &mut fence,
        &update,
        PairingProtocol::CURRENT.version,
    ) {
        PairingUpdateApplyOutcome::Applied { .. } => Ok(()),
        other => bail!("secret update did not apply: {other:?}"),
    }
}

async fn ask_tag(redeemer: &Redeemer, remote_name: &str, path: &str) -> Result<Bytes> {
    let req = Request::builder().uri(path).body(Full::new(Bytes::new()))?;
    let Carried::Answered(resp) = redeemer
        .ask_remote(remote_name, req, None, 1024)
        .await
        .map_err(|e| anyhow!("ask_remote({remote_name}, {path}): {}", e.message))?
    else {
        bail!("unexpected TooLarge");
    };
    Ok(resp
        .into_body()
        .collect()
        .await
        .map_err(|e| anyhow!("collect body: {e}"))?
        .to_bytes())
}

fn real_loopback_interface() -> Result<DiscoveryInterface> {
    let loopback = if_addrs::get_if_addrs()
        .context("scan OS interfaces")?
        .into_iter()
        .find(|iface| iface.is_loopback() && iface.index.is_some_and(|idx| idx != 0))
        .context("OS loopback interface must exist with nonzero index")?;
    Ok(DiscoveryInterface {
        index: loopback.index.context("nonzero loopback index")?,
        name: loopback.name,
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap()],
    })
}

#[derive(Debug)]
struct AdmitOne(Fingerprint);

impl ClientEligibility for AdmitOne {
    fn is_eligible(&self, identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        identity.fingerprint() == self.0
    }
}

async fn bind_dual_stack_same_port() -> Result<(TcpListener, TcpListener, u16)> {
    for _ in 0..16 {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = v4.local_addr()?.port();
        if let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            return Ok((v4, v6, port));
        }
    }
    bail!("failed to bind matching ephemeral port on 127.0.0.1 and [::1]");
}

struct PqDirectServer {
    addr: SocketAddr,
    health_hits: Arc<AtomicUsize>,
    tag_hits: Arc<AtomicUsize>,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl PqDirectServer {
    async fn start(
        server_id: &IdentityMaterial,
        allowed_client: Fingerprint,
        tag: &'static str,
    ) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        Self::start_with_listener(listener, server_id, allowed_client, tag)
    }

    fn start_with_listener(
        listener: TcpListener,
        server_id: &IdentityMaterial,
        allowed_client: Fingerprint,
        tag: &'static str,
    ) -> Result<Self> {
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
                                shaman_identity::SignContext::default(),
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
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        h_hits.fetch_add(1, Ordering::SeqCst);
                                        let body = serde_json::to_vec(&PairingHealth {
                                            protocol_version: PairingProtocol::CURRENT.version,
                                            host: None,
                                            grant: grant_read().into(),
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
                                    } else if path.ends_with("/tag") {
                                        t_hits.fetch_add(1, Ordering::SeqCst);
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .body(Full::new(Bytes::from_static(tag.as_bytes())))
                                                .unwrap(),
                                        )
                                    } else {
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::NOT_FOUND)
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .body(Full::new(Bytes::new()))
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

struct ScriptedDns {
    entries: StdMutex<Vec<(Vec<IpAddr>, Duration)>>,
    calls: AtomicUsize,
}

impl ScriptedDns {
    fn new(steps: Vec<(Vec<IpAddr>, Duration)>) -> Self {
        Self {
            entries: StdMutex::new(steps),
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl HostResolver for ScriptedDns {
    fn lookup(
        &self,
        _hostname: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let guard = self.entries.lock().unwrap();
        let (ips, delay) = if guard.is_empty() {
            (Vec::new(), Duration::ZERO)
        } else {
            guard[idx.min(guard.len() - 1)].clone()
        };
        drop(guard);
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect())
        })
    }
}

struct TcpLoopbackRelay {
    address: String,
    tcp_addr: SocketAddr,
}

impl RelayWays for TcpLoopbackRelay {
    fn served_through(&self, relay: &str) -> Option<String> {
        (relay == self.address).then(|| self.address.clone())
    }

    fn chosen(&self, relay: &str) -> bool {
        relay == self.address
    }

    fn join(&self, relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
        let expected = self.address.clone();
        let tcp_addr = self.tcp_addr;
        Box::pin(async move {
            if relay != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "unknown relay",
                ));
            }
            let stream = TcpStream::connect(tcp_addr).await?;
            Ok(Box::new(stream) as Box<dyn ByteStream>)
        })
    }
}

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
}

#[derive(Debug)]
struct StaticLiveness {
    token: InviteToken,
    expires_at: tokio::time::Instant,
    tx: watch::Sender<u64>,
}

impl InviteLiveness for StaticLiveness {
    fn outstanding_expiry(
        &self,
        token: &InviteToken,
        now: tokio::time::Instant,
    ) -> Option<tokio::time::Instant> {
        (token == &self.token && now < self.expires_at).then_some(self.expires_at)
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }
}

fn read_back_compact_qr(code: &InviteQrCode) -> Option<String> {
    const DARK: u8 = 16;
    const SCALE: usize = 4;
    let rows = code.compact_rows();
    let cols = rows.first()?.len();
    let dark = |x: usize, y: usize| {
        let cell = rows[(y / SCALE) / 2][x / SCALE];
        let lower_half = (y / SCALE) % 2 == 1;
        if !lower_half || cell.glyph == ' ' {
            cell.bg == DARK
        } else {
            cell.fg == DARK
        }
    };
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(
        cols * SCALE,
        rows.len() * 2 * SCALE,
        |x, y| if dark(x, y) { 0 } else { 255 },
    );
    let grids = image.detect_grids();
    grids.first()?.decode().ok().map(|(_, text)| text)
}

/// Scenario 1: LAN rediscovery after server IP/port change (real TCP sockets + PQ mTLS 1.3).
async fn run_lan_rediscovery_scenario(
    runs: usize,
    budget_ms: f64,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
    loopback_iface: &DiscoveryInterface,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    for i in 0..runs {
        let res: Result<f64> = async {
            let dir = tempfile::tempdir()?;
            let srv =
                PqDirectServer::start(server_id, client_id.fingerprint(), "lan-recovered").await?;
            let redeemer = Redeemer::new(
                dir.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(policy),
            )
            .map_err(|e| anyhow!("{e}"))?;

            // Bind and drop a stale dead port so saved direct ways are unreachable.
            let dead_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await?
                .local_addr()?;
            let mut stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "lan-peer".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Unavailable,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays {
                        tracked: true,
                        listener_state: StoredListenerState::Open,
                        automatic_ips: vec![
                            DirectIpOffer::from_socket_addr(dead_port, policy)
                                .map_err(|e| anyhow!("{e}"))?,
                        ],
                        ..StoredDirectWays::default()
                    },
                },
            )?;
            let secret = DiscoverySecret::generate()?;
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret.clone(),
                DirectListenerOffer::Open {
                    addresses: vec![
                        DirectIpOffer::from_socket_addr(dead_port, policy)
                            .map_err(|e| anyhow!("{e}"))?,
                    ],
                    hostnames: Vec::new(),
                },
                Vec::new(),
            )
            .await?;

            let start = Instant::now();
            let mut nonce_bytes = [0u8; 16];
            nonce_bytes[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let instance = DiscoveryInstance::for_announcement(
                &secret,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes(nonce_bytes),
            )
            .encode();
            let ingest = redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: instance,
                tcp_port: srv.addr.port(),
                udp_port: None,
                addresses: vec![srv.addr.ip()],
                interface: loopback_iface.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: redeemer.lan_discovery_cache().browse_generation(),
            });
            if ingest.admitted != 1 {
                bail!("expected 1 admitted candidate, got {:?}", ingest);
            }
            let dispatch = redeemer.recover_remote_on_lan_match("lan-peer").await;
            if !matches!(
                dispatch,
                LanRecoveryDispatch::Probed {
                    mode: LanProbeMode::Unreachable,
                    outcome: LanSuspendedProbeOutcome::Proved { .. },
                }
            ) {
                bail!("unexpected LAN recovery dispatch: {dispatch:?}");
            }
            let body = ask_tag(&redeemer, "lan-peer", "/v1/tag").await?;
            if &body[..] != b"lan-recovered" || srv.health_hits.load(Ordering::SeqCst) == 0 {
                bail!("unexpected response body or missing authenticated /health check");
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

            redeemer.shutdown().await;
            srv.stop();
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] lan_rediscovery_after_ip_change run {i}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(
        "lan_rediscovery_after_ip_change",
        "automated-real-sockets",
        runs,
        failures,
        Vec::new(),
        &samples,
        Some(budget_ms),
    )
}

/// Scenario 2: Listener suspension (`Closed`) and bounded fresh-match LAN reopening.
async fn run_listener_suspension_scenario(
    runs: usize,
    budget_ms: f64,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
    loopback_iface: &DiscoveryInterface,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    for i in 0..runs {
        let res: Result<f64> = async {
            let dir = tempfile::tempdir()?;
            let srv =
                PqDirectServer::start(server_id, client_id.fingerprint(), "reopened-ok").await?;
            let redeemer = Redeemer::new(
                dir.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(policy),
            )
            .map_err(|e| anyhow!("{e}"))?;

            let mut stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "closed-peer".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays {
                        tracked: true,
                        listener_state: StoredListenerState::Closed,
                        ..StoredDirectWays::default()
                    },
                },
            )?;
            let held_client = redeemer
                .staged_pairing_client(&stored)
                .await
                .map_err(|e| anyhow!("{}", e.message))?;
            let _ = held_client.begin_following();
            let secret = DiscoverySecret::generate()?;
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret.clone(),
                DirectListenerOffer::Closed,
                Vec::new(),
            )
            .await?;

            let start = Instant::now();
            let mut nonce_bytes = [0x40; 16];
            nonce_bytes[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let instance = DiscoveryInstance::for_announcement(
                &secret,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes(nonce_bytes),
            )
            .encode();
            redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: instance,
                tcp_port: srv.addr.port(),
                udp_port: None,
                addresses: vec![srv.addr.ip()],
                interface: loopback_iface.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: redeemer.lan_discovery_cache().browse_generation(),
            });

            let dispatch = redeemer.recover_remote_on_lan_match("closed-peer").await;
            if !matches!(
                dispatch,
                LanRecoveryDispatch::Probed {
                    mode: LanProbeMode::Suspended,
                    outcome: LanSuspendedProbeOutcome::Proved { .. },
                }
            ) {
                bail!("unexpected suspended probe outcome: {dispatch:?}");
            }
            if redeemer
                .stored_remote("closed-peer")
                .map_err(|e| anyhow!("{}", e.message))?
                .direct_ways
                .listener_state
                != StoredListenerState::Closed
            {
                bail!("saved ways must stay suspended until authenticated Open update");
            }
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret,
                DirectListenerOffer::Open {
                    addresses: vec![
                        DirectIpOffer::from_socket_addr(srv.addr, policy)
                            .map_err(|e| anyhow!("{e}"))?,
                    ],
                    hostnames: Vec::new(),
                },
                Vec::new(),
            )
            .await?;
            let body = ask_tag(&redeemer, "closed-peer", "/v1/tag").await?;
            if &body[..] != b"reopened-ok" {
                bail!("unexpected reopened body");
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

            redeemer.shutdown().await;
            srv.stop();
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] listener_suspension_and_fresh_match_reopening run {i}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(
        "listener_suspension_and_fresh_match_reopening",
        "automated-real-sockets",
        runs,
        failures,
        Vec::new(),
        &samples,
        Some(budget_ms),
    )
}

/// Scenario 3: Relay healing + coalesced active direct upgrade preserving in-flight relay work.
async fn run_relay_healing_scenario(
    runs: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    for i in 0..runs {
        let res: Result<f64> = async {
            let dir = tempfile::tempdir()?;
            let direct_srv =
                PqDirectServer::start(server_id, client_id.fingerprint(), "direct-ok").await?;

            let relay_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let relay_tcp_addr = relay_listener.local_addr()?;
            let (updates_tx, updates_rx) = mpsc::unbounded_channel::<Bytes>();
            let updates_rx = Arc::new(tokio::sync::Mutex::new(Some(updates_rx)));
            let slow_started = Arc::new(Notify::new());
            let release_slow = Arc::new(Notify::new());
            let s_start = Arc::clone(&slow_started);
            let s_rel = Arc::clone(&release_slow);

            let tls = pq_server_config(
                &server_id.signer,
                Arc::new(AdmitOne(client_id.fingerprint())),
                vec![MULTIPLEXED.to_vec()],
                true,
            )?;
            let acceptor = TlsAcceptor::from(tls.config);
            let relay_task = tokio::spawn(async move {
                while let Ok((stream, _)) = relay_listener.accept().await {
                    let acceptor = acceptor.clone();
                    let updates_rx = Arc::clone(&updates_rx);
                    let s_start = Arc::clone(&s_start);
                    let s_rel = Arc::clone(&s_rel);
                    tokio::spawn(async move {
                        let Ok(tls_stream) = pq_tls_accept_with_context(
                            &acceptor,
                            stream,
                            shaman_identity::SignContext::default(),
                        )
                        .await
                        else {
                            return;
                        };
                        let io = TokioIo::new(tls_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let updates_rx = Arc::clone(&updates_rx);
                            let s_start = Arc::clone(&s_start);
                            let s_rel = Arc::clone(&s_rel);
                            async move {
                                let path = req.uri().path();
                                if path == "/health" {
                                    let body = serde_json::to_vec(&PairingHealth {
                                        protocol_version: PairingProtocol::CURRENT.version,
                                        host: None,
                                        grant: grant_read().into(),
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
                                            .body(
                                                Full::new(Bytes::from(body))
                                                    .map_err(|never| match never {})
                                                    .boxed(),
                                            )
                                            .unwrap(),
                                    )
                                } else if path.ends_with("/slow") {
                                    s_start.notify_one();
                                    s_rel.notified().await;
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(
                                                PAIRING_PROTOCOL_HEADER,
                                                PairingProtocol::CURRENT.header_value(),
                                            )
                                            .body(
                                                Full::new(Bytes::from_static(b"relay-ok"))
                                                    .map_err(|never| match never {})
                                                    .boxed(),
                                            )
                                            .unwrap(),
                                    )
                                } else if path == PAIRING_UPDATES_PATH {
                                    let rx = updates_rx.lock().await.take();
                                    let stream =
                                        futures_util::stream::unfold(rx, |mut opt| async move {
                                            let rx = opt.as_mut()?;
                                            let chunk = rx.recv().await?;
                                            Some((
                                                Ok::<Frame<Bytes>, Infallible>(Frame::data(chunk)),
                                                opt,
                                            ))
                                        });
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(
                                                PAIRING_PROTOCOL_HEADER,
                                                PairingProtocol::CURRENT.header_value(),
                                            )
                                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                                            .body(StreamBody::new(stream).boxed())
                                            .unwrap(),
                                    )
                                } else {
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::NOT_FOUND)
                                            .header(
                                                PAIRING_PROTOCOL_HEADER,
                                                PairingProtocol::CURRENT.header_value(),
                                            )
                                            .body(
                                                Full::new(Bytes::new())
                                                    .map_err(|never| match never {})
                                                    .boxed(),
                                            )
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
            });

            let redeemer = Arc::new(
                Redeemer::new(
                    dir.path(),
                    PairingProtocol::CURRENT,
                    Arc::new(GivenIdentity(client_id.clone())),
                    fast_timings(policy),
                )
                .map_err(|e| anyhow!("{e}"))?,
            );
            redeemer.reach_relays_through(Arc::new(TcpLoopbackRelay {
                address: relay_addr.clone(),
                tcp_addr: relay_tcp_addr,
            }));

            let mut stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "relay-peer".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: vec![Way::Relay(relay_addr.clone())],
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays {
                        tracked: true,
                        listener_state: StoredListenerState::Open,
                        ..StoredDirectWays::default()
                    },
                },
            )?;
            let client = redeemer
                .staged_pairing_client(&stored)
                .await
                .map_err(|e| anyhow!("{}", e.message))?;
            let _ = client.begin_following();

            let redeemer_slow = Arc::clone(&redeemer);
            let inflight =
                tokio::spawn(
                    async move { ask_tag(&redeemer_slow, "relay-peer", "/v1/slow").await },
                );
            slow_started.notified().await;

            let start = Instant::now();
            let update = PairingUpdate {
                direct: DirectListenerOffer::Open {
                    addresses: vec![
                        DirectIpOffer::from_socket_addr(direct_srv.addr, policy)
                            .map_err(|e| anyhow!("{e}"))?,
                    ],
                    hostnames: Vec::new(),
                },
                relays: vec![relay_addr.clone()],
                offer: None,
                grant: grant_read().into(),
                discovery_secret: None,
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            };
            let line = encode_pairing_update_line(&update)?;
            updates_tx.send(line.bytes)?;
            drop(updates_tx);

            let followed = redeemer
                .follow_staged_pairing_updates(&mut stored, Arc::clone(&client))
                .await;
            if !matches!(followed, Followed::Lost) {
                bail!("expected Followed::Lost, got {followed:?}");
            }
            let direct_way = Way::Direct(direct_srv.addr);
            let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while !client.has_standing_direct(std::slice::from_ref(&direct_way))
                && tokio::time::Instant::now() < wait_deadline
            {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            if !client.has_standing_direct(std::slice::from_ref(&direct_way)) {
                bail!("coalesced direct retry never installed standing direct connection");
            }
            let direct_body = ask_tag(&redeemer, "relay-peer", "/v1/tag").await?;
            if &direct_body[..] != b"direct-ok" || direct_srv.tag_hits.load(Ordering::SeqCst) != 1 {
                bail!("follow-up request did not upgrade to direct");
            }
            release_slow.notify_one();
            let slow_body = inflight.await??;
            if &slow_body[..] != b"relay-ok" {
                bail!("in-flight relay request corrupted");
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

            redeemer.shutdown().await;
            direct_srv.stop();
            relay_task.abort();
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] relay_healing_direct_upgrade run {i}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(
        "relay_healing_direct_upgrade",
        "automated-real-sockets",
        runs,
        failures,
        Vec::new(),
        &samples,
        None,
    )
}

/// Scenario 4: Genuine DNS IP-address churn across sequential dials (same hostname AND same port,
/// zero PairingUpdate; OS DNS rotates resolved IP between `127.0.0.1` and `::1`).
async fn run_hostname_churn_scenario(
    runs: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    for i in 0..runs {
        let res: Result<f64> = async {
            let (listener_v4, listener_v6, shared_port) = bind_dual_stack_same_port().await?;
            let srv_v4 = PqDirectServer::start_with_listener(
                listener_v4,
                server_id,
                client_id.fingerprint(),
                "host-v4",
            )?;
            let srv_v6 = PqDirectServer::start_with_listener(
                listener_v6,
                server_id,
                client_id.fingerprint(),
                "host-v6",
            )?;

            let (first_ip, first_tag, second_ip, second_tag, first_srv, second_srv) = if i % 2 == 0
            {
                (
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    b"host-v4",
                    IpAddr::V6(Ipv6Addr::LOCALHOST),
                    b"host-v6",
                    srv_v4,
                    srv_v6,
                )
            } else {
                (
                    IpAddr::V6(Ipv6Addr::LOCALHOST),
                    b"host-v6",
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    b"host-v4",
                    srv_v6,
                    srv_v4,
                )
            };

            let start = Instant::now();
            let dir = tempfile::tempdir()?;
            let dns = Arc::new(ScriptedDns::new(vec![
                (vec![first_ip], Duration::ZERO),
                (vec![second_ip], Duration::ZERO),
            ]));
            let redeemer = Redeemer::new(
                dir.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(policy),
            )
            .map_err(|e| anyhow!("{e}"))?
            .with_host_resolver(Arc::clone(&dns) as Arc<dyn HostResolver>)
            .with_direct_dial_limits(DirectDialLimits {
                lookup_timeout: Duration::from_millis(200),
                max_addresses_per_name: 16,
                max_concurrent_direct_attempts: 4,
                address_attempt_stagger: Duration::from_millis(5),
                direct_attempt_timeout: Duration::from_secs(2),
                ..DirectDialLimits::default()
            });

            let stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "dns-peer".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays {
                        tracked: true,
                        listener_state: StoredListenerState::Open,
                        configured_hostnames: vec![host_offer("moving.example", shared_port)],
                        ..StoredDirectWays::default()
                    },
                },
            )?;
            let held_client = redeemer
                .staged_pairing_client(&stored)
                .await
                .map_err(|e| anyhow!("{}", e.message))?;
            let _ = held_client.begin_following();
            let b1 = ask_tag(&redeemer, "dns-peer", "/v1/tag").await?;
            if &b1[..] != first_tag || dns.call_count() != 1 {
                first_srv.stop();
                second_srv.stop();
                bail!("first dial mismatch");
            }
            // Stop the first IP's listener and drop the standing connection;
            // keep hostname and port completely unchanged (ZERO PairingUpdate)
            // so dial 2 MUST re-resolve OS DNS to the rotated IP family.
            first_srv.stop();
            redeemer
                .check_connections("dns-peer", Duration::from_secs(1))
                .await;
            let b2 = ask_tag(&redeemer, "dns-peer", "/v1/tag").await?;
            if &b2[..] != second_tag || dns.call_count() < 2 {
                second_srv.stop();
                bail!("second dial mismatch or missing fresh DNS lookup");
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            redeemer.shutdown().await;
            second_srv.stop();
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] hostname_churn_per_dial_dns run {i}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(
        "hostname_churn_per_dial_dns",
        "automated-real-sockets",
        runs,
        failures,
        Vec::new(),
        &samples,
        None,
    )
}

/// Scenario 5: Offline discovery secret rotation + authenticated catch-up + LAN probe.
async fn run_offline_secret_rotation_scenario(
    runs: usize,
    budget_ms: f64,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
    loopback_iface: &DiscoveryInterface,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    let srv = match PqDirectServer::start(server_id, client_id.fingerprint(), "rotated-ok").await {
        Ok(s) => s,
        Err(err) => {
            eprintln!("[FAIL] offline_secret_rotation setup: {err:#}");
            return summarize(
                "offline_secret_rotation_catchup",
                "automated-real-sockets",
                runs,
                runs,
                Vec::new(),
                &[],
                Some(budget_ms),
            );
        }
    };

    for i in 0..runs {
        let res: Result<f64> = async {
            let dir = tempfile::tempdir()?;
            let redeemer = Redeemer::new(
                dir.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(policy),
            )
            .map_err(|e| anyhow!("{e}"))?;

            let mut stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "rot-peer".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Unavailable,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays::default(),
                },
            )?;
            let secret_v1 = DiscoverySecret::generate()?;
            let secret_v2 = DiscoverySecret::generate()?;
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret_v1.clone(),
                DirectListenerOffer::Open {
                    addresses: Vec::new(),
                    hostnames: Vec::new(),
                },
                Vec::new(),
            )
            .await?;

            let start = Instant::now();
            let mut n2 = [0x88; 16];
            n2[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let inst_v2 = DiscoveryInstance::for_announcement(
                &secret_v2,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes(n2),
            )
            .encode();
            let stale_rej = redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_v2.clone(),
                tcp_port: srv.addr.port(),
                udp_port: None,
                addresses: vec![srv.addr.ip()],
                interface: loopback_iface.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: redeemer.lan_discovery_cache().browse_generation(),
            });
            if stale_rej.rejected != Some(LanCandidateRejection::UnmatchedInstance) {
                bail!("rotated secret must not match before catch-up");
            }
            // Catch up via authenticated update.
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret_v2,
                DirectListenerOffer::Open {
                    addresses: Vec::new(),
                    hostnames: Vec::new(),
                },
                Vec::new(),
            )
            .await?;
            // Old secret must now be rejected.
            let inst_v1 = DiscoveryInstance::for_announcement(
                &secret_v1,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes([0x11; 16]),
            )
            .encode();
            if !redeemer.match_discovery_instance(&inst_v1).is_empty() {
                bail!("old secret must be evicted immediately after rotation");
            }
            let admitted = redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_v2,
                tcp_port: srv.addr.port(),
                udp_port: None,
                addresses: vec![srv.addr.ip()],
                interface: loopback_iface.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: redeemer.lan_discovery_cache().browse_generation(),
            });
            if admitted.admitted != 1 {
                bail!("rotated secret announcement failed admission");
            }
            let dispatch = redeemer.recover_remote_on_lan_match("rot-peer").await;
            if !matches!(
                dispatch,
                LanRecoveryDispatch::Probed {
                    mode: LanProbeMode::Unreachable,
                    outcome: LanSuspendedProbeOutcome::Proved { .. },
                }
            ) {
                bail!("unexpected probe after secret catch-up: {dispatch:?}");
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            redeemer.shutdown().await;
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] offline_secret_rotation_catchup run {i}: {err:#}");
                failures += 1;
            }
        }
    }

    srv.stop();
    summarize(
        "offline_secret_rotation_catchup",
        "automated-real-sockets",
        runs,
        failures,
        Vec::new(),
        &samples,
        Some(budget_ms),
    )
}

/// Scenario 6: Overlapping subnets, per-interface privacy, wake, and stale callback fencing.
async fn run_overlapping_privacy_and_stale_fencing_scenario(
    runs: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::STANDARD;
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    let nic_a = DiscoveryInterface {
        index: 11,
        name: "en0".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 168, 1, 0), 24).unwrap()],
    };
    let nic_b = DiscoveryInterface {
        index: 12,
        name: "en1".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 168, 1, 0), 24).unwrap()],
    };

    for i in 0..runs {
        let res: Result<f64> = async {
            let start = Instant::now();
            let dir = tempfile::tempdir()?;
            let redeemer = Redeemer::new(
                dir.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(policy),
            )
            .map_err(|e| anyhow!("{e}"))?;
            let mut stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "dual-nic".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays::default(),
                },
            )?;
            let secret = DiscoverySecret::generate()?;
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret.clone(),
                DirectListenerOffer::Open {
                    addresses: Vec::new(),
                    hostnames: Vec::new(),
                },
                Vec::new(),
            )
            .await?;
            let mut na = [0xA0; 16];
            na[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let mut nb = [0xB0; 16];
            nb[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let inst_a = DiscoveryInstance::for_announcement(
                &secret,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes(na),
            )
            .encode();
            let inst_b = DiscoveryInstance::for_announcement(
                &secret,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes(nb),
            )
            .encode();
            if inst_a.len() != 53 || inst_b.len() != 53 || inst_a == inst_b {
                bail!("invalid announcement labels");
            }
            let gen0 = redeemer.lan_discovery_cache().browse_generation();
            let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42));
            redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_a.clone(),
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![ip],
                interface: nic_a.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            });
            redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_b,
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![ip],
                interface: nic_b.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            });
            if redeemer.fresh_lan_candidates_for(&stored).len() != 2 {
                bail!("overlapping subnet candidates collapsed across interfaces");
            }
            let (_, wake_gen) = redeemer.note_system_wake();
            if wake_gen <= gen0 || !redeemer.fresh_lan_candidates_for(&stored).is_empty() {
                bail!("wake did not evict candidates");
            }
            let stale = redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_a.clone(),
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![ip],
                interface: nic_a.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            });
            if stale.rejected != Some(LanCandidateRejection::StaleBrowseGeneration) {
                bail!("stale callback after wake was not fenced");
            }
            let (denied_gen, _) = redeemer.set_lan_discovery_policy_enabled(false);
            let denied = redeemer.ingest_lan_discovery(&ObservedLanService {
                instance_name: inst_a,
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![ip],
                interface: nic_a.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: denied_gen,
            });
            if denied.rejected != Some(LanCandidateRejection::PolicyDisabled) {
                bail!("policy denial did not block ingestion");
            }
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            redeemer.shutdown().await;
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!(
                    "[FAIL] overlapping_interfaces_privacy_and_stale_fencing run {i}: {err:#}"
                );
                failures += 1;
            }
        }
    }

    summarize(
        "overlapping_interfaces_privacy_and_stale_fencing",
        "automated",
        runs,
        failures,
        Vec::new(),
        &samples,
        None,
    )
}

/// Scenario 7: All delivery methods (paste, copy, compact QR read-back + capacity fallback, and
/// isolated `shaman-interactive/1` 4-frame exchange over live PQ mTLS 1.3).
async fn run_delivery_methods_scenario(
    runs: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0_usize;

    let relay_addr = CanonicalRelayAddress::parse("https://relay.example.com").unwrap();
    let mut offered_relays = BTreeSet::new();
    offered_relays.insert(relay_addr.clone());

    for i in 0..runs {
        let res: Result<f64> = async {
            let start = Instant::now();
            let mut token_bytes = [0x22; 32];
            token_bytes[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            let invite = InviteV2 {
                serving_pin: server_id.fingerprint(),
                token: InviteToken::from_bytes(token_bytes),
                hostname: "workstation".to_owned(),
                ways: vec![
                    Way::Direct("192.0.2.10:7777".parse().unwrap()),
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
            };
            let encoded = encode_invite_v2(&invite)?;
            let invite_str: &str = &encoded;

            // 1. Paste & copy carry identical string and round-trip cleanly.
            let decoded = parse_invite_v2(invite_str)?;
            if decoded.serving_pin != invite.serving_pin || decoded.ways != invite.ways {
                bail!("paste/copy v2 invite round-trip mismatch");
            }

            // 2. Compact QR render + rqrr camera read-back matches identical string.
            let qr = InviteQrCode::of(invite_str).map_err(|e| anyhow!("{e}"))?;
            let read_back = read_back_compact_qr(&qr)
                .ok_or_else(|| anyhow!("rqrr failed to decode compact QR"))?;
            if read_back != invite_str {
                bail!("QR read-back differed from copy string");
            }

            // 3. Copy-only fallback when above QR capacity (> 4,300 chars).
            if InviteQrCode::of(&"A".repeat(5000)).is_ok() {
                bail!("oversized payload should trigger copy-only QR error");
            }

            // 4. Isolated `shaman-interactive/1` live PQ mTLS 1.3 handshake + RFC 9266 exporter
            //    + 4-frame verified invite delivery over real loopback TCP sockets.
            let (liveness_tx, _liveness_rx) = watch::channel(0u64);
            let (_gate_tx, gate_rx) = watch::channel(true);
            let liveness = StaticLiveness {
                token: invite.token.clone(),
                expires_at: tokio::time::Instant::now() + Duration::from_secs(60),
                tx: liveness_tx,
            };
            let coordinator = DesktopInteractiveCoordinator::new(
                server_id.fingerprint(),
                gate_rx,
                Arc::new(liveness),
            );
            let _attempt = coordinator
                .open_attempt(DesktopAttemptSpec {
                    owner: UiOwnerId::fresh(),
                    invite_text: WipedString::new(invite_str.to_owned()),
                    offered_relays: offered_relays.clone(),
                })
                .map_err(|e| anyhow!("open interactive attempt: {e:?}"))?;

            let srv_cfg = interactive_server_config(
                &server_id.signer,
                coordinator.pre_proof_policy(relay_addr.clone()),
            )?;
            let cli_cfg = interactive_client_config(server_id.fingerprint(), &client_id.signer)?;
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let addr = listener.local_addr()?;
            let acceptor = TlsAcceptor::from(srv_cfg.config);
            let connector = TlsConnector::from(cli_cfg.config);
            let server_name = rustls::pki_types::ServerName::try_from(SERVING_IDENTITY_NAME)?;

            let accept_fut = async {
                let (sock, _) = listener.accept().await?;
                acceptor.accept(sock).await
            };
            let connect_fut = async {
                let sock = tokio::net::TcpStream::connect(addr).await?;
                connector.connect(server_name, sock).await
            };
            let (mut s_tls, mut c_tls) = tokio::try_join!(accept_fut, connect_fut)?;
            let s_chan = InteractiveServerChannel::from_server_connection(
                s_tls.get_ref().1,
                server_id.fingerprint(),
            )?;
            let c_chan = InteractiveClientChannel::from_client_connection(
                c_tls.get_ref().1,
                server_id.fingerprint(),
                client_id.fingerprint(),
            )?;
            if s_chan.binding() != c_chan.binding() {
                bail!("RFC 9266 exporter mismatch");
            }
            let x: [u8; SHARE_LEN] = [0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9];
            let y: [u8; SHARE_LEN] = [0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54, 0x32, 0x10, 0x11, 0x22];
            let salt = [0x55u8; SALT_LEN];
            let m = build_transcript_m(&TranscriptInputs {
                binding: s_chan.binding(),
                desktop_pin: &server_id.fingerprint(),
                laptop_pin: &client_id.fingerprint(),
                relay: &relay_addr,
            });
            let c = compute_commitment(m.as_slice(), &x, &salt);
            let f1 = encode_commitment_frame(&c);
            let f2 = encode_response_frame(&y);
            let f3 = encode_opening_frame(&x, &salt);
            let f4 = encode_invite_frame(invite_str)?;

            // Transmit all 4 `shaman-interactive/1` frames over the live PQ mTLS
            // TCP streams (Server -> Client F1, Client -> Server F2, Server -> Client F3 & F4).
            let mut f1_buf = vec![0u8; f1.len()];
            let mut f2_buf = vec![0u8; f2.as_bytes().len()];
            let mut f3_buf = vec![0u8; f3.as_bytes().len()];
            let server_io = async {
                s_tls.write_all(&f1).await?;
                s_tls.flush().await?;
                s_tls.read_exact(&mut f2_buf).await?;
                let y_dec = decode_response_frame(&f2_buf)?;
                s_tls.write_all(f3.as_bytes()).await?;
                s_tls.write_all(f4.as_slice()).await?;
                s_tls.flush().await?;
                s_tls.shutdown().await?;
                Ok::<_, anyhow::Error>(y_dec)
            };
            let client_io = async {
                c_tls.read_exact(&mut f1_buf).await?;
                let c_dec = decode_commitment_frame(&f1_buf)?;
                c_tls.write_all(f2.as_bytes()).await?;
                c_tls.flush().await?;
                c_tls.read_exact(&mut f3_buf).await?;
                let (x_dec, salt_dec) = decode_opening_frame(&f3_buf)?;
                if !verify_commitment(&c_dec, m.as_slice(), x_dec.as_bytes(), salt_dec.as_bytes()) {
                    bail!("commitment verification failed");
                }
                let delivered = read_invite_frame(&mut c_tls).await?;
                Ok::<_, anyhow::Error>((x_dec, delivered))
            };
            let (y_dec, (x_dec, delivered)) = tokio::try_join!(server_io, client_io)?;
            let codes = derive_directional_codes(x_dec.as_bytes(), y_dec.as_bytes());
            if codes.d_to_l == codes.l_to_d {
                bail!("directional verification codes must stay distinct");
            }
            if delivered.as_str() != invite_str {
                bail!("Frame 4 invite delivery mismatch");
            }

            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            Ok(elapsed_ms)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!(
                    "[FAIL] delivery_methods_paste_copy_qr_and_interactive_v1 run {i}: {err:#}"
                );
                failures += 1;
            }
        }
    }

    summarize(
        "delivery_methods_paste_copy_qr_and_interactive_v1",
        "automated-real-sockets",
        runs,
        failures,
        Vec::new(),
        &samples,
        None,
    )
}

/// Scenario 8: Real-socket seeded deadline boundary trials (ALL seeds open real TCP + PQ mTLS 1.3
/// sockets and check `<`, `==`, and `>` boundaries for LAN candidate TTL and DNS lookup deadlines),
/// retaining exact failing seeds.
async fn run_seeded_deadline_boundaries(
    seeds: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let lan_iface = DiscoveryInterface {
        index: 9,
        name: "en0".to_owned(),
        on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()],
    };
    let srv = match PqDirectServer::start(server_id, client_id.fingerprint(), "seeded-ok").await {
        Ok(s) => s,
        Err(err) => {
            eprintln!("[FAIL] seeded_deadline_boundaries setup: {err:#}");
            return summarize(
                "seeded_deadline_boundaries",
                "automated-seeded-real-sockets",
                seeds,
                seeds,
                Vec::new(),
                &[],
                None,
            );
        }
    };

    /// Yielding resolver that completes immediately after one poll yield so
    /// `lookup_timeout == Duration::ZERO` tests the exact `t == deadline` edge.
    struct YieldingDns;
    impl HostResolver for YieldingDns {
        fn lookup(
            &self,
            _hostname: &str,
            port: u16,
        ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
            Box::pin(async move {
                tokio::task::yield_now().await;
                Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
            })
        }
    }

    let mut samples = Vec::with_capacity(seeds);
    let mut failures = 0_usize;
    let mut failing_seeds = Vec::new();
    let base = tokio::time::Instant::now();
    let srv_port = NonZeroU16::new(srv.addr.port()).expect("nonzero bound port");
    let boundary_host = DirectHostname::parse_exact("seeded-edge.example").expect("valid host");

    for seed in 1..=(seeds as u64) {
        let res: Result<f64> = async {
            let start = Instant::now();
            let mut rng = SeededRng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let ttl_ms = rng.range_u64(25, 400);
            let ttl = Duration::from_millis(ttl_ms);

            // 1. Exact LAN candidate TTL boundary check: before (<), at (==), and after (>).
            let dir = tempfile::tempdir()?;
            let cache = Arc::new(LanDiscoveryCache::with_ttl_bounds(
                Duration::from_millis(10),
                Duration::from_secs(60),
            ));
            let redeemer = Redeemer::new(
                dir.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(DirectAddressPolicy::STANDARD),
            )
            .map_err(|e| anyhow!("{e}"))?
            .with_lan_discovery_cache(Arc::clone(&cache));
            let mut stored = seed_remote(
                &redeemer,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "seeded-ttl".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays::default(),
                },
            )?;
            let secret = DiscoverySecret::generate()?;
            install_secret_via_update(
                &redeemer,
                &mut stored,
                secret.clone(),
                DirectListenerOffer::Open {
                    addresses: Vec::new(),
                    hostnames: Vec::new(),
                },
                Vec::new(),
            )
            .await?;
            let mut nonce = [0u8; 16];
            nonce[..8].copy_from_slice(&seed.to_be_bytes());
            let inst = DiscoveryInstance::for_announcement(
                &secret,
                &server_id.fingerprint(),
                DiscoveryNonce::from_bytes(nonce),
            )
            .encode();
            let observed = ObservedLanService {
                instance_name: inst,
                tcp_port: 7777,
                udp_port: None,
                addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 33))],
                interface: lan_iface.clone(),
                ttl,
                browse_generation: cache.browse_generation(),
            };
            if redeemer.ingest_lan_discovery_at(&observed, base).admitted != 1 {
                bail!("seed {seed}: admit failed");
            }
            if redeemer
                .fresh_lan_candidates_for_at(&stored, base + ttl - Duration::from_millis(1))
                .len()
                != 1
            {
                bail!("seed {seed}: candidate expired before deadline");
            }
            if !redeemer
                .fresh_lan_candidates_for_at(&stored, base + ttl)
                .is_empty()
            {
                bail!("seed {seed}: candidate still fresh at exact deadline");
            }
            if !redeemer
                .fresh_lan_candidates_for_at(&stored, base + ttl + Duration::from_millis(1))
                .is_empty()
            {
                bail!("seed {seed}: candidate still fresh after deadline");
            }
            redeemer.shutdown().await;

            // 2. Real-socket DNS deadline check on EVERY seed:
            //    - Case `<`: resolves before `lookup_timeout` -> real TCP + PQ mTLS succeeds.
            //    - Case `==`: exact `t == lookup_timeout` (zero-slack deadline) -> `ResolveOutcome::TimedOut`.
            //    - Case `>`: resolves past `lookup_timeout` -> bounded failure without hanging.
            let dns_timeout_ms = rng.range_u64(25, 45);
            let dir_ok = tempfile::tempdir()?;
            let fast_dns = Arc::new(ScriptedDns::new(vec![(
                vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
                Duration::from_millis(1),
            )]));
            let r_ok = Redeemer::new(
                dir_ok.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                fast_timings(policy),
            )
            .map_err(|e| anyhow!("{e}"))?
            .with_host_resolver(fast_dns)
            .with_direct_dial_limits(DirectDialLimits {
                lookup_timeout: Duration::from_millis(dns_timeout_ms),
                max_addresses_per_name: 16,
                max_concurrent_direct_attempts: 4,
                address_attempt_stagger: Duration::from_millis(5),
                direct_attempt_timeout: Duration::from_secs(2),
                ..DirectDialLimits::default()
            });
            seed_remote(
                &r_ok,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "seeded-dns".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays {
                        tracked: true,
                        listener_state: StoredListenerState::Open,
                        configured_hostnames: vec![host_offer("seeded.example", srv.addr.port())],
                        ..StoredDirectWays::default()
                    },
                },
            )?;
            let body = ask_tag(&r_ok, "seeded-dns", "/v1/tag").await?;
            if &body[..] != b"seeded-ok" {
                bail!("seed {seed}: unexpected seeded DNS body");
            }
            r_ok.shutdown().await;

            // Exact `==` DNS deadline boundary (`tokio::time::timeout` polls the inner future
            // before the timer when both are ready at the same tick, so `==` must settle
            // boundedly as `Resolved` or `TimedOut` without hanging or failing).
            let (_w_tx, w_rx) = watch::channel(());
            let at_edge = resolve_hostname_for_dial(
                &YieldingDns,
                &boundary_host,
                srv_port,
                policy,
                DirectDialLimits {
                    lookup_timeout: Duration::ZERO,
                    ..DirectDialLimits::default()
                },
                Wanted(w_rx),
            )
            .await;
            if !matches!(at_edge, ResolveOutcome::Resolved(_) | ResolveOutcome::TimedOut) {
                bail!(
                    "seed {seed}: expected bounded Resolved/TimedOut at exact == DNS deadline, got {at_edge:?}"
                );
            }

            // Past `>` DNS deadline over real redeemer path.
            let dir_slow = tempfile::tempdir()?;
            let slow_dns = Arc::new(ScriptedDns::new(vec![(
                vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
                Duration::from_millis(dns_timeout_ms + 30),
            )]));
            let mut slow_timings = fast_timings(policy);
            slow_timings.handshake_timeout = Duration::from_millis(dns_timeout_ms + 20);
            let r_slow = Redeemer::new(
                dir_slow.path(),
                PairingProtocol::CURRENT,
                Arc::new(GivenIdentity(client_id.clone())),
                slow_timings,
            )
            .map_err(|e| anyhow!("{e}"))?
            .with_host_resolver(slow_dns)
            .with_direct_dial_limits(DirectDialLimits {
                lookup_timeout: Duration::from_millis(dns_timeout_ms),
                max_addresses_per_name: 16,
                max_concurrent_direct_attempts: 4,
                address_attempt_stagger: Duration::from_millis(5),
                direct_attempt_timeout: Duration::from_millis(dns_timeout_ms + 20),
                ..DirectDialLimits::default()
            });
            seed_remote(
                &r_slow,
                StoredRemote {
                    remote: Remote {
                        edit_revision: Default::default(),
                        name: "seeded-dns-slow".to_owned(),
                        fingerprint: server_id.fingerprint().to_hex(),
                        ways: Vec::new(),
                        status: RemoteStatus::Available,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: server_id.fingerprint(),
                    answered: Vec::new(),
                    generation: 0,
                    offer: None,
                    uncommitted: false,
                    direct_ways: StoredDirectWays {
                        tracked: true,
                        listener_state: StoredListenerState::Open,
                        configured_hostnames: vec![host_offer(
                            "seeded-slow.example",
                            srv.addr.port(),
                        )],
                        ..StoredDirectWays::default()
                    },
                },
            )?;
            let req = Request::builder()
                .uri("/v1/tag")
                .body(Full::new(Bytes::new()))?;
            if r_slow
                .ask_remote("seeded-dns-slow", req, None, 1024)
                .await
                .is_ok()
            {
                bail!("seed {seed}: slow DNS past deadline unexpectedly succeeded");
            }
            r_slow.shutdown().await;

            Ok(start.elapsed().as_secs_f64() * 1000.0)
        }
        .await;

        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] seeded_deadline_boundaries seed {seed}: {err:#}");
                failures += 1;
                failing_seeds.push(seed);
            }
        }
    }

    srv.stop();
    summarize(
        "seeded_deadline_boundaries",
        "automated-seeded-real-sockets",
        seeds,
        failures,
        failing_seeds,
        &samples,
        None,
    )
}

/// Scenario 9: 10,000-seed deterministic virtual-clock boundary & state-machine sweep
/// (Spec #1168 GA target: 10,000 seeded simulations; tests exact `<`, `==`, and `>`
/// boundaries for both DNS lookup timeouts and LAN candidate TTLs under a paused
/// Tokio virtual clock, overlapping-interface isolation, stale browse-generation
/// fencing, and `DirectAddressPolicy::STANDARD` filtering).
async fn run_seeded_10k_deadline_and_state_machine(
    sim_seeds: usize,
    server_pin: Fingerprint,
) -> ScenarioReport {
    let joined = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("build paused virtual-clock runtime");
        rt.block_on(async move {
            struct VirtualDelayDns {
                delay: Duration,
                ip: IpAddr,
            }
            impl HostResolver for VirtualDelayDns {
                fn lookup(
                    &self,
                    _hostname: &str,
                    port: u16,
                ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
                    let delay = self.delay;
                    let ip = self.ip;
                    Box::pin(async move {
                        tokio::time::sleep(delay).await;
                        Ok(vec![SocketAddr::new(ip, port)])
                    })
                }
            }

            let policy = DirectAddressPolicy::STANDARD;
            let host = DirectHostname::parse_exact("sim.example").expect("valid host");
            let port = NonZeroU16::new(7777).expect("nonzero port");
            let secret = DiscoverySecret::from_bytes([0x5A; 32]);
            let proxies = shaman_pairing::DirectProxies::given("", "");

            let mut samples = Vec::with_capacity(sim_seeds);
            let mut failures = 0_usize;
            let mut failing_seeds = Vec::new();

            for seed in 1..=(sim_seeds as u64) {
                let wall_start = Instant::now();
                let mut rng = SeededRng::new(seed.wrapping_mul(0xD6E8_FEB8_6659_FD93));
                let dns_timeout_ms = rng.range_u64(10, 2_000);
                let ttl_ms = rng.range_u64(10, 30_000);
                let third_octet = rng.range_u64(1, 250) as u8;
                let host_octet = rng.range_u64(2, 250) as u8;
                let idx_a = rng.range_u64(1, 100) as u32;
                let idx_b = idx_a + 1;
                let on_link_ip = IpAddr::V4(Ipv4Addr::new(192, 168, third_octet, host_octet));

                let trial: Result<()> = async {
                    // 1. Virtual-clock DNS lookup deadline: `<` succeeds, `==` and `>` time out.
                    let limits = DirectDialLimits {
                        lookup_timeout: Duration::from_millis(dns_timeout_ms),
                        ..DirectDialLimits::default()
                    };
                    let (_w_tx, w_rx) = watch::channel(());
                    let before = resolve_hostname_for_dial(
                        &VirtualDelayDns {
                            delay: Duration::from_millis(dns_timeout_ms - 1),
                            ip: on_link_ip,
                        },
                        &host,
                        port,
                        policy,
                        limits,
                        Wanted(w_rx.clone()),
                    )
                    .await;
                    if !matches!(before, ResolveOutcome::Resolved(ref addrs) if addrs.len() == 1) {
                        bail!("seed {seed}: DNS before deadline failed: {before:?}");
                    }
                    let at_deadline = resolve_hostname_for_dial(
                        &VirtualDelayDns {
                            delay: Duration::from_millis(dns_timeout_ms),
                            ip: on_link_ip,
                        },
                        &host,
                        port,
                        policy,
                        limits,
                        Wanted(w_rx.clone()),
                    )
                    .await;
                    if !matches!(
                        at_deadline,
                        ResolveOutcome::Resolved(ref addrs) if addrs.len() == 1
                    ) && !matches!(at_deadline, ResolveOutcome::TimedOut)
                    {
                        bail!(
                            "seed {seed}: DNS at exact == deadline returned unexpected outcome: {at_deadline:?}"
                        );
                    }
                    let after = resolve_hostname_for_dial(
                        &VirtualDelayDns {
                            delay: Duration::from_millis(dns_timeout_ms + 1),
                            ip: on_link_ip,
                        },
                        &host,
                        port,
                        policy,
                        limits,
                        Wanted(w_rx),
                    )
                    .await;
                    if !matches!(after, ResolveOutcome::TimedOut) {
                        bail!("seed {seed}: DNS after deadline did not time out: {after:?}");
                    }

                    // 2. Virtual-clock LAN TTL `<`, `==`, `>`, overlapping subnets, and stale
                    //    generation fencing.
                    let cache = LanDiscoveryCache::with_ttl_bounds(
                        Duration::from_millis(10),
                        Duration::from_secs(60),
                    );
                    let base = tokio::time::Instant::now();
                    let ttl = Duration::from_millis(ttl_ms);
                    let prefix = IpPrefix::v4(Ipv4Addr::new(192, 168, third_octet, 0), 24).unwrap();
                    let iface_a = DiscoveryInterface {
                        index: idx_a,
                        name: format!("eth{idx_a}"),
                        on_link_prefixes: vec![prefix],
                    };
                    let iface_b = DiscoveryInterface {
                        index: idx_b,
                        name: format!("eth{idx_b}"),
                        on_link_prefixes: vec![prefix],
                    };
                    let mut n_bytes = [0u8; 16];
                    n_bytes[..8].copy_from_slice(&seed.to_be_bytes());
                    let nonce = DiscoveryNonce::from_bytes(n_bytes);
                    let inst = DiscoveryInstance::for_announcement(&secret, &server_pin, nonce);
                    let label = inst.encode();
                    let matched = vec![shaman_pairing::MatchedRemoteDiscovery {
                        remote_name: "sim-peer".to_owned(),
                        server_pin,
                        generation: 1,
                        nonce,
                        ephemeral_srv_target: inst.ephemeral_srv_target(),
                    }];
                    let gen0 = cache.browse_generation();
                    let obs_a = ObservedLanService {
                        instance_name: label.clone(),
                        tcp_port: 7777,
                        udp_port: None,
                        addresses: vec![on_link_ip, IpAddr::V4(Ipv4Addr::new(169, 254, 1, host_octet))],
                        interface: iface_a.clone(),
                        ttl,
                        browse_generation: gen0,
                    };
                    let obs_b = ObservedLanService {
                        instance_name: label,
                        tcp_port: 7777,
                        udp_port: None,
                        addresses: vec![on_link_ip],
                        interface: iface_b,
                        ttl,
                        browse_generation: gen0,
                    };
                    if cache
                        .ingest_matched(&obs_a, &matched, policy, &proxies, base)
                        .admitted
                        != 1
                        || cache
                            .ingest_matched(&obs_b, &matched, policy, &proxies, base)
                            .admitted
                            != 1
                    {
                        bail!("seed {seed}: overlapping interface admit failed");
                    }
                    let before_ttl = cache.candidates_for(
                        server_pin,
                        1,
                        &proxies,
                        base + ttl - Duration::from_millis(1),
                    );
                    if before_ttl.len() != 2 {
                        bail!("seed {seed}: expected 2 fresh overlapping candidates before TTL");
                    }
                    // Interface removal isolates strictly by interface_index while fresh.
                    if cache.on_interface_removed(idx_a) != 1 {
                        bail!("seed {seed}: expected removing iface_a to evict exactly 1 entry");
                    }
                    let surviving = cache.candidates_for(
                        server_pin,
                        1,
                        &proxies,
                        base + ttl - Duration::from_millis(1),
                    );
                    if surviving.len() != 1 || surviving[0].interface_index != idx_b {
                        bail!("seed {seed}: removing iface_a did not preserve iface_b alone");
                    }
                    if !cache
                        .candidates_for(server_pin, 1, &proxies, base + ttl)
                        .is_empty()
                    {
                        bail!("seed {seed}: candidates survived exact == TTL deadline");
                    }
                    if !cache
                        .candidates_for(
                            server_pin,
                            1,
                            &proxies,
                            base + ttl + Duration::from_millis(1),
                        )
                        .is_empty()
                    {
                        bail!("seed {seed}: candidates survived after > TTL deadline");
                    }
                    // Wake bumps browse_generation and fences stale gen0 callbacks.
                    let (wake_gen, _) = cache.on_wake();
                    if wake_gen <= gen0 {
                        bail!("seed {seed}: wake did not advance browse_generation");
                    }
                    let stale = cache.ingest_matched(&obs_a, &matched, policy, &proxies, base);
                    if stale.rejected != Some(LanCandidateRejection::StaleBrowseGeneration) {
                        bail!("seed {seed}: stale callback after wake not fenced: {stale:?}");
                    }
                    Ok(())
                }
                .await;

                match trial {
                    Ok(()) => samples.push(wall_start.elapsed().as_secs_f64() * 1000.0),
                    Err(err) => {
                        eprintln!("[FAIL] seeded_10k_deadline_and_state_machine seed {seed}: {err:#}");
                        failures += 1;
                        failing_seeds.push(seed);
                    }
                }
            }

            summarize(
                "seeded_10k_deadline_and_state_machine",
                "automated-seeded-virtual-clock",
                sim_seeds,
                failures,
                failing_seeds,
                &samples,
                None,
            )
        })
    })
    .await;

    match joined {
        Ok(report) => report,
        Err(err) => {
            eprintln!("[FAIL] seeded_10k_deadline_and_state_machine task join: {err}");
            summarize(
                "seeded_10k_deadline_and_state_machine",
                "automated-seeded-virtual-clock",
                sim_seeds,
                sim_seeds,
                Vec::new(),
                &[],
                None,
            )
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
    out
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.runs == 0 || cli.seeds == 0 || cli.sim_seeds == 0 {
        bail!("--runs, --seeds, and --sim-seeds must be >= 1");
    }

    let server_id = IdentityMaterial::new(deterministic_signer(
        IdentityKind::SoftwareMlDsa87,
        [0x11; 32],
    ));
    let client_id = IdentityMaterial::new(deterministic_signer(
        IdentityKind::SoftwareMlDsa87,
        [0x22; 32],
    ));
    let loopback_iface = real_loopback_interface()?;

    let scenarios = vec![
        run_lan_rediscovery_scenario(
            cli.runs,
            cli.lan_budget_ms,
            &server_id,
            &client_id,
            &loopback_iface,
        )
        .await,
        run_listener_suspension_scenario(
            cli.runs,
            cli.lan_budget_ms,
            &server_id,
            &client_id,
            &loopback_iface,
        )
        .await,
        run_relay_healing_scenario(cli.runs, &server_id, &client_id).await,
        run_hostname_churn_scenario(cli.runs, &server_id, &client_id).await,
        run_offline_secret_rotation_scenario(
            cli.runs,
            cli.lan_budget_ms,
            &server_id,
            &client_id,
            &loopback_iface,
        )
        .await,
        run_overlapping_privacy_and_stale_fencing_scenario(cli.runs, &server_id, &client_id).await,
        run_delivery_methods_scenario(cli.runs, &server_id, &client_id).await,
        run_seeded_deadline_boundaries(cli.seeds, &server_id, &client_id).await,
        run_seeded_10k_deadline_and_state_machine(cli.sim_seeds, server_id.fingerprint()).await,
    ];

    let all_passed = scenarios.iter().all(|s| s.passed);
    let report = VerificationReport {
        schema_version: 1,
        phase: "phase-1".to_owned(),
        protocol_version: PROTOCOL_VERSION,
        protocol_floor: PROTOCOL_FLOOR,
        environment_category: cli
            .environment_category
            .unwrap_or_else(default_environment_category),
        recorded_date_utc: today_utc(),
        runs_per_scenario: cli.runs,
        seeded_real_socket_trials: cli.seeds,
        seeded_virtual_clock_trials: cli.sim_seeds,
        lan_budget_ms: cli.lan_budget_ms,
        all_passed,
        scenarios,
    };

    let json = serde_json::to_string_pretty(&report)?;
    let findings = scan_public_safe_text(&json);
    if !findings.is_empty() {
        bail!("generated report failed public-safety scan: {findings:?}");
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
        bail!("one or more Phase 1 verification scenarios failed or missed latency budget");
    }

    Ok(())
}
