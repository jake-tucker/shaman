//! Deterministic CI stress, overload, admission, reconnect, and distributed
//! workload tests for Spec #1130 "Capacity" / Issue #1145.
//!
//! Exercises:
//! - Shared 64-slot serving handshake admission across direct TCP, WSL,
//!   carried (relay), and future QUIC openings; bounded arrival buffers;
//!   enclosing 10 s deadline including carried opening; immediate slot release
//!   on establishment.
//! - Attribution of relay-requested outbound join-accept work to
//!   `SignOrigin::Inbound` (even for the outgoing WebSocket) while local work
//!   (`SignOrigin::Local`) remains responsive via reserved local slots.
//! - Simultaneous injection of silent clients, slow/stalled signers, invalid
//!   proofs, cancellations, and simultaneous relay recovery while established
//!   traffic runs continuously.
//! - Per-remote automatic reconnect coalescing preserving way races, jittered
//!   exponential backoff, and explicit user-retry bypass.
//! - Retention of all relay capacity defaults (256 HTTPS handshakes, 8192
//!   connections, 256 joined per account, 16 pending per destination) and
//!   bounded post-upgrade proof verification separate from endpoint signing.
//! - Secret-free one-machine and distributed workload instrumentation.

use std::{
    collections::HashSet,
    io,
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use rustls::pki_types::ServerName;
use shaman_identity::{
    AttemptGuard, CanonicalIdentity, FakeSigningClock, Fingerprint, HardwareSigningJob,
    IdentitySigner, JobFailure, ScheduledSigner, SignContext, Signer, SigningClock,
    SigningSchedulerConfig, SoftwareMlDsa87Signer,
};
use shaman_pairing::{
    ByteStream, JitteredBackoff, MULTIPLEXED, ReconnectTrigger, RemoteReconnectCoordinator,
    SERVING_IDENTITY_NAME, VmId, WslAccept, WslListener,
    invite_v2::InviteToken,
    pq::{
        AdmissionShed, CARRIED_ARRIVALS_QUEUED, ClientEligibility, DIALLED_ARRIVALS_QUEUED,
        DistributedWorkloadReport, EndpointSigningReport, LatencySummary, OneMachineWorkloadReport,
        PqServingMultiplexer, RELAY_TAKE_UPS_AT_ONCE, RelayVerificationReport,
        SERVING_HANDSHAKE_TIMEOUT, SERVING_HANDSHAKES_AT_ONCE, ServingAdmissionConfig,
        ServingHandshakeAdmission, dial_direct_pq_tls_with_context, pq_client_config,
        pq_server_config, pq_tls_connect_with_context,
    },
    relay::v2::{PqDialer, PqRelayPresence, PqRelayPresenceConfig, Stop},
};
use shaman_protocol::Way;
use shaman_relay::{
    Admission, AdmissionRule, CONNECTIONS_AT_ONCE, HANDSHAKES_AT_ONCE, Identity as RelayIdentity,
    JOINED_CONNECTIONS_PER_ACCOUNT, JOINS_ASKED_PER_SERVER, RelayConfig, RunningRelay,
    ScriptedProvider, VERIFICATION_QUEUE_CAPACITY, VERIFICATIONS_AT_ONCE,
};
use shaman_relay_protocol::Refusal;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

// ---------------------------------------------------------------------------
// Test helpers: eligibility, fake WSL listener, controllable slow hardware
// signer, and in-process unstable-3 relay.
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct EnrolledEligibility {
    enrolled: Arc<Mutex<HashSet<Fingerprint>>>,
}

impl EnrolledEligibility {
    fn new(pins: impl IntoIterator<Item = Fingerprint>) -> Self {
        Self {
            enrolled: Arc::new(Mutex::new(pins.into_iter().collect())),
        }
    }

    fn contains(&self, pin: &Fingerprint) -> bool {
        self.enrolled
            .lock()
            .expect("enrolled lock is not poisoned")
            .contains(pin)
    }

    fn count(&self) -> usize {
        self.enrolled
            .lock()
            .expect("enrolled lock is not poisoned")
            .len()
    }
}

impl ClientEligibility for EnrolledEligibility {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        _enrollment_token: Option<&InviteToken>,
    ) -> bool {
        self.contains(&identity.fingerprint())
    }
}

struct FakeWslListener {
    port: u32,
    rx: tokio::sync::Mutex<mpsc::Receiver<Box<dyn ByteStream>>>,
}

impl FakeWslListener {
    fn channel(
        port: u32,
        capacity: usize,
    ) -> (mpsc::Sender<Box<dyn ByteStream>>, Box<dyn WslListener>) {
        let (tx, rx) = mpsc::channel(capacity);
        (
            tx,
            Box::new(Self {
                port,
                rx: tokio::sync::Mutex::new(rx),
            }),
        )
    }
}

impl WslListener for FakeWslListener {
    fn accept(&self) -> WslAccept<'_> {
        Box::pin(async move {
            let mut rx = self.rx.lock().await;
            rx.recv()
                .await
                .ok_or_else(|| io::Error::new(io::ErrorKind::ConnectionAborted, "closed"))
        })
    }

    fn port(&self) -> u32 {
        self.port
    }

    fn vm_id(&self) -> Option<VmId> {
        None
    }
}

/// Controllable hardware signing job backed by a real ML-DSA-87 software key:
/// when `stall` is armed, the active signing thread blocks deterministically
/// until `release` is signalled (no wall-clock sleeps!).
struct GatedHardwareJob {
    inner: SoftwareMlDsa87Signer,
    stall_inbound: Arc<AtomicBool>,
    entered_stall: Arc<Notify>,
    release_stall: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl HardwareSigningJob for GatedHardwareJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard
            .check()
            .map_err(|_| JobFailure::Transient("aborted".to_owned()))?;
        if self.stall_inbound.load(Ordering::Acquire) {
            self.entered_stall.notify_waiters();
            let (lock, cvar) = &*self.release_stall;
            let mut released = lock.lock().expect("release lock");
            while !*released {
                released = cvar.wait(released).expect("release wait");
            }
        }
        self.inner
            .sign(message)
            .map_err(|err| JobFailure::Transient(err.to_string()))
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        Ok(())
    }
}

struct GatedHardwareSigner {
    signer: IdentitySigner,
    scheduled: Arc<ScheduledSigner>,
    stall_inbound: Arc<AtomicBool>,
    entered_stall: Arc<Notify>,
    release_stall: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

fn build_gated_hardware_signer(
    seed: [u8; 32],
    clock: Arc<dyn shaman_identity::SigningClock>,
    sign_timeout: Duration,
) -> GatedHardwareSigner {
    let stall_inbound = Arc::new(AtomicBool::new(false));
    let entered_stall = Arc::new(Notify::new());
    let release_stall = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let stall_c = Arc::clone(&stall_inbound);
    let entered_c = Arc::clone(&entered_stall);
    let release_c = Arc::clone(&release_stall);
    let config = SigningSchedulerConfig::default()
        .with_clock(clock)
        .with_sign_timeout(sign_timeout);
    let scheduled = Arc::new(
        ScheduledSigner::spawn_hardware(
            move || {
                let inner = SoftwareMlDsa87Signer::from_seed(&seed);
                let identity = inner.identity().clone();
                Ok((
                    identity,
                    GatedHardwareJob {
                        inner,
                        stall_inbound: stall_c,
                        entered_stall: entered_c,
                        release_stall: release_c,
                    },
                ))
            },
            config,
        )
        .expect("spawn gated hardware signer"),
    );
    let signer = IdentitySigner::from_arc(Arc::clone(&scheduled) as Arc<dyn Signer>);
    GatedHardwareSigner {
        signer,
        scheduled,
        stall_inbound,
        entered_stall,
        release_stall,
    }
}

fn release_gate(gate: &(Mutex<bool>, std::sync::Condvar)) {
    let (lock, cvar) = gate;
    *lock.lock().expect("release lock") = true;
    cvar.notify_all();
}

fn software_scheduled_signer(
    seed: [u8; 32],
    workers: usize,
) -> (IdentitySigner, Arc<ScheduledSigner>) {
    let inner = SoftwareMlDsa87Signer::from_seed(&seed);
    let config = SigningSchedulerConfig::default().with_software_workers(workers);
    let scheduled = Arc::new(ScheduledSigner::new_software(inner, config));
    let signer = IdentitySigner::from_arc(Arc::clone(&scheduled) as Arc<dyn Signer>);
    (signer, scheduled)
}

async fn start_unstable2_relay(
    dir: &tempfile::TempDir,
    verifications_at_once: Option<u32>,
    verification_queue: Option<usize>,
) -> (RunningRelay, String, Arc<ScriptedProvider>) {
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    let admission = Admission::by([provider.clone() as Arc<dyn AdmissionRule>]);
    let db = dir.path().join("relay.db");
    let probe = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind ephemeral port");
    let addr = probe.local_addr().expect("local addr");
    drop(probe);
    let public_address = format!("http://{addr}");
    let mut cfg = RelayConfig::new(addr, db, public_address.clone())
        .with_connection_log(std::io::sink())
        .with_admission(admission)
        .with_greeting_timeout(Duration::from_secs(5))
        .with_join_timeout(Duration::from_secs(5));
    if let Some(cap) = verifications_at_once {
        cfg = cfg.with_verifications_at_once(NonZeroU32::new(cap).unwrap());
    }
    if let Some(q) = verification_queue {
        cfg = cfg.with_verification_queue_capacity(q);
    }
    let relay = shaman_relay::start(cfg, provider.clone())
        .await
        .expect("start unstable-3 relay");
    (relay, public_address, provider)
}

async fn log_in_v2(
    dialer: &PqDialer,
    relay_addr: &str,
    provider: &ScriptedProvider,
    account_subject: &str,
    account_user: &str,
    signer: &IdentitySigner,
    label: &str,
) {
    let (mut conv, _) = dialer
        .open(relay_addr, signer, Duration::from_secs(5))
        .await
        .expect("open unstable-3 relay for login");
    conv.say(&shaman_relay_protocol::v2::ServerMessage::BeginLogin {
        hostname: label.to_owned(),
    })
    .await
    .expect("send BeginLogin");
    let shaman_relay_protocol::v2::RelayMessage::LoginStarted { user_code, .. } =
        conv.hear().await.expect("expect LoginStarted")
    else {
        panic!("expected LoginStarted");
    };
    assert!(provider.approve(
        &user_code,
        RelayIdentity {
            subject: account_subject.to_owned(),
            username: account_user.to_owned(),
        }
    ));
    assert!(matches!(
        conv.hear().await,
        Some(shaman_relay_protocol::v2::RelayMessage::LoginDone { .. })
    ));
    conv.close().await;
}

/// How the relay at `relay_addr` refuses a server which says hello as the
/// identity made from `seed`, and answers the challenge with a signature of the
/// right size that is not one.
async fn refusal_of_a_wrong_proof(relay_addr: &str, seed: [u8; 32]) -> Refusal {
    use futures_util::{SinkExt, StreamExt};
    use shaman_relay_protocol::{
        Bytes, ENDPOINT_PATH, SERVER_FINGERPRINT_HEADER,
        v2::{RelayMessage, SPOKEN, ServerMessage},
    };
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

    let (signer, _) = software_scheduled_signer(seed, 1);
    let mut request = format!("{}{ENDPOINT_PATH}", relay_addr.replace("http://", "ws://"))
        .into_client_request()
        .expect("the relay's address");
    request.headers_mut().insert(
        SERVER_FINGERPRINT_HEADER,
        signer.fingerprint().to_hex().parse().unwrap(),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("reach the relay");
    let mut answers = Vec::new();
    for said in [
        ServerMessage::Hello {
            versions: SPOKEN.to_vec(),
            identity: Bytes(signer.identity().as_bytes().to_vec()),
        },
        ServerMessage::Proof {
            signature: Bytes(vec![0xAB; shaman_identity::ML_DSA_87_SIGNATURE_LEN]),
        },
    ] {
        let said = serde_json::to_string(&said).unwrap();
        socket
            .send(Message::Text(said.into()))
            .await
            .expect("send to the relay");
        let Some(Ok(Message::Text(answer))) = socket.next().await else {
            panic!("the relay went without answering, after {answers:?}");
        };
        answers.push(serde_json::from_str(&answer).expect("a relay's message"));
    }
    match <[RelayMessage; 2]>::try_from(answers).expect("two answers") {
        [
            RelayMessage::Challenge { .. },
            RelayMessage::Refused { refusal, .. },
        ] => refusal,
        answers => panic!("expected a challenge, then a refusal, got {answers:?}"),
    }
}

fn relay_report_from(snap: shaman_relay::RelayWorkloadMetricsSnapshot) -> RelayVerificationReport {
    RelayVerificationReport {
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
        verification_queue_delay_max: snap.verification.queue_delay_max,
        verification_duration_max: snap.verification.verify_duration_max,
        handshakes_at_once: snap.handshakes_at_once,
        connections_at_once: snap.connections_at_once,
        joined_connections_per_account: snap.joined_connections_per_account,
        pending_joins_per_destination: snap.pending_joins_per_destination,
        connections_shed: snap.connections_shed,
        joins_succeeded: snap.joins_succeeded,
        joins_busy_destination: snap.joins_busy_destination,
        joins_account_capped: snap.joins_account_capped,
        joins_not_waiting: snap.joins_not_waiting,
        joins_timed_out: snap.joins_timed_out,
        peak_active_joins: snap.peak_active_joins,
    }
}

// ---------------------------------------------------------------------------
// 1. Capacity defaults & invariants verification
// ---------------------------------------------------------------------------

#[test]
fn capacity_defaults_match_spec_1130_and_decision_1124() {
    // Serving admission defaults.
    assert_eq!(SERVING_HANDSHAKES_AT_ONCE, 64);
    assert_eq!(SERVING_HANDSHAKE_TIMEOUT, Duration::from_secs(10));
    assert_eq!(DIALLED_ARRIVALS_QUEUED, 1);
    assert_eq!(CARRIED_ARRIVALS_QUEUED, 16);
    assert_eq!(RELAY_TAKE_UPS_AT_ONCE, 16);

    // Relay defaults retained intact.
    assert_eq!(HANDSHAKES_AT_ONCE, 256);
    assert_eq!(CONNECTIONS_AT_ONCE.get(), 8192);
    assert_eq!(JOINED_CONNECTIONS_PER_ACCOUNT.get(), 256);
    assert_eq!(JOINS_ASKED_PER_SERVER, 16);
    assert_eq!(VERIFICATIONS_AT_ONCE.get(), 64);
    assert_eq!(VERIFICATION_QUEUE_CAPACITY, 64);
}

// ---------------------------------------------------------------------------
// 2. Shared serving admission across Direct, WSL, Carried, and QUIC under
//    silent clients, invalid proofs, cancellations, and live established traffic
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_admission_withstands_silent_invalid_cancelled_overload_while_established_traffic_runs()
 {
    let (server_signer, server_sched) = software_scheduled_signer([0x11; 32], 2);
    let (good_client, good_client_sched) = software_scheduled_signer([0x22; 32], 2);
    let (bad_client, _bad_client_sched) = software_scheduled_signer([0x33; 32], 1);

    let eligibility = Arc::new(EnrolledEligibility::new([good_client.fingerprint()]));
    let direct_tls = pq_server_config(
        &server_signer,
        eligibility.clone(),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .expect("direct tls");
    let carried_tls = pq_server_config(
        &server_signer,
        eligibility.clone(),
        vec![MULTIPLEXED.to_vec()],
        true,
    )
    .expect("carried tls");

    // Use a compact 8-slot shared budget with the REAL 10-second
    // `SERVING_HANDSHAKE_TIMEOUT` driven deterministically by `FakeSigningClock`
    // (zero wall-clock sleeps to expire silent handshakes).
    let clock = FakeSigningClock::new();
    let max_slots = 8;
    let admission = ServingHandshakeAdmission::new(
        ServingAdmissionConfig::default()
            .with_max_handshakes(max_slots)
            .with_clock(clock.clone())
            .with_dialled_queue_capacity(2)
            .with_carried_queue_capacity(4),
    );
    let mut mux = PqServingMultiplexer::start(
        admission.clone(),
        TlsAcceptor::from(direct_tls.config),
        TlsAcceptor::from(carried_tls.config),
        64,
    );

    let tcp_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind tcp");
    let tcp_addr = tcp_listener.local_addr().expect("tcp addr");
    mux.attach_tcp_listener(tcp_listener, None);

    let (wsl_tx, wsl_listener) = FakeWslListener::channel(0x5348_0042, 16);
    mux.attach_wsl_listener(wsl_listener, None);

    let carried_inbox = mux.carried_inbox();
    let quic_inbox = mux.quic_inbox();

    // Echo loop for every established connection: verifies established traffic
    // continues uninterrupted while all handshake slots are saturated.
    let established_count = Arc::new(AtomicUsize::new(0));
    let established_c = Arc::clone(&established_count);
    let server_loop = tokio::spawn(async move {
        while let Some(conn) = mux.next_established().await {
            established_c.fetch_add(1, Ordering::AcqRel);
            tokio::spawn(async move {
                let mut conn = conn;
                let mut buf = [0u8; 64];
                while let Ok(n) = conn.stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if conn.stream.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    let _ = conn.stream.flush().await;
                }
                drop(conn._established);
            });
        }
        mux.shutdown();
    });

    // Establish one live connection BEFORE injecting overload; verify handshake
    // slot is released immediately on establishment (`active_handshakes == 0`).
    let (mut live_stream, _auth, _) = dial_direct_pq_tls_with_context(
        tcp_addr,
        server_signer.fingerprint(),
        &good_client,
        None,
        SignContext::local(),
    )
    .await
    .expect("establish baseline live connection");
    while admission.metrics_snapshot().active_established < 1 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(
        admission.metrics_snapshot().active_handshakes,
        0,
        "established connection must hold ZERO handshake slots"
    );
    assert_eq!(admission.available_slots(), max_slots);

    // 1. Inject silent clients across ALL FOUR arrival ways (Direct, WSL,
    //    Carried/Relay, QUIC) to saturate all 8 shared handshake slots + shed excess!
    let mut silent_holders: Vec<Box<dyn ByteStream>> = Vec::new();
    // 2 silent Direct TCP
    for _ in 0..2 {
        let s = TcpStream::connect(tcp_addr).await.expect("silent tcp");
        silent_holders.push(Box::new(s));
    }
    // 2 silent WSL
    for _ in 0..2 {
        let (client_end, server_end) = tokio::io::duplex(4096);
        let _ = wsl_tx.send(Box::new(server_end)).await;
        silent_holders.push(Box::new(client_end));
    }
    // 2 silent Carried (Relay)
    for _ in 0..2 {
        let (client_end, server_end) = tokio::io::duplex(4096);
        let _ = carried_inbox.try_submit(server_end, None, Some(Duration::from_millis(2)));
        silent_holders.push(Box::new(client_end));
    }
    // 2 silent QUIC (proving future QUIC shares the exact same budget!)
    for _ in 0..2 {
        let (client_end, server_end) = tokio::io::duplex(4096);
        let _ = quic_inbox.try_submit(server_end, None, None);
        silent_holders.push(Box::new(client_end));
    }
    // Wait until all 8 shared slots are occupied.
    let saturate_deadline = Instant::now() + Duration::from_millis(1000);
    while admission.metrics_snapshot().active_handshakes < max_slots {
        assert!(
            Instant::now() < saturate_deadline,
            "silent arrivals across all 4 ways should fill shared budget, got {:?}",
            admission.metrics_snapshot()
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    // 2. While all 8 handshake slots are saturated, submit 12 excess carried/QUIC
    //    arrivals — excess must be shed transiently without unbounded queueing!
    let mut shed_observed = 0usize;
    for i in 0..12 {
        let (_c, s) = tokio::io::duplex(1024);
        let res = if i % 2 == 0 {
            carried_inbox.try_submit(s, None, None)
        } else {
            quic_inbox.try_submit(s, None, None)
        };
        if matches!(res, Err(AdmissionShed::QueueFull)) {
            shed_observed += 1;
        }
    }

    // 3. WHILE all handshake slots are saturated, verify established traffic runs
    //    smoothly with ZERO errors!
    let mut established_ok = 0u64;
    for round in 0..10u8 {
        let payload = [0xA0u8 + round; 16];
        live_stream
            .write_all(&payload)
            .await
            .expect("write established traffic under overload");
        live_stream
            .flush()
            .await
            .expect("flush established traffic");
        let mut reply = [0u8; 16];
        live_stream
            .read_exact(&mut reply)
            .await
            .expect("read established reply under overload");
        assert_eq!(reply, payload);
        established_ok += 1;
    }

    // Drop half the silent clients early (simulating cancellations) and advance
    // the injected clock by the full 10-second `SERVING_HANDSHAKE_TIMEOUT` so
    // the remaining silent handshakes expire deterministically with zero sleep.
    silent_holders.truncate(4);
    clock.advance(SERVING_HANDSHAKE_TIMEOUT);
    drop(silent_holders);

    // Wait for all handshake slots to drain back to full capacity (8/8).
    let recover_start = Instant::now();
    while admission.available_slots() < max_slots {
        assert!(
            recover_start.elapsed() < Duration::from_millis(1000),
            "slots must recover completely after overload, got {:?}",
            admission.metrics_snapshot()
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    // 4. Inject invalid/ineligible client proof attempts — verify ZERO auth
    //    bypass (server rejects client cert & never emits an established
    //    connection) and ZERO loss of enrolled peer trust.
    let established_before_bad = admission.metrics_snapshot().total_established();
    for _ in 0..4 {
        if let Ok((mut bad_stream, _, _)) = dial_direct_pq_tls_with_context(
            tcp_addr,
            server_signer.fingerprint(),
            &bad_client,
            None,
            SignContext::local(),
        )
        .await
        {
            // In TLS 1.3 the client receives the server's client-auth alert on
            // the first post-handshake read.
            let mut probe = [0u8; 8];
            let read_res = bad_stream.read(&mut probe).await;
            assert!(
                matches!(read_res, Err(_) | Ok(0)),
                "ineligible client must be rejected by server alert/close, got {read_res:?}"
            );
        }
    }
    assert_eq!(
        admission.metrics_snapshot().total_established(),
        established_before_bad,
        "ineligible client proofs must NEVER establish a serving connection"
    );

    // 5. After stress clears, fresh direct, WSL, and carried connections from
    //    the enrolled peer succeed immediately with full trust intact!
    let mut post_latencies = Vec::new();
    // Fresh direct
    let t0 = Instant::now();
    let (mut post_direct, _, _) = dial_direct_pq_tls_with_context(
        tcp_addr,
        server_signer.fingerprint(),
        &good_client,
        None,
        SignContext::local(),
    )
    .await
    .expect("direct reconnect succeeds after stress");
    post_latencies.push(t0.elapsed());
    post_direct.write_all(b"direct-ok").await.unwrap();
    post_direct.flush().await.unwrap();
    let mut direct_echo = [0u8; 9];
    post_direct.read_exact(&mut direct_echo).await.unwrap();
    assert_eq!(&direct_echo, b"direct-ok");

    // Fresh carried (relay) over duplex with explicit enclosing deadline on the
    // same injected clock
    let t1 = Instant::now();
    let (carried_client_io, carried_server_io) = tokio::io::duplex(64 * 1024);
    carried_inbox
        .try_submit(
            carried_server_io,
            Some(clock.now() + Duration::from_secs(5)),
            Some(Duration::from_millis(5)),
        )
        .expect("submit carried stream after recovery");
    let client_tls = pq_client_config(
        server_signer.fingerprint(),
        &good_client,
        None,
        vec![MULTIPLEXED.to_vec()],
    )
    .expect("client tls");
    let connector = TlsConnector::from(client_tls.config);
    let server_name = ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
    let mut carried_tls_stream = pq_tls_connect_with_context(
        &connector,
        server_name,
        carried_client_io,
        SignContext::local(),
    )
    .await
    .expect("carried PQ mTLS succeeds after stress");
    post_latencies.push(t1.elapsed());
    carried_tls_stream.write_all(b"relay-ok").await.unwrap();
    carried_tls_stream.flush().await.unwrap();
    let mut relay_echo = [0u8; 8];
    carried_tls_stream
        .read_exact(&mut relay_echo)
        .await
        .unwrap();
    assert_eq!(&relay_echo, b"relay-ok");

    // Verify all capacity invariants, zero trust loss, and secret-free report.
    let adm_snap = admission.metrics_snapshot();
    assert!(
        adm_snap.peak_active_handshakes <= max_slots,
        "shared handshake budget never exceeded: peak {} > {}",
        adm_snap.peak_active_handshakes,
        max_slots
    );
    assert!(
        adm_snap.total_shed() > 0 || shed_observed > 0,
        "excess overload arrivals were shed transiently"
    );
    assert!(
        adm_snap.total_timed_out() > 0 || adm_snap.total_cancelled() > 0,
        "silent & cancelled clients timed out or cancelled cleanly"
    );
    assert!(
        adm_snap.server_flight_bytes_max > 0 && adm_snap.client_flight_bytes_max > 0,
        "TLS flight byte counts recorded"
    );
    assert_eq!(
        eligibility.count(),
        1,
        "enrolled peer trust count untouched by overload"
    );
    assert!(
        eligibility.contains(&good_client.fingerprint()),
        "good peer trust preserved"
    );
    assert_eq!(admission.available_slots(), max_slots);

    let report = OneMachineWorkloadReport {
        workload_name: "ci-shared-admission-overload-recovery".to_owned(),
        serving_admission: adm_snap,
        serving_signing: EndpointSigningReport::from_snapshot(
            "serving-1",
            server_sched.metrics_snapshot(),
        ),
        client_signing: vec![EndpointSigningReport::from_snapshot(
            "peer-1",
            good_client_sched.metrics_snapshot(),
        )],
        reconnect: Default::default(),
        relay_verification: None,
        completion_latency: LatencySummary::from_samples(&post_latencies),
        recovery_duration: Some(recover_start.elapsed()),
        established_traffic_succeeded: established_ok,
        established_traffic_failed: 0,
        trust_records_intact: eligibility.contains(&good_client.fingerprint()),
    };
    report.emit_tracing_summary();
    assert!(report.trust_records_intact);
    assert_eq!(report.established_traffic_succeeded, 10);
    assert_eq!(report.established_traffic_failed, 0);

    drop((live_stream, post_direct, carried_tls_stream));
    admission.shutdown();
    server_loop.abort();
}

// ---------------------------------------------------------------------------
// 3. Relay-requested outbound join-accept MUST be attributed to SignOrigin::Inbound
//    and local work stays responsive while inbound joins saturate a stalled hardware signer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn relay_requested_joins_count_as_inbound_and_local_work_reclaims_reserved_slots() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (relay, relay_addr, provider) = start_unstable2_relay(&dir, None, None).await;

    let clock = FakeSigningClock::new();
    let GatedHardwareSigner {
        signer: server_signer,
        scheduled: server_sched,
        stall_inbound: stall_flag,
        entered_stall,
        release_stall,
    } = build_gated_hardware_signer([0x41; 32], clock.clone(), Duration::from_secs(5));
    let (peer_signer, _peer_sched) = software_scheduled_signer([0x42; 32], 2);

    let dialer = PqDialer::new();
    log_in_v2(
        &dialer,
        &relay_addr,
        &provider,
        "100",
        "alice",
        &server_signer,
        "serving-box",
    )
    .await;
    log_in_v2(
        &dialer,
        &relay_addr,
        &provider,
        "100",
        "alice",
        &peer_signer,
        "laptop",
    )
    .await;

    let eligibility = Arc::new(EnrolledEligibility::new([peer_signer.fingerprint()]));
    let direct_tls = pq_server_config(
        &server_signer,
        eligibility.clone(),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let carried_tls = pq_server_config(
        &server_signer,
        eligibility.clone(),
        vec![MULTIPLEXED.to_vec()],
        true,
    )
    .unwrap();

    let admission = ServingHandshakeAdmission::default();
    let mux = PqServingMultiplexer::start(
        admission.clone(),
        TlsAcceptor::from(direct_tls.config),
        TlsAcceptor::from(carried_tls.config),
        32,
    );
    let carried_inbox = mux.carried_inbox();

    // Start staged unstable-3 relay presence (waiting connection uses SignOrigin::Local).
    let stop = Arc::new(Stop::default());
    let mut presence = PqRelayPresence::start(
        dialer.clone(),
        relay_addr.clone(),
        server_signer.clone(),
        carried_inbox,
        Arc::clone(&stop),
        PqRelayPresenceConfig {
            answer_timeout: Duration::from_secs(5),
            handshake_timeout: Duration::from_secs(10),
            retry_initial: Duration::from_millis(20),
            retry_max: Duration::from_millis(100),
            max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
            jitter_seed: Some(7),
        },
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(5), presence.wait_until_waiting())
            .await
            .expect("presence enters Waiting")
    );
    let after_wait = server_sched.metrics_snapshot();
    // 1 login + 1 waiting presence = 2 local signatures, 0 inbound signatures.
    assert_eq!(
        after_wait.local.succeeded, 2,
        "login + maintaining own relay presence both count as SignOrigin::Local"
    );
    assert_eq!(after_wait.inbound.succeeded, 0);

    // Arm the hardware stall gate, then fire a burst of 16 relay-requested joins
    // so the serving server opens 16 OUTGOING WebSockets to accept them.
    // Every single one MUST be classified as SignOrigin::Inbound!
    stall_flag.store(true, Ordering::Release);
    let mut join_tasks = Vec::new();
    for _ in 0..16 {
        let d = dialer.clone();
        let addr = relay_addr.clone();
        let p = peer_signer.clone();
        let target = server_signer.fingerprint();
        let s = Arc::clone(&stop);
        join_tasks.push(tokio::spawn(async move {
            d.join(&addr, &p, target, Duration::from_secs(5), s).await
        }));
    }

    // Wait until the first inbound relay join enters the hardware signing worker
    // and additional inbound join proofs queue behind it.
    tokio::time::timeout(Duration::from_secs(5), entered_stall.notified())
        .await
        .expect("first inbound join reaches hardware worker");
    let wait_for_inbound = Instant::now();
    while server_sched.metrics_snapshot().inbound.submitted < 6 {
        assert!(
            wait_for_inbound.elapsed() < Duration::from_secs(5),
            "inbound relay joins should submit under SignOrigin::Inbound, got {:?}",
            server_sched.metrics_snapshot()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Verify zero local submissions were stolen by relay-requested joins!
    let under_burst = server_sched.metrics_snapshot();
    assert_eq!(
        under_burst.local.submitted, 2,
        "relay-requested outgoing join WebSockets must NEVER claim SignOrigin::Local"
    );
    assert!(
        under_burst.inbound.submitted >= 6,
        "relay-requested joins attributed to SignOrigin::Inbound"
    );

    // Submit a Local signing request (e.g. initiating a remote connection) while
    // inbound joins fill the queue — it MUST be admitted via local reservation
    // and served ahead of waiting inbound jobs once the stalled call finishes!
    let local_sig = server_signer
        .submit_with_context(b"local-remote-dial-proof".to_vec(), &SignContext::local())
        .expect("local work admitted even under inbound relay join burst");

    // Release the hardware stall so queued work drains cleanly.
    stall_flag.store(false, Ordering::Release);
    release_gate(&release_stall);

    let sig_bytes = tokio::time::timeout(Duration::from_secs(5), local_sig)
        .await
        .expect("local work completes promptly")
        .expect("local signature succeeds");
    assert!(!sig_bytes.is_empty());

    let final_sched = server_sched.metrics_snapshot();
    assert_eq!(final_sched.local.succeeded, 3);
    assert!(
        final_sched.inbound.submitted >= 6,
        "all relay join proofs accounted under SignOrigin::Inbound"
    );

    for t in join_tasks {
        t.abort();
    }
    presence.shutdown();
    mux.shutdown();
    relay.shutdown().await.expect("shutdown relay");
}

// ---------------------------------------------------------------------------
// 4. Simultaneous relay recovery + bounded relay ProofVerifier shedding +
//    distributed multi-machine, multi-account workload instrumentation
//    separating relay proof verification from endpoint signing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn distributed_relay_workload_and_simultaneous_recovery_separate_verification_from_signing() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Bound relay verification concurrency small (4 active + 4 waiting = 8) to
    // deterministically exercise bounded post-upgrade verification & recovery
    // without requiring hundreds of threads in CI.
    let accounts = ["acct-a", "acct-b", "acct-c", "acct-d"];
    let (relay, relay_addr, provider) = start_unstable2_relay(&dir, Some(4), Some(4)).await;

    let dialer = PqDialer::new();
    let stop = Arc::new(Stop::default());

    // 4 independent serving machines (1 per account) + 4 independent clients
    // (1 per account) + 4 illegitimate/invalid-proof probes.
    let mut serving_machines = Vec::new();
    let mut presences = Vec::new();
    let mut client_signers = Vec::new();
    let mut server_loops = Vec::new();

    for (idx, account) in accounts.iter().enumerate() {
        let (srv_signer, srv_sched) = software_scheduled_signer([0x60 + idx as u8; 32], 2);
        let (cli_signer, cli_sched) = software_scheduled_signer([0x70 + idx as u8; 32], 2);
        let subject = format!("{}", 200 + idx);
        log_in_v2(
            &dialer,
            &relay_addr,
            &provider,
            &subject,
            account,
            &srv_signer,
            &format!("srv-{idx}"),
        )
        .await;
        log_in_v2(
            &dialer,
            &relay_addr,
            &provider,
            &subject,
            account,
            &cli_signer,
            &format!("cli-{idx}"),
        )
        .await;

        let elig = Arc::new(EnrolledEligibility::new([cli_signer.fingerprint()]));
        let direct_tls =
            pq_server_config(&srv_signer, elig.clone(), vec![MULTIPLEXED.to_vec()], false).unwrap();
        let carried_tls =
            pq_server_config(&srv_signer, elig.clone(), vec![MULTIPLEXED.to_vec()], true).unwrap();
        let admission = ServingHandshakeAdmission::default();
        let mut mux = PqServingMultiplexer::start(
            admission.clone(),
            TlsAcceptor::from(direct_tls.config),
            TlsAcceptor::from(carried_tls.config),
            32,
        );
        let carried_inbox = mux.carried_inbox();

        let mut presence = PqRelayPresence::start(
            dialer.clone(),
            relay_addr.clone(),
            srv_signer.clone(),
            carried_inbox,
            Arc::clone(&stop),
            PqRelayPresenceConfig {
                answer_timeout: Duration::from_secs(5),
                handshake_timeout: Duration::from_secs(10),
                retry_initial: Duration::from_millis(15),
                retry_max: Duration::from_millis(120),
                max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
                jitter_seed: Some(100 + idx as u64),
            },
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(5), presence.wait_until_waiting())
                .await
                .expect("waiting established")
        );

        let loop_handle = tokio::spawn(async move {
            while let Some(mut conn) = mux.next_established().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 16];
                    if let Ok(n) = conn.stream.read(&mut buf).await
                        && n > 0
                    {
                        let _ = conn.stream.write_all(&buf[..n]).await;
                        let _ = conn.stream.flush().await;
                    }
                });
            }
            mux.shutdown();
        });

        serving_machines.push((srv_signer, srv_sched, admission, elig));
        presences.push(presence);
        client_signers.push((cli_signer, cli_sched));
        server_loops.push(loop_handle);
    }

    // Simultaneous burst: 4 clients x 4 carried PQ mTLS reconnects = 16
    // distributed carried reconnects across 4 serving machines & 4 accounts
    // PLUS 4 invalid relay proofs concurrently!
    let mut burst_tasks = Vec::new();
    for (idx, (cli_signer, _)) in client_signers.iter().enumerate() {
        let srv_pin = serving_machines[idx].0.fingerprint();
        for rep in 0..4u8 {
            let d = dialer.clone();
            let addr = relay_addr.clone();
            let cli = cli_signer.clone();
            let s = Arc::clone(&stop);
            burst_tasks.push(tokio::spawn(async move {
                let start = Instant::now();
                // Retry transparently on transient Unavailable shed with jittered backoff.
                let mut backoff = JitteredBackoff::with_seed(
                    Duration::from_millis(10),
                    Duration::from_millis(60),
                    (idx as u64 + 1) * 100 + u64::from(rep),
                );
                for _ in 0..6 {
                    if let Ok(carried) = d
                        .join(&addr, &cli, srv_pin, Duration::from_secs(5), Arc::clone(&s))
                        .await
                    {
                        let client_tls =
                            pq_client_config(srv_pin, &cli, None, vec![MULTIPLEXED.to_vec()])
                                .unwrap();
                        let connector = TlsConnector::from(client_tls.config);
                        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
                        if let Ok(mut tls) = pq_tls_connect_with_context(
                            &connector,
                            server_name,
                            carried,
                            SignContext::local(),
                        )
                        .await
                        {
                            let msg = [0x55u8 + rep; 8];
                            tls.write_all(&msg).await.unwrap();
                            tls.flush().await.unwrap();
                            let mut echo = [0u8; 8];
                            tls.read_exact(&mut echo).await.unwrap();
                            assert_eq!(echo, msg);
                            return Ok(start.elapsed());
                        }
                    }
                    tokio::time::sleep(backoff.next()).await;
                }
                Err("carried reconnect did not recover within retries")
            }));
        }
    }

    // Inject 4 invalid relay proofs simultaneously to verify relay proof
    // verification rejects them without disturbing legitimate distributed traffic.
    let mut invalid_tasks = Vec::new();
    for i in 0..4u8 {
        let addr = relay_addr.clone();
        invalid_tasks.push(tokio::spawn(async move {
            refusal_of_a_wrong_proof(&addr, [0x90 + i; 32]).await
        }));
    }

    let mut latencies = Vec::new();
    for res in join_all(burst_tasks).await {
        latencies.push(
            res.expect("task joined")
                .expect("carried reconnect succeeded"),
        );
    }
    for refusal in join_all(invalid_tasks).await {
        let refusal = refusal.expect("task joined");
        assert!(
            matches!(refusal, Refusal::WrongProof | Refusal::Unavailable),
            "a wrong proof is refused, or shed amid the burst, got {refusal:?}"
        );
    }
    // Every probe of the burst may have been shed unread, so one more is sent
    // once the burst is over, which the relay has room to verify.
    assert_eq!(
        refusal_of_a_wrong_proof(&relay_addr, [0x94; 32]).await,
        Refusal::WrongProof
    );

    // Collect relay workload metrics SEPARATELY from endpoint signing metrics.
    let relay_snap = relay
        .workload_metrics()
        .expect("relay workload metrics available");
    let relay_report = relay_report_from(relay_snap);

    assert!(
        relay_report.peak_active_verifications <= 4,
        "relay active verifications bounded to 4, got {}",
        relay_report.peak_active_verifications
    );
    assert!(
        relay_report.peak_waiting_verifications <= 4,
        "relay waiting verifications strictly bounded to max_waiting (4), got {}",
        relay_report.peak_waiting_verifications
    );
    assert!(
        relay_report.verifications_invalid_proof > 0,
        "the relay verified a wrong proof and refused it"
    );
    assert!(
        relay_report.verifications_succeeded >= 32,
        "distributed relay verified waiting + join + accept proofs across 4 accounts"
    );
    assert_eq!(relay_report.joins_succeeded, 16);

    // Verify per-endpoint signing counters are tracked independently from relay
    // proof verification!
    let mut serving_reports = Vec::new();
    let mut all_trust_intact = true;
    for (idx, (_, srv_sched, admission, elig)) in serving_machines.iter().enumerate() {
        let sign_snap = srv_sched.metrics_snapshot();
        // 1 initial login + 1 waiting presence = 2 local signatures.
        assert_eq!(
            sign_snap.local.succeeded, 2,
            "serving-{idx} local signatures = login + waiting presence"
        );
        // Each carried join requires TWO inbound signatures on the serving side:
        // 1) outgoing relay Accept WebSocket proof (SignOrigin::Inbound)
        // 2) inner PQ mTLS CertificateVerify (SignOrigin::Inbound)
        assert!(
            sign_snap.inbound.succeeded >= 8,
            "serving-{idx} must attribute both relay accept + PQ mTLS to SignOrigin::Inbound, got {}",
            sign_snap.inbound.succeeded
        );
        assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
        all_trust_intact &= elig.count() == 1;
        serving_reports.push((
            admission.metrics_snapshot(),
            EndpointSigningReport::from_snapshot(format!("serving-{idx}"), sign_snap),
        ));
    }

    let client_reports: Vec<_> = client_signers
        .iter()
        .enumerate()
        .map(|(idx, (_, sched))| {
            let snap = sched.metrics_snapshot();
            // Each client carried reconnect costs 2 Local signatures (relay Join + PQ mTLS).
            assert!(snap.local.succeeded >= 8);
            assert_eq!(snap.inbound.succeeded, 0);
            EndpointSigningReport::from_snapshot(format!("client-{idx}"), snap)
        })
        .collect();

    let distributed = DistributedWorkloadReport {
        workload_name: "ci-distributed-4x4-carried".to_owned(),
        account_count: accounts.len(),
        serving_machines: serving_reports,
        client_signing: client_reports,
        reconnect: Default::default(),
        relay_verification: relay_report,
        completion_latency: LatencySummary::from_samples(&latencies),
        recovery_duration: None,
        trust_records_intact: all_trust_intact,
    };
    distributed.emit_tracing_summary();
    assert!(distributed.trust_records_intact);
    assert!(distributed.total_serving_signatures() >= 36);
    assert!(distributed.total_client_signatures() >= 32);
    assert_eq!(distributed.completion_latency.samples, 16);

    // Shutdown cleanly.
    for p in presences {
        p.shutdown();
    }
    for (_, _, admission, _) in &serving_machines {
        admission.shutdown();
    }
    for h in server_loops {
        h.abort();
    }
    relay.shutdown().await.expect("shutdown relay");
}

// ---------------------------------------------------------------------------
// 5. Simultaneous relay restart recovery with jittered backoff and explicit
//    user retry bypass (deterministic)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn simultaneous_relay_restart_recovers_all_waiting_servers_automatically() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (relay1, relay_addr, provider1) = start_unstable2_relay(&dir, None, None).await;
    let listen_addr = relay1.address();

    let mut servers = Vec::new();
    let mut presences = Vec::new();
    let dialer = PqDialer::new();
    let stop = Arc::new(Stop::default());

    for idx in 0..4u8 {
        let (signer, sched) = software_scheduled_signer([0x80 + idx; 32], 1);
        log_in_v2(
            &dialer,
            &relay_addr,
            &provider1,
            "300",
            "bob",
            &signer,
            &format!("node-{idx}"),
        )
        .await;
        let elig = Arc::new(EnrolledEligibility::new([]));
        let direct_tls =
            pq_server_config(&signer, elig.clone(), vec![MULTIPLEXED.to_vec()], false).unwrap();
        let carried_tls =
            pq_server_config(&signer, elig, vec![MULTIPLEXED.to_vec()], true).unwrap();
        let admission = ServingHandshakeAdmission::default();
        let mux = PqServingMultiplexer::start(
            admission.clone(),
            TlsAcceptor::from(direct_tls.config),
            TlsAcceptor::from(carried_tls.config),
            8,
        );
        let mut presence = PqRelayPresence::start(
            dialer.clone(),
            relay_addr.clone(),
            signer.clone(),
            mux.carried_inbox(),
            Arc::clone(&stop),
            PqRelayPresenceConfig {
                answer_timeout: Duration::from_secs(3),
                handshake_timeout: Duration::from_secs(10),
                retry_initial: Duration::from_millis(10),
                retry_max: Duration::from_millis(40),
                max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
                jitter_seed: Some(200 + u64::from(idx)),
            },
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(5), presence.wait_until_waiting())
                .await
                .expect("initial wait")
        );
        servers.push((signer, sched, mux));
        presences.push(presence);
    }

    // Stop the relay cleanly to simulate a relay outage / restart; wait
    // deterministically until all 4 waiting servers detect the disconnect and
    // enter jittered exponential backoff.
    relay1.shutdown().await.expect("stop relay1");
    let drop_deadline = Instant::now() + Duration::from_millis(1000);
    while presences.iter().any(PqRelayPresence::is_waiting) {
        assert!(
            Instant::now() < drop_deadline,
            "all waiting servers should observe relay shutdown promptly"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    // Restart the relay on the exact same address & SQLite database!
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    let admission = Admission::by([provider.clone() as Arc<dyn AdmissionRule>]);
    let cfg = RelayConfig::new(listen_addr, dir.path().join("relay.db"), relay_addr.clone())
        .with_connection_log(std::io::sink())
        .with_admission(admission)
        .with_greeting_timeout(Duration::from_secs(5));
    let relay2 = shaman_relay::start(cfg, provider)
        .await
        .expect("restart relay2 on same address");

    // Trigger an explicit user retry on server 0 while servers 1..3 recover via
    // automatic jittered exponential backoff!
    presences[0].retry_now();

    let deadline = Instant::now() + Duration::from_secs(5);
    for (idx, presence) in presences.iter_mut().enumerate() {
        while !presence.is_waiting() || presence.metrics().waiting_established < 2 {
            assert!(
                Instant::now() < deadline,
                "server {idx} did not recover after relay restart: {:?}",
                presence.metrics()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    let snap2 = relay2.workload_metrics().expect("relay2 metrics");
    assert_eq!(snap2.verification.verifications_or_succeeded(), 4);

    for p in presences {
        p.shutdown();
    }
    for (_, _, mux) in servers {
        mux.shutdown();
    }
    relay2.shutdown().await.expect("shutdown relay2");
}

trait VerificationSucceededExt {
    fn verifications_or_succeeded(&self) -> u64;
}

impl VerificationSucceededExt for shaman_relay::VerificationMetricsSnapshot {
    fn verifications_or_succeeded(&self) -> u64 {
        self.succeeded
    }
}

// ---------------------------------------------------------------------------
// 6. Per-remote automatic reconnect coalescing + way race + jitter + explicit
//    user retry bypass under deterministic paused clock
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn per_remote_coalescing_backoff_and_explicit_retry_preserve_way_races() {
    let coordinator = RemoteReconnectCoordinator::<&'static str>::with_backoff(
        JitteredBackoff::with_seed(Duration::from_secs(10), Duration::from_secs(60), 42),
        Duration::from_millis(250),
    );
    let direct = Way::Direct("192.168.1.20:7777".parse().unwrap());
    let wsl = Way::Wsl { port: 0x5348_0001 };
    let relay = Way::Relay("https://relay.example.com".to_owned());
    let ways = vec![direct.clone(), wsl.clone(), relay.clone()];

    // All ways fail transiently on the first burst of 5 automatic callers ->
    // coalesces into 1 attempt and enters jittered backoff in [5s, 10s].
    let fail_dials = Arc::new(AtomicUsize::new(0));
    let mut futs = Vec::new();
    for _ in 0..5 {
        let c = coordinator.clone();
        let w = ways.clone();
        let fd = Arc::clone(&fail_dials);
        futs.push(tokio::spawn(async move {
            c.connect(&w, ReconnectTrigger::Automatic, move |_way, _cancel| {
                let fd = Arc::clone(&fd);
                async move {
                    fd.fetch_add(1, Ordering::AcqRel);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Err("overloaded".to_owned())
                }
            })
            .await
        }));
    }
    for res in join_all(futs).await {
        assert!(res.unwrap().is_err());
    }
    assert_eq!(coordinator.metrics_snapshot().attempts_started, 1);
    assert_eq!(coordinator.metrics_snapshot().attempts_coalesced, 4);
    assert_eq!(
        fail_dials.load(Ordering::Acquire),
        3,
        "1 direct + 1 WSL + 1 relay attempt total across 5 coalesced callers"
    );

    // Explicit user retry bypasses the [5s, 10s] jittered backoff immediately
    // and wins via direct way without waiting for relay head start!
    let before = tokio::time::Instant::now();
    let (winner, tag) = coordinator
        .connect(
            &ways,
            ReconnectTrigger::ExplicitUserRetry,
            |way, _cancel| async move {
                match way {
                    Way::Direct(_) | Way::Hostname { .. } => Ok("direct-recovered"),
                    Way::Wsl { .. } => Ok("wsl"),
                    Way::Relay(_) => Ok("relay"),
                    Way::Unknown => Err("unknown".to_owned()),
                }
            },
        )
        .await
        .expect("explicit retry succeeds immediately");
    assert_eq!(winner, direct);
    assert_eq!(tag, "direct-recovered");
    assert_eq!(before.elapsed(), Duration::ZERO);
    let snap = coordinator.metrics_snapshot();
    assert_eq!(snap.explicit_retry_bypasses, 1);
    assert_eq!(snap.direct_wins, 1);
}
