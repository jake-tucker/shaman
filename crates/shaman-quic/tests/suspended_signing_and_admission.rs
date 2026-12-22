//! Regression tests for #1182: non-blocking QUIC TLS 1.3 signing suspension,
//! shared 64-slot serving admission across TCP and QUIC, local reservations,
//! 2:1 fairness, one hardware worker per identity, bounded software workers,
//! hybrid jobs as one, one reopen, queue expiry, inbound relay classification,
//! overload shedding, queued cancellation, late disposal, permit recovery, and
//! zero weaker retries.
//!
//! All fixtures are synthetic and all deadlines/gates are deterministic or
//! millisecond-scale (zero production-scale sleeps).

mod common;

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use common::{AllowAll, loopback_v4};
use noq::{Endpoint, TransportConfig};
use noq_proto::{
    Side, TransportErrorCode,
    crypto::{ClientConfig as _, EncryptionLevel, ServerConfig as _},
    transport_parameters::TransportParameters,
};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::{
    AlertDescription, Error as TlsError, SignatureAlgorithm, SignatureScheme,
    pki_types::{ServerName, SubjectPublicKeyInfoDer},
    quic::{
        ClientConnection as RustlsQuicClientConnection,
        ServerConnection as RustlsQuicServerConnection, Space, Version as RustlsQuicVersion,
    },
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{
    AttemptGuard, CanonicalIdentity, FakeSigningClock, HardwareSigningJob, IdentityKind,
    IdentitySigner, JobFailure, LOCAL_RESERVED_SLOTS, MAX_WAITING_SIGNATURES, P256PublicKey,
    ScheduledSigner, SignCancelToken, SignContext, SignOrigin, Signer, SigningClock,
    SigningSchedulerConfig, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer, SoftwareSigningJob,
    testing::deterministic_signer,
    verify::{COMPOSITE_LABEL, composite_message_representative},
};
use shaman_pairing::pq::{
    admission::{
        AdmissionShed, ArrivalKind, SERVING_HANDSHAKES_AT_ONCE, ServingAdmissionConfig,
        ServingHandshakeAdmission, ServingHandshakeError,
    },
    enrolment::dial_direct_pq_tls_with_context,
    leaf::build_server_leaf,
    tls::pq_server_config,
};
use shaman_quic::{
    QUIC_V1_VERSION, QuicAcceptOptions, QuicAlpn, QuicCipherSuitePolicy, QuicClientConnectError,
    QuicConnectOptions, QuicPinnedClient, QuicServingHandshakeError, QuicTlsServerConfig,
    accept_quic_incoming, accept_quic_with_slot, connect_quic_with_context,
    extract_completed_peer_facts, extract_completed_server_facts, quic_v1_initial_suite,
};
use shaman_tls::rustls_signature_scheme;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
};
use tokio_rustls::TlsAcceptor;

// ---------------------------------------------------------------------------
// Deterministic synthetic signing gate & scripted hardware/software jobs
// ---------------------------------------------------------------------------

/// Blocking gate used by test hardware jobs to pause signing deterministically
/// at exact points without sleeping for production durations.
#[derive(Clone, Default)]
struct SignGate {
    state: Arc<(Mutex<GateState>, Condvar)>,
}

impl std::fmt::Debug for SignGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignGate").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct GateState {
    blocked: bool,
    entered: usize,
    waiters_blocked: usize,
    releases_remaining: usize,
}

impl SignGate {
    fn new(blocked: bool) -> Self {
        Self {
            state: Arc::new((
                Mutex::new(GateState {
                    blocked,
                    ..Default::default()
                }),
                Condvar::new(),
            )),
        }
    }

    fn set_blocked(&self, blocked: bool) {
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.blocked = blocked;
        if !blocked {
            cv.notify_all();
        }
    }

    fn release_all(&self) {
        self.set_blocked(false);
    }

    fn enter(&self) {
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.entered += 1;
        cv.notify_all();
        while st.blocked && st.releases_remaining == 0 {
            st.waiters_blocked += 1;
            cv.notify_all();
            st = cv.wait(st).unwrap();
            st.waiters_blocked -= 1;
        }
        if st.releases_remaining > 0 {
            st.releases_remaining -= 1;
        }
    }

    async fn wait_until_entered(&self, target: usize) {
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let (lock, cv) = &*state;
            let mut st = lock.lock().unwrap();
            while st.entered < target {
                st = cv.wait(st).unwrap();
            }
        })
        .await
        .expect("gate wait task");
    }

    async fn wait_until_blocked(&self, target_waiters: usize) {
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let (lock, cv) = &*state;
            let mut st = lock.lock().unwrap();
            while st.waiters_blocked < target_waiters {
                st = cv.wait(st).unwrap();
            }
        })
        .await
        .expect("gate blocked wait task");
    }

    fn entered_count(&self) -> usize {
        self.state.0.lock().unwrap().entered
    }
}

/// Scripted action executed by [`ScriptedHardwareJob`] on each `sign_attempt`.
enum ScriptedStep {
    Sign,
    HandleLost,
    Permanent,
}

/// Hardware ML-DSA-87 job with controllable blocking gate, scripted failures,
/// and reopen counter.
struct ScriptedHardwareJob {
    inner: SoftwareMlDsa87Signer,
    gate: SignGate,
    steps: Arc<Mutex<VecDeque<ScriptedStep>>>,
    reopen_calls: Arc<AtomicUsize>,
    sign_calls: Arc<AtomicUsize>,
}

impl HardwareSigningJob for ScriptedHardwareJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        self.sign_calls.fetch_add(1, Ordering::AcqRel);
        guard.check()?;
        // Simulates an uninterruptible native OS signing call blocking in the
        // kernel/hardware: once entered, it finishes and returns its result,
        // which `ScheduledSigner` discards as a late result if the caller
        // already departed.
        self.gate.enter();
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ScriptedStep::Sign);
        match step {
            ScriptedStep::Sign => self
                .inner
                .sign_pure(message)
                .map(|sig| sig.to_vec())
                .map_err(JobFailure::from),
            ScriptedStep::HandleLost => Err(JobFailure::HandleLost(
                "synthetic post-suspend handle lost".into(),
            )),
            ScriptedStep::Permanent => Err(JobFailure::Permanent(
                "synthetic permanent key invalidation".into(),
            )),
        }
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        self.reopen_calls.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

struct SpawnedHardwareFixture {
    signer: IdentitySigner,
    gate: SignGate,
    steps: Arc<Mutex<VecDeque<ScriptedStep>>>,
    reopen_calls: Arc<AtomicUsize>,
    sign_calls: Arc<AtomicUsize>,
}

fn spawn_scripted_hardware_signer(
    seed: [u8; 32],
    gate_initially_blocked: bool,
    config: SigningSchedulerConfig,
) -> SpawnedHardwareFixture {
    let gate = SignGate::new(gate_initially_blocked);
    let steps = Arc::new(Mutex::new(VecDeque::new()));
    let reopen_calls = Arc::new(AtomicUsize::new(0));
    let sign_calls = Arc::new(AtomicUsize::new(0));

    let gate_clone = gate.clone();
    let steps_clone = Arc::clone(&steps);
    let reopen_clone = Arc::clone(&reopen_calls);
    let sign_clone = Arc::clone(&sign_calls);

    let scheduled = ScheduledSigner::spawn_hardware(
        move || {
            let inner = SoftwareMlDsa87Signer::from_seed(&seed);
            let identity = CanonicalIdentity::hardware_ml_dsa_87(inner.public_key_bytes());
            Ok((
                identity,
                ScriptedHardwareJob {
                    inner,
                    gate: gate_clone,
                    steps: steps_clone,
                    reopen_calls: reopen_clone,
                    sign_calls: sign_clone,
                },
            ))
        },
        config,
    )
    .expect("spawn hardware scheduled signer");

    SpawnedHardwareFixture {
        signer: IdentitySigner::new(scheduled),
        gate,
        steps,
        reopen_calls,
        sign_calls,
    }
}

/// Hybrid (`HybridMlDsa65EcdsaP256Sha512`) job executing both P-256 and
/// ML-DSA-65 halves inside ONE hardware worker job, checking `AttemptGuard`
/// between halves so cancelled jobs stop before running half 2.
struct GatedHybridJob {
    mldsa65: SoftwareMlDsa65Signer,
    p256_key: EcdsaKeyPair,
    between_halves_gate: SignGate,
    half1_calls: Arc<AtomicUsize>,
    half2_calls: Arc<AtomicUsize>,
}

impl HardwareSigningJob for GatedHybridJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        let m_prime = composite_message_representative(message);

        // Half 1: hardware P-256 signature.
        self.half1_calls.fetch_add(1, Ordering::AcqRel);
        let rng = ring::rand::SystemRandom::new();
        let p256_sig = self
            .p256_key
            .sign(&rng, &m_prime)
            .map_err(|_| JobFailure::Permanent("synthetic P-256 sign failed".into()))?;

        // Pause between halves if gated, then re-check guard before spending
        // CPU on ML-DSA-65.
        self.between_halves_gate.enter();
        guard.check()?;

        // Half 2: ML-DSA-65 signature with RFC 10073 composite label.
        self.half2_calls.fetch_add(1, Ordering::AcqRel);
        let mldsa_sig = self
            .mldsa65
            .sign_with_context(&m_prime, COMPOSITE_LABEL)
            .map_err(JobFailure::from)?;

        let mut composite = Vec::with_capacity(mldsa_sig.len() + p256_sig.as_ref().len());
        composite.extend_from_slice(&mldsa_sig);
        composite.extend_from_slice(p256_sig.as_ref());
        Ok(composite)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        Ok(())
    }
}

fn spawn_gated_hybrid_signer(
    seed: [u8; 32],
    gate_initially_blocked: bool,
    config: SigningSchedulerConfig,
) -> (IdentitySigner, SignGate, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let gate = SignGate::new(gate_initially_blocked);
    let half1 = Arc::new(AtomicUsize::new(0));
    let half2 = Arc::new(AtomicUsize::new(0));
    let gate_clone = gate.clone();
    let h1 = Arc::clone(&half1);
    let h2 = Arc::clone(&half2);

    let scheduled = ScheduledSigner::spawn_hardware(
        move || {
            let mldsa65 = SoftwareMlDsa65Signer::from_seed(&seed);
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
                .expect("generate P-256");
            let p256_key =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("load P-256 key");
            let p256_pub = P256PublicKey::from_uncompressed(p256_key.public_key().as_ref())
                .expect("valid P-256 pubkey");
            let identity = CanonicalIdentity::hybrid(mldsa65.public_key_bytes(), p256_pub);
            Ok((
                identity,
                GatedHybridJob {
                    mldsa65,
                    p256_key,
                    between_halves_gate: gate_clone,
                    half1_calls: h1,
                    half2_calls: h2,
                },
            ))
        },
        config,
    )
    .expect("spawn hybrid scheduled signer");

    (IdentitySigner::new(scheduled), gate, half1, half2)
}

/// Instrumented software ML-DSA-87 job measuring real concurrent CPU execution.
struct InstrumentedSoftwareJob {
    inner: SoftwareMlDsa87Signer,
    in_flight: Arc<AtomicUsize>,
    peak_in_flight: Arc<AtomicUsize>,
    gate: SignGate,
}

impl SoftwareSigningJob for InstrumentedSoftwareJob {
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        let now = self.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak_in_flight.fetch_max(now, Ordering::AcqRel);
        self.gate.enter();
        let res = match guard.check() {
            Ok(()) => self
                .inner
                .sign_pure(message)
                .map(|s| s.to_vec())
                .map_err(JobFailure::from),
            Err(err) => Err(JobFailure::from(err)),
        };
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        res
    }
}

/// Stock-like synchronous-only `rustls::sign::Signer` (does NOT override
/// `start_sign`), used solely by the dependency regression test to prove that
/// a synchronous blocking signing callback stalls an established QUIC
/// connection on the same endpoint when blocked.
#[derive(Clone, Debug)]
struct BlockingSyncOnlySigningKey {
    signer: IdentitySigner,
    gate: SignGate,
}

impl rustls::sign::SigningKey for BlockingSyncOnlySigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        let scheme = rustls_signature_scheme(self.signer.tls_scheme());
        offered
            .contains(&scheme)
            .then(|| Box::new(self.clone()) as Box<dyn rustls::sign::Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::Unknown(0)
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(
            self.signer.identity().spki_der(),
        ))
    }
}

impl rustls::sign::Signer for BlockingSyncOnlySigningKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, TlsError> {
        self.gate.enter();
        self.signer
            .sign(message)
            .map_err(|err| TlsError::General(err.to_string()))
    }

    fn scheme(&self) -> SignatureScheme {
        rustls_signature_scheme(self.signer.tls_scheme())
    }
}

/// Helper to spawn an echo loop on an established `noq::Connection`.
fn spawn_quic_echo_server(conn: noq::Connection) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((mut send, mut recv)) = conn.accept_bi().await {
            tokio::spawn(async move {
                if let Ok(data) = recv.read_to_end(64 * 1024).await {
                    let _ = send.write_all(&data).await;
                    let _ = send.finish();
                }
            });
        }
    })
}

async fn quic_echo_roundtrip(conn: &noq::Connection, payload: &[u8]) -> Vec<u8> {
    let (mut send, mut recv) = conn.open_bi().await.expect("open bi stream");
    send.write_all(payload).await.expect("write stream");
    send.finish().expect("finish stream");
    recv.read_to_end(64 * 1024).await.expect("read echo")
}

async fn wait_for_condition<F>(timeout: Duration, mut pred: F)
where
    F: FnMut() -> bool,
{
    let start = tokio::time::Instant::now();
    while !pred() {
        assert!(
            start.elapsed() < timeout,
            "condition did not become true within {timeout:?}"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

// ---------------------------------------------------------------------------
// 1. Dependency regression + single-threaded full progress while signer held
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn dependency_regression_sync_callback_stalls_endpoint_while_suspended_signing_advances() {
    // ---- Part A: Negative control reproducing the lab dependency stall ----
    // A synchronous signing callback (stock rustls Signer without `start_sign`
    // suspension) blocks inside `noq::EndpointInner::accept` while holding the
    // endpoint mutex and runtime thread, stalling an already-established QUIC
    // connection on the exact same endpoint until signing releases.
    {
        let sync_gate = SignGate::new(false);
        let raw_server = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x11; 32]);
        let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x12; 32]);
        let leaf = build_server_leaf(raw_server.identity());
        let sync_key = Arc::new(BlockingSyncOnlySigningKey {
            signer: raw_server.clone(),
            gate: sync_gate.clone(),
        });
        let resolver = Arc::new(SingleCertAndKey::from(CertifiedKey::new(
            vec![leaf],
            sync_key,
        )));
        let server_tls = QuicTlsServerConfig::with_resolver(
            resolver,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .expect("valid sync-control server config");
        let server_ep = Endpoint::server(server_tls.into_noq_server_config(), loopback_v4())
            .expect("server ep");
        let server_addr = server_ep.local_addr().unwrap();

        let client_ep = Endpoint::client(loopback_v4()).expect("client ep");
        let pinned = QuicPinnedClient::new(
            raw_server.fingerprint(),
            &client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .expect("pinned client");

        // Establish connection A while gate is open.
        let (cfg_a, _) = pinned.for_attempt().unwrap().into_noq_client_config();
        let (srv_a, cli_a) = tokio::join!(
            async { server_ep.accept().await.unwrap().await.unwrap() },
            async {
                client_ep
                    .connect_with(cfg_a, server_addr, "shaman.invalid")
                    .unwrap()
                    .await
                    .unwrap()
            }
        );
        let _echo_a = spawn_quic_echo_server(srv_a);
        assert_eq!(
            quic_echo_roundtrip(&cli_a, b"before-stall").await,
            b"before-stall"
        );

        // Now close the sync gate and accept connection B. Because the
        // synchronous callback blocks inside `ConnectionDriver::poll` (or
        // `EndpointInner::accept`), it freezes the single-threaded runtime and
        // stalls established connection A until the gate releases!
        // Use an independent OS watchdog thread to observe the stall and then
        // release the gate.
        sync_gate.set_blocked(true);
        let echo_completed = Arc::new(AtomicBool::new(false));
        let stalled_while_sync_held = Arc::new(AtomicBool::new(false));
        let watchdog = {
            let gate = sync_gate.clone();
            let echo_completed = Arc::clone(&echo_completed);
            let stalled = Arc::clone(&stalled_while_sync_held);
            std::thread::spawn(move || {
                // Wait until the synchronous callback has actually blocked.
                let (lock, cv) = &*gate.state;
                let mut st = lock.lock().unwrap();
                while st.waiters_blocked < 1 {
                    st = cv.wait(st).unwrap();
                }
                drop(st);
                // Hold the sync callback for 50ms: established connection A
                // MUST remain stalled the entire time!
                std::thread::sleep(Duration::from_millis(50));
                stalled.store(!echo_completed.load(Ordering::Acquire), Ordering::Release);
                gate.release_all();
            })
        };

        let (cfg_b, _) = pinned.for_attempt().unwrap().into_noq_client_config();
        let cli_b_handle = tokio::spawn({
            let ep = client_ep.clone();
            async move {
                ep.connect_with(cfg_b, server_addr, "shaman.invalid")
                    .unwrap()
                    .await
            }
        });
        let srv_b_handle = tokio::spawn({
            let ep = server_ep.clone();
            async move { ep.accept().await.unwrap().await }
        });

        // Drive an echo on established connection A concurrently with B's
        // synchronous signing callback.
        let echo_task = tokio::spawn({
            let cli_a = cli_a.clone();
            let echo_completed = Arc::clone(&echo_completed);
            async move {
                // Yield briefly so B's Initial enters the synchronous callback first.
                tokio::task::yield_now().await;
                let res = quic_echo_roundtrip(&cli_a, b"stalled-by-sync").await;
                echo_completed.store(true, Ordering::Release);
                res
            }
        });

        assert_eq!(echo_task.await.unwrap(), b"stalled-by-sync");
        let _ = srv_b_handle.await.unwrap();
        let _ = cli_b_handle.await.unwrap();
        watchdog.join().expect("join sync stall watchdog");
        assert!(
            stalled_while_sync_held.load(Ordering::Acquire),
            "negative control: synchronous blocking callback must stall established connection A while held"
        );
        cli_a.close(0u32.into(), b"done");
        server_ep.close(0u32.into(), b"done");
        client_ep.close(0u32.into(), b"done");
    }

    // ---- Part B: Production suspended signing on a SINGLE-THREADED runtime ----
    // Queue QUIC Initials AND real TCP PQ mTLS arrivals behind a held hardware
    // signer. BEFORE releasing the signer, prove:
    //   1. Sibling streams on established QUIC + TCP connections advance
    //   2. ACKs advance (both established traffic & suspended handshake Initial ACK)
    //   3. Timers advance (Tokio timer + QUIC idle/deadline timer)
    //   4. Cancellation advances (cancelling queued QUIC & TCP frees slots immediately)
    //   5. Unrelated TCP and UDP sockets advance on the same single-threaded runtime
    let hw = spawn_scripted_hardware_signer([0x21; 32], false, SigningSchedulerConfig::default());
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x22; 32]);
    let admission = ServingHandshakeAdmission::default();

    let server_quic_tls = QuicTlsServerConfig::new(
        &hw.signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("server QUIC TLS");
    let server_tcp_tls =
        pq_server_config(&hw.signer, Arc::new(AllowAll), vec![b"h2".to_vec()], false)
            .expect("server TCP TLS");
    let tcp_acceptor = TlsAcceptor::from(server_tcp_tls.config.clone());

    let server_ep = Endpoint::server(
        server_quic_tls.clone().into_noq_server_config(),
        loopback_v4(),
    )
    .expect("server ep");
    let server_quic_addr = server_ep.local_addr().unwrap();

    let tcp_listener = TcpListener::bind(loopback_v4()).await.unwrap();
    let server_tcp_addr = tcp_listener.local_addr().unwrap();

    let client_ep = Endpoint::client(loopback_v4()).expect("client ep");
    let pinned = QuicPinnedClient::new(
        hw.signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .expect("pinned client");

    // Establish QUIC connection A and TCP connection A BEFORE gating the signer.
    let accept_a = {
        let admission = admission.clone();
        let tls = server_quic_tls.clone();
        async move {
            let inc = server_ep.accept().await.expect("incoming A");
            let est = accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
            .expect("accept QUIC A");
            (server_ep, est)
        }
    };
    let dial_a = connect_quic_with_context(
        &client_ep,
        &pinned,
        server_quic_addr,
        "shaman.invalid",
        QuicConnectOptions::default().with_sign_context(SignContext::local()),
    );
    let ((server_ep, est_quic_a), cli_quic_a) = tokio::join!(accept_a, dial_a);
    let cli_quic_a = cli_quic_a.expect("dial QUIC A");
    assert_eq!(est_quic_a.authenticated.alpn(), QuicAlpn::H3);
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
    assert_eq!(admission.metrics_snapshot().active_established, 1);
    let _echo_quic_a = spawn_quic_echo_server(est_quic_a.connection.clone());

    // Establish TCP connection A too so we prove sibling TCP traffic advances.
    let (mut srv_tcp_a, mut cli_tcp_a) = tokio::join!(
        async {
            let (sock, _) = tcp_listener.accept().await.unwrap();
            admission
                .accept_pq(ArrivalKind::Direct, &tcp_acceptor, sock, None, None, None)
                .await
                .expect("accept TCP A")
        },
        async {
            dial_direct_pq_tls_with_context(
                server_tcp_addr,
                hw.signer.fingerprint(),
                &client_signer,
                None,
                SignContext::local(),
            )
            .await
            .expect("dial TCP A")
        }
    );
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
    assert_eq!(admission.metrics_snapshot().active_established, 2);

    // Gate the hardware signer so the next signing call holds the single worker.
    let baseline_entries = hw.gate.entered_count();
    hw.gate.set_blocked(true);

    // Start QUIC arrival B (occupies the single active hardware worker).
    let cli_b_handle = {
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_quic_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        })
    };
    let inc_b = server_ep.accept().await.expect("incoming B");
    let srv_b_handle = {
        let admission = admission.clone();
        let tls = server_quic_tls.clone();
        tokio::spawn(async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc_b,
                QuicAcceptOptions::default(),
            )
            .await
        })
    };
    hw.gate.wait_until_entered(baseline_entries + 1).await;
    hw.gate.wait_until_blocked(1).await;

    // Queue 2 more QUIC Initials (C to be cancelled, D to succeed after release)
    // and 2 TCP PQ mTLS arrivals (E to be cancelled, F to succeed after release).
    let cancel_c = SignCancelToken::new();
    let cli_c_handle = {
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_quic_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        })
    };
    let inc_c = server_ep.accept().await.expect("incoming C");
    let srv_c_handle = {
        let admission = admission.clone();
        let tls = server_quic_tls.clone();
        let cancel_c = cancel_c.clone();
        tokio::spawn(async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc_c,
                QuicAcceptOptions::default().with_cancel(cancel_c.clone()),
            )
            .await
        })
    };

    let cli_d_handle = {
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_quic_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        })
    };
    let inc_d = server_ep.accept().await.expect("incoming D");
    let srv_d_handle = {
        let admission = admission.clone();
        let tls = server_quic_tls.clone();
        tokio::spawn(async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc_d,
                QuicAcceptOptions::default(),
            )
            .await
        })
    };

    let cancel_e = SignCancelToken::new();
    let cli_e_handle = {
        let fp = hw.signer.fingerprint();
        let cs = client_signer.clone();
        tokio::spawn(async move {
            dial_direct_pq_tls_with_context(server_tcp_addr, fp, &cs, None, SignContext::local())
                .await
        })
    };
    let (sock_e, _) = tcp_listener.accept().await.unwrap();
    let srv_e_handle = {
        let admission = admission.clone();
        let acceptor = tcp_acceptor.clone();
        let cancel_e = cancel_e.clone();
        tokio::spawn(async move {
            admission
                .accept_pq(
                    ArrivalKind::Direct,
                    &acceptor,
                    sock_e,
                    None,
                    Some(&cancel_e),
                    None,
                )
                .await
        })
    };

    let cli_f_handle = {
        let fp = hw.signer.fingerprint();
        let cs = client_signer.clone();
        tokio::spawn(async move {
            dial_direct_pq_tls_with_context(server_tcp_addr, fp, &cs, None, SignContext::local())
                .await
        })
    };
    let (sock_f, _) = tcp_listener.accept().await.unwrap();
    let srv_f_handle = {
        let admission = admission.clone();
        let acceptor = tcp_acceptor.clone();
        tokio::spawn(async move {
            admission
                .accept_pq(ArrivalKind::Direct, &acceptor, sock_f, None, None, None)
                .await
        })
    };

    // Wait until all 4 queued jobs (C, D, E, F) sit behind active job B.
    wait_for_condition(Duration::from_secs(2), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1 && snap.waiting_inbound == 4
    })
    .await;
    assert_eq!(admission.metrics_snapshot().active_handshakes, 5);

    // =========================================================================
    // BEFORE RELEASING THE HELD SIGNER: prove every required subsystem advances
    // =========================================================================

    // 1. Sibling QUIC streams AND ACKs advance on the exact same endpoint!
    let stats_before = cli_quic_a.connection.stats();
    for i in 0..4u8 {
        let msg = format!("sibling-stream-while-signer-held-{i}");
        let echoed = tokio::time::timeout(
            Duration::from_millis(500),
            quic_echo_roundtrip(&cli_quic_a.connection, msg.as_bytes()),
        )
        .await
        .expect("sibling QUIC stream must advance while signer is held");
        assert_eq!(echoed, msg.as_bytes());
    }
    let stats_after = cli_quic_a.connection.stats();
    assert!(
        stats_after.udp_tx.datagrams > stats_before.udp_tx.datagrams
            && stats_after.udp_rx.datagrams > stats_before.udp_rx.datagrams
            && stats_after.frame_rx.acks > stats_before.frame_rx.acks,
        "ACKs and datagrams must advance on established sibling QUIC connection while signer is held: before={stats_before:?}, after={stats_after:?}"
    );

    // Sibling established TCP connection also advances cleanly.
    cli_tcp_a.0.write_all(b"tcp-sibling-ping").await.unwrap();
    let mut tcp_buf = [0u8; 16];
    srv_tcp_a.stream.read_exact(&mut tcp_buf).await.unwrap();
    assert_eq!(&tcp_buf, b"tcp-sibling-ping");

    // 2. Timers advance (both Tokio runtime timer and a QUIC max_idle_timeout).
    let timer_fired = tokio::time::timeout(Duration::from_millis(200), async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        true
    })
    .await
    .expect("Tokio timer must fire while signer is held");
    assert!(timer_fired);

    // A short-timeout QUIC client connection's timer also fires while server
    // signing is held.
    {
        let mut short_transport = TransportConfig::default();
        short_transport.initial_rtt(Duration::from_millis(10));
        short_transport.max_idle_timeout(Some(Duration::from_millis(30).try_into().unwrap()));
        let mut cfg = pinned.for_attempt().unwrap().into_noq_client_config().0;
        cfg.transport_config(Arc::new(short_transport));
        let silent_udp = UdpSocket::bind(loopback_v4()).await.unwrap();
        let silent_addr = silent_udp.local_addr().unwrap();
        let timed_out = tokio::time::timeout(
            Duration::from_millis(500),
            client_ep
                .connect_with(cfg, silent_addr, "shaman.invalid")
                .unwrap(),
        )
        .await
        .expect("QUIC handshake timer must fire while signer is held");
        assert!(
            matches!(timed_out, Err(noq::ConnectionError::TimedOut)),
            "expected QUIC TimedOut, got {timed_out:?}"
        );
    }

    // 3. Queued cancellation advances (both QUIC C and TCP E cancel immediately
    //    and release their waiting slots + HandshakeSlots while B is still held!).
    cancel_c.cancel();
    cancel_e.cancel();
    let srv_c_res = tokio::time::timeout(Duration::from_millis(500), srv_c_handle)
        .await
        .expect("cancelled QUIC C must resolve immediately")
        .expect("join C");
    assert!(
        matches!(srv_c_res, Err(QuicServingHandshakeError::Cancelled)),
        "expected QUIC C Cancelled, got {srv_c_res:?}"
    );
    let srv_e_res = tokio::time::timeout(Duration::from_millis(500), srv_e_handle)
        .await
        .expect("cancelled TCP E must resolve immediately")
        .expect("join E");
    assert!(
        matches!(srv_e_res, Err(ServingHandshakeError::Cancelled))
            || matches!(
                &srv_e_res,
                Err(ServingHandshakeError::Io(err))
                    if err.to_string().contains("signing cancelled")
            ),
        "expected TCP E cancelled immediately, got {:?}",
        srv_e_res.err()
    );
    wait_for_condition(Duration::from_millis(500), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1
            && snap.waiting_inbound == 2
            && snap.inbound.cancelled == 2
            && admission.metrics_snapshot().active_handshakes == 3
    })
    .await;

    // 4. Unrelated TCP and UDP sockets advance on the same single-threaded runtime.
    let unrelated_tcp_listener = TcpListener::bind(loopback_v4()).await.unwrap();
    let unrelated_tcp_addr = unrelated_tcp_listener.local_addr().unwrap();
    let (mut tcp_srv, mut tcp_cli) = tokio::join!(
        async { unrelated_tcp_listener.accept().await.unwrap().0 },
        async { TcpStream::connect(unrelated_tcp_addr).await.unwrap() }
    );
    tcp_cli.write_all(b"unrelated-tcp").await.unwrap();
    let mut ubuf = [0u8; 13];
    tcp_srv.read_exact(&mut ubuf).await.unwrap();
    assert_eq!(&ubuf, b"unrelated-tcp");

    let udp_a = UdpSocket::bind(loopback_v4()).await.unwrap();
    let udp_b = UdpSocket::bind(loopback_v4()).await.unwrap();
    udp_a
        .send_to(b"unrelated-udp", udp_b.local_addr().unwrap())
        .await
        .unwrap();
    let mut dgram = [0u8; 32];
    let (n, _) = udp_b.recv_from(&mut dgram).await.unwrap();
    assert_eq!(&dgram[..n], b"unrelated-udp");

    // Verify signer is STILL held on job B (zero extra executions yet!).
    assert_eq!(hw.gate.entered_count(), baseline_entries + 1);
    assert_eq!(hw.signer.signing_metrics().unwrap().spawned_workers, 1);

    // =========================================================================
    // Release signer: remaining queued QUIC (B, D) and TCP (F) complete cleanly
    // =========================================================================
    hw.gate.release_all();

    let srv_b = srv_b_handle.await.unwrap().expect("QUIC B succeeds");
    let cli_b = cli_b_handle.await.unwrap().expect("client B succeeds");
    let srv_d = srv_d_handle.await.unwrap().expect("QUIC D succeeds");
    let cli_d = cli_d_handle.await.unwrap().expect("client D succeeds");
    let _srv_f = srv_f_handle.await.unwrap().expect("TCP F succeeds");
    let _cli_f = cli_f_handle.await.unwrap().expect("client TCP F succeeds");
    let _ = cli_c_handle.await;
    let _ = cli_e_handle.await;

    assert_eq!(
        srv_b.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert_eq!(
        cli_b.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert_eq!(
        srv_d.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert_eq!(
        cli_d.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );

    // Cancelled C and E were NEVER executed by the hardware worker!
    assert_eq!(
        hw.sign_calls.load(Ordering::Acquire),
        baseline_entries + 3,
        "only B, D, F should execute on hardware worker (C and E cancelled in queue)"
    );

    // Complete recovery of all handshake permits and signing slots.
    let admit_snap = admission.metrics_snapshot();
    assert_eq!(admit_snap.active_handshakes, 0);
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    let sign_snap = hw.signer.signing_metrics().unwrap();
    assert_eq!(sign_snap.active_jobs, 0);
    assert_eq!(sign_snap.waiting_total(), 0);
    assert_eq!(sign_snap.spawned_workers, 1);
    assert_eq!(sign_snap.max_workers, 1);

    server_ep.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

// ---------------------------------------------------------------------------
// 2. Client-side suspended signing preserves streams, timers, and cancellation
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn client_side_suspended_signing_preserves_established_streams_timers_and_cancellation() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x31; 32]);
    let client_hw =
        spawn_scripted_hardware_signer([0x32; 32], false, SigningSchedulerConfig::default());

    let server_tls = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .expect("server TLS");
    let server_ep =
        Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    // Background server acceptor handling all incoming handshakes.
    let server_ep_accept = server_ep.clone();
    let server_task = tokio::spawn(async move {
        let mut echo_tasks = Vec::new();
        while let Some(inc) = server_ep_accept.accept().await {
            let tls = server_tls.clone();
            tokio::spawn(async move {
                if let Ok(connecting) = inc.accept_with(Arc::new(tls.into_noq_server_config()))
                    && let Ok(conn) = connecting.await
                    && extract_completed_peer_facts(&conn).is_ok()
                {
                    drop(spawn_quic_echo_server(conn));
                }
            });
            echo_tasks.push(());
        }
    });

    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let pinned = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_hw.signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .expect("pinned client");

    // Establish client connection A before gating the client signer.
    let conn_a = connect_quic_with_context(
        &client_ep,
        &pinned,
        server_addr,
        "shaman.invalid",
        QuicConnectOptions::default().with_sign_context(SignContext::local()),
    )
    .await
    .expect("client A established");
    assert_eq!(
        quic_echo_roundtrip(&conn_a.connection, b"client-a-init").await,
        b"client-a-init"
    );

    // Gate the client's hardware signer.
    let before_entries = client_hw.gate.entered_count();
    client_hw.gate.set_blocked(true);

    // Dial connection B (occupies client's single hardware worker after verifying server).
    let conn_b_task = {
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        })
    };
    client_hw.gate.wait_until_entered(before_entries + 1).await;
    client_hw.gate.wait_until_blocked(1).await;

    // Dial connection C (queues behind B) and then cancel it while B is held.
    let cancel_c = SignCancelToken::new();
    let conn_c_task = {
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        let cancel_c = cancel_c.clone();
        tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default()
                    .with_sign_context(SignContext::local().with_cancel(cancel_c)),
            )
            .await
        })
    };
    wait_for_condition(Duration::from_secs(2), || {
        let snap = client_hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1 && snap.waiting_local == 1
    })
    .await;

    // BEFORE releasing client signer: sibling streams, ACKs, timers, and
    // queued client cancellation all advance on this single-threaded runtime!
    let stats_before = conn_a.connection.stats();
    for i in 0..4u8 {
        let payload = format!("client-a-while-b-signs-{i}");
        assert_eq!(
            quic_echo_roundtrip(&conn_a.connection, payload.as_bytes()).await,
            payload.as_bytes()
        );
    }
    let stats_after = conn_a.connection.stats();
    assert!(
        stats_after.frame_rx.acks > stats_before.frame_rx.acks
            && stats_after.udp_tx.datagrams > stats_before.udp_tx.datagrams
            && stats_after.udp_rx.datagrams > stats_before.udp_rx.datagrams
    );

    cancel_c.cancel();
    let c_res = tokio::time::timeout(Duration::from_millis(500), conn_c_task)
        .await
        .expect("cancelled client C must finish promptly")
        .expect("join C");
    assert!(
        matches!(c_res, Err(QuicClientConnectError::Cancelled)),
        "expected client C Cancelled, got {c_res:?}"
    );
    wait_for_condition(Duration::from_millis(500), || {
        let snap = client_hw.signer.signing_metrics().unwrap();
        snap.waiting_local == 0 && snap.local.cancelled == 1
    })
    .await;

    // Release client signer -> connection B completes cleanly.
    client_hw.gate.release_all();
    let conn_b = conn_b_task.await.unwrap().expect("client B established");
    assert_eq!(
        conn_b.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert_eq!(
        extract_completed_server_facts(&conn_b.connection, &server_signer.fingerprint())
            .unwrap()
            .alpn(),
        QuicAlpn::H3
    );
    assert_eq!(
        quic_echo_roundtrip(&conn_b.connection, b"client-b-ready").await,
        b"client-b-ready"
    );
    assert_eq!(
        client_hw.sign_calls.load(Ordering::Acquire),
        before_entries + 1,
        "cancelled client C must never run on hardware worker"
    );

    client_ep.close(0u32.into(), b"done");
    server_ep.close(0u32.into(), b"done");
    server_task.abort();
}

// ---------------------------------------------------------------------------
// 3. Shared 64 serving slots across TCP & QUIC + overload shedding & recovery
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_64_serving_slots_across_tcp_and_quic_with_overload_shedding_and_recovery() {
    let hw = spawn_scripted_hardware_signer([0x41; 32], false, SigningSchedulerConfig::default());
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x42; 32]);
    let admission = ServingHandshakeAdmission::default();
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    assert_eq!(SERVING_HANDSHAKES_AT_ONCE, 64);

    let server_quic_tls = QuicTlsServerConfig::new(
        &hw.signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let server_tcp_tls =
        pq_server_config(&hw.signer, Arc::new(AllowAll), vec![b"h2".to_vec()], false).unwrap();
    let tcp_acceptor = TlsAcceptor::from(server_tcp_tls.config.clone());

    let server_ep = Endpoint::server(
        server_quic_tls.clone().into_noq_server_config(),
        loopback_v4(),
    )
    .unwrap();
    let server_quic_addr = server_ep.local_addr().unwrap();
    let tcp_listener = TcpListener::bind(loopback_v4()).await.unwrap();
    let server_tcp_addr = tcp_listener.local_addr().unwrap();

    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let pinned = QuicPinnedClient::new(
        hw.signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Establish one baseline QUIC connection that holds ZERO handshake slots.
    let (est_baseline, cli_baseline) = tokio::join!(
        async {
            let inc = server_ep.accept().await.unwrap();
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_quic_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
            .expect("baseline accept")
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_quic_addr,
            "shaman.invalid",
            QuicConnectOptions::default().with_sign_context(SignContext::local())
        )
    );
    let cli_baseline = cli_baseline.expect("baseline client");
    let _echo = spawn_quic_echo_server(est_baseline.connection.clone());
    assert_eq!(admission.available_slots(), 64);
    assert_eq!(admission.metrics_snapshot().active_established, 1);

    // Gate the hardware signer and occupy ALL 64 shared serving slots with a
    // mix of:
    // - 8 live QUIC direct handshakes (ArrivalKind::Quic)
    // - 4 live QUIC relay-classified handshakes (ArrivalKind::Relay)
    // - 5 live TCP direct handshakes (ArrivalKind::Direct) -> 17 total in signer (1 active + 16 waiting)
    // - 47 silent TCP arrivals waiting for ClientHello (ArrivalKind::Direct) -> 64 total slots!
    hw.gate.set_blocked(true);
    let cancel_all = SignCancelToken::new();
    let mut active_tasks = Vec::new();
    let mut held_client_sockets = Vec::new();

    for idx in 0..12usize {
        let kind = if idx < 8 {
            ArrivalKind::Quic
        } else {
            ArrivalKind::Relay
        };
        let ep_c = client_ep.clone();
        let pinned_c = pinned.clone();
        let cli_handle = tokio::spawn(async move {
            connect_quic_with_context(
                &ep_c,
                &pinned_c,
                server_quic_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        });
        let inc = server_ep.accept().await.expect("incoming QUIC");
        let admission_c = admission.clone();
        let tls_c = server_quic_tls.clone();
        let cancel_c = cancel_all.clone();
        active_tasks.push(tokio::spawn(async move {
            let _ = accept_quic_incoming(
                &admission_c,
                kind,
                &tls_c,
                inc,
                QuicAcceptOptions::default().with_cancel(cancel_c.clone()),
            )
            .await;
            let _ = cli_handle.await;
        }));
    }

    for _ in 0..5usize {
        let fp = hw.signer.fingerprint();
        let cs = client_signer.clone();
        let cli_handle = tokio::spawn(async move {
            let _ = dial_direct_pq_tls_with_context(
                server_tcp_addr,
                fp,
                &cs,
                None,
                SignContext::local(),
            )
            .await;
        });
        let (sock, _) = tcp_listener.accept().await.unwrap();
        let admission_c = admission.clone();
        let acc_c = tcp_acceptor.clone();
        let cancel_c = cancel_all.clone();
        active_tasks.push(tokio::spawn(async move {
            let _ = admission_c
                .accept_pq(
                    ArrivalKind::Direct,
                    &acc_c,
                    sock,
                    None,
                    Some(&cancel_c),
                    None,
                )
                .await;
            let _ = cli_handle.await;
        }));
    }

    // Wait until the signing scheduler is full (1 active + 16 waiting = 17).
    wait_for_condition(Duration::from_secs(2), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1 && snap.waiting_inbound == MAX_WAITING_SIGNATURES
    })
    .await;

    // Fill the remaining 47 serving slots with silent TCP arrivals so all 64
    // shared serving slots are simultaneously occupied.
    for _ in 0..47usize {
        let cli = TcpStream::connect(server_tcp_addr).await.unwrap();
        let (srv, _) = tcp_listener.accept().await.unwrap();
        held_client_sockets.push(cli);
        let admission_c = admission.clone();
        let acc_c = tcp_acceptor.clone();
        let cancel_c = cancel_all.clone();
        active_tasks.push(tokio::spawn(async move {
            let _ = admission_c
                .accept_pq(
                    ArrivalKind::Direct,
                    &acc_c,
                    srv,
                    None,
                    Some(&cancel_c),
                    None,
                )
                .await;
        }));
    }

    wait_for_condition(Duration::from_secs(2), || {
        admission.metrics_snapshot().active_handshakes == 64 && admission.available_slots() == 0
    })
    .await;

    let full_snap = admission.metrics_snapshot();
    assert_eq!(full_snap.active_handshakes, 64);
    assert_eq!(full_snap.peak_active_handshakes, 64);
    assert_eq!(full_snap.quic.admitted, 9); // baseline + 8 active
    assert_eq!(full_snap.relay.admitted, 4);
    assert_eq!(full_snap.direct.admitted, 52); // 5 signing + 47 silent

    // Established connection STILL advances cleanly at 64/64 capacity!
    assert_eq!(
        quic_echo_roundtrip(&cli_baseline.connection, b"alive-at-64-slots").await,
        b"alive-at-64-slots"
    );

    // 65th arrival over QUIC is shed transiently with CapacityFull!
    let _shed_cli_quic = {
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        tokio::spawn(async move {
            let _ = connect_quic_with_context(
                &ep,
                &pinned,
                server_quic_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await;
        })
    };
    let shed_inc = server_ep.accept().await.expect("65th QUIC incoming");
    let shed_client = shed_inc.orig_dst_cid();
    let shed_quic_res = accept_quic_incoming(
        &admission,
        ArrivalKind::Quic,
        &server_quic_tls,
        shed_inc,
        QuicAcceptOptions::default(),
    )
    .await;
    assert!(
        matches!(
            shed_quic_res,
            Err(QuicServingHandshakeError::Shed(AdmissionShed::CapacityFull))
        ),
        "expected QUIC CapacityFull shed, got {shed_quic_res:?}"
    );

    // 66th arrival over TCP is ALSO shed transiently with CapacityFull!
    let _shed_tcp_cli = TcpStream::connect(server_tcp_addr).await.unwrap();
    let (shed_tcp_srv, _) = tcp_listener.accept().await.unwrap();
    let shed_tcp_res = admission
        .accept_pq(
            ArrivalKind::Direct,
            &tcp_acceptor,
            shed_tcp_srv,
            None,
            None,
            None,
        )
        .await;
    assert!(
        matches!(
            shed_tcp_res,
            Err(ServingHandshakeError::Shed(AdmissionShed::CapacityFull))
        ),
        "expected TCP CapacityFull shed, got {:?}",
        shed_tcp_res.err()
    );

    let shed_snap = admission.metrics_snapshot();
    assert_eq!(shed_snap.quic.shed_capacity, 1);
    assert_eq!(shed_snap.direct.shed_capacity, 1);

    // Cancel all 64 pending handshakes and release signer -> EVERY permit recovers!
    cancel_all.cancel();
    drop(held_client_sockets);
    hw.gate.release_all();
    for handle in active_tasks {
        let _ = handle.await;
    }

    wait_for_condition(Duration::from_secs(2), || {
        admission.available_slots() == 64
            && admission.metrics_snapshot().active_handshakes == 0
            && hw.signer.signing_metrics().unwrap().active_jobs == 0
            && hw.signer.signing_metrics().unwrap().waiting_total() == 0
    })
    .await;

    // Fresh QUIC handshake succeeds cleanly after overload clears.
    let (recovered_srv, recovered_cli) = tokio::join!(
        async {
            // The rest of the shed client's hello may arrive only now, and is
            // not the fresh handshake. The pairing server refuses it itself.
            let inc = loop {
                let inc = server_ep.accept().await.unwrap();
                if inc.orig_dst_cid() != shed_client {
                    break inc;
                }
                inc.refuse();
            };
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_quic_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
            .expect("recovered QUIC accept")
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_quic_addr,
            "shaman.invalid",
            QuicConnectOptions::default().with_sign_context(SignContext::local())
        )
    );
    assert_eq!(
        recovered_srv.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert!(recovered_cli.is_ok());
    assert_eq!(admission.available_slots(), 64);

    server_ep.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

// ---------------------------------------------------------------------------
// 4. Local reservations (4/16), 2:1 fairness, and inbound relay classification
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_reservations_2_to_1_fairness_and_inbound_relay_classification() {
    // Track the exact origin order in which queued jobs execute on the single
    // hardware worker.
    let execution_order = Arc::new(Mutex::new(Vec::<SignOrigin>::new()));
    let gate = SignGate::new(true);

    struct OrderRecordingJob {
        inner: SoftwareMlDsa87Signer,
        gate: SignGate,
    }
    impl HardwareSigningJob for OrderRecordingJob {
        fn sign_attempt(
            &mut self,
            message: &[u8],
            guard: &AttemptGuard,
        ) -> Result<Vec<u8>, JobFailure> {
            self.gate.enter();
            guard.check()?;
            self.inner
                .sign_pure(message)
                .map(|s| s.to_vec())
                .map_err(JobFailure::from)
        }
        fn reopen(&mut self) -> Result<(), JobFailure> {
            Ok(())
        }
    }

    let order_observer = Arc::clone(&execution_order);
    let config = SigningSchedulerConfig::default().with_observer(Arc::new(move |m| {
        if m.outcome == shaman_identity::SignOutcome::Succeeded {
            order_observer.lock().unwrap().push(m.origin);
        }
    }));

    let gate_clone = gate.clone();
    let scheduled = ScheduledSigner::spawn_hardware(
        move || {
            let inner = SoftwareMlDsa87Signer::from_seed(&[0x51; 32]);
            let identity = CanonicalIdentity::hardware_ml_dsa_87(inner.public_key_bytes());
            Ok((
                identity,
                OrderRecordingJob {
                    inner,
                    gate: gate_clone,
                },
            ))
        },
        config,
    )
    .unwrap();
    let shared_identity_signer = IdentitySigner::new(scheduled);
    let peer_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x52; 32]);

    // Set up a server endpoint (proving `shared_identity_signer` for inbound
    // arrivals) AND a remote peer endpoint (so `shared_identity_signer` also
    // dials out as a QUIC client for local work AND relay-requested joins!).
    let admission = ServingHandshakeAdmission::default();
    let local_server_tls = QuicTlsServerConfig::new(
        &shared_identity_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let local_server_ep = Endpoint::server(
        local_server_tls.clone().into_noq_server_config(),
        loopback_v4(),
    )
    .unwrap();
    let local_server_addr = local_server_ep.local_addr().unwrap();

    let remote_server_tls = QuicTlsServerConfig::new(
        &peer_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let remote_server_ep = Endpoint::server(
        remote_server_tls.clone().into_noq_server_config(),
        loopback_v4(),
    )
    .unwrap();
    let remote_server_addr = remote_server_ep.local_addr().unwrap();
    let remote_accept_loop = {
        let ep = remote_server_ep.clone();
        let tls = remote_server_tls.clone();
        tokio::spawn(async move {
            while let Some(inc) = ep.accept().await {
                let tls = tls.clone();
                tokio::spawn(async move {
                    if let Ok(c) = inc.accept_with(Arc::new(tls.into_noq_server_config())) {
                        let _ = c.await;
                    }
                });
            }
        })
    };

    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let peer_dials_us = QuicPinnedClient::new(
        shared_identity_signer.fingerprint(),
        &peer_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let we_dial_remote = QuicPinnedClient::new(
        peer_signer.fingerprint(),
        &shared_identity_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Job 0: occupies the single hardware worker at the gate.
    let cli0 = tokio::spawn({
        let ep = client_ep.clone();
        let pinned = peer_dials_us.clone();
        async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                local_server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }
    });
    let inc0 = local_server_ep.accept().await.unwrap();
    let srv0 = tokio::spawn({
        let admission = admission.clone();
        let tls = local_server_tls.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc0,
                QuicAcceptOptions::default(),
            )
            .await
        }
    });
    gate.wait_until_blocked(1).await;

    // Enqueue 16 inbound jobs:
    // - 12 direct QUIC serving arrivals (ArrivalKind::Quic -> SignOrigin::Inbound)
    // - 4 outgoing relay-requested join dials (SignOrigin::Inbound! A relay
    //   asking us to dial out MUST be classified as inbound, never local.)
    let mut inbound_handles = Vec::new();
    for _ in 0..12usize {
        let ep = client_ep.clone();
        let pinned = peer_dials_us.clone();
        let cli_h = tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                local_server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        });
        let inc = local_server_ep.accept().await.unwrap();
        let admission = admission.clone();
        let tls = local_server_tls.clone();
        inbound_handles.push(tokio::spawn(async move {
            let res = accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
            .is_ok();
            let _ = cli_h.await;
            res
        }));
    }
    wait_for_condition(Duration::from_secs(2), || {
        shared_identity_signer
            .signing_metrics()
            .unwrap()
            .waiting_inbound
            == 12
    })
    .await;

    for _ in 0..4usize {
        let ep = client_ep.clone();
        let pinned = we_dial_remote.clone();
        inbound_handles.push(tokio::spawn(async move {
            // Relay-requested outgoing QUIC join -> explicitly SignOrigin::Inbound!
            connect_quic_with_context(
                &ep,
                &pinned,
                remote_server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::inbound()),
            )
            .await
            .is_ok()
        }));
    }
    wait_for_condition(Duration::from_secs(2), || {
        let snap = shared_identity_signer.signing_metrics().unwrap();
        snap.active_jobs == 1
            && snap.waiting_inbound == MAX_WAITING_SIGNATURES
            && snap.waiting_local == 0
    })
    .await;

    // A 17th inbound relay-requested join fails fast (cannot reclaim any slot!).
    let excess_relay_join = connect_quic_with_context(
        &client_ep,
        &we_dial_remote,
        remote_server_addr,
        "shaman.invalid",
        QuicConnectOptions::default().with_sign_context(SignContext::inbound()),
    )
    .await;
    assert!(
        excess_relay_join.is_err(),
        "17th inbound relay join must fail fast when queue is full"
    );
    assert!(
        shared_identity_signer
            .signing_metrics()
            .unwrap()
            .inbound
            .queue_full
            >= 1
    );

    // Now submit 4 LOCAL QUIC client dials (SignOrigin::Local): they reclaim
    // the 4 newest waiting inbound slots (which happen to be the 4 relay joins!).
    let mut local_handles = Vec::new();
    for _ in 0..LOCAL_RESERVED_SLOTS {
        let ep = client_ep.clone();
        let pinned = we_dial_remote.clone();
        local_handles.push(tokio::spawn(async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                remote_server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }));
    }
    wait_for_condition(Duration::from_secs(2), || {
        let snap = shared_identity_signer.signing_metrics().unwrap();
        snap.waiting_local == LOCAL_RESERVED_SLOTS
            && snap.waiting_inbound == MAX_WAITING_SIGNATURES - LOCAL_RESERVED_SLOTS
            && snap.inbound.evicted_for_local == LOCAL_RESERVED_SLOTS as u64
    })
    .await;

    // Release gate and wait for all jobs to settle.
    gate.release_all();
    assert!(srv0.await.unwrap().is_ok());
    assert!(cli0.await.unwrap().is_ok());
    for h in local_handles {
        assert!(
            h.await.unwrap().is_ok(),
            "reclaimed local QUIC dial must succeed"
        );
    }
    let mut inbound_ok = 0usize;
    let mut inbound_evicted = 0usize;
    for h in inbound_handles {
        if h.await.unwrap() {
            inbound_ok += 1;
        } else {
            inbound_evicted += 1;
        }
    }
    assert_eq!(inbound_ok, 12);
    assert_eq!(inbound_evicted, 4);

    // Inspect service order after job 0 (index 0 was active inbound job 0):
    // When both classes wait, scheduler serves 2 Local per 1 Inbound:
    //   [Inbound(0), Local, Local, Inbound, Local, Local, Inbound, Inbound, ...]
    let order = execution_order.lock().unwrap().clone();
    assert_eq!(order.len(), 1 + 4 + 12);
    let after_active: Vec<SignOrigin> = order[1..].to_vec();
    assert_eq!(
        &after_active[..6],
        &[
            SignOrigin::Local,
            SignOrigin::Local,
            SignOrigin::Inbound,
            SignOrigin::Local,
            SignOrigin::Local,
            SignOrigin::Inbound,
        ],
        "expected 2:1 local-to-inbound fairness, got {after_active:?}"
    );

    let final_snap = shared_identity_signer.signing_metrics().unwrap();
    assert_eq!(final_snap.spawned_workers, 1);
    assert_eq!(final_snap.active_jobs, 0);
    assert_eq!(final_snap.waiting_total(), 0);
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);

    remote_accept_loop.abort();
    client_ep.close(0u32.into(), b"done");
    local_server_ep.close(0u32.into(), b"done");
    remote_server_ep.close(0u32.into(), b"done");
}

// ---------------------------------------------------------------------------
// 5. Bounded software workers and hybrid jobs as one over live QUIC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bounded_software_workers_and_hybrid_jobs_as_one_over_live_quic() {
    // ---- Part A: Bounded software CPU worker pool (2 workers, 8 QUIC handshakes) ----
    {
        let sw_gate = SignGate::new(true);
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak_in_flight = Arc::new(AtomicUsize::new(0));
        let raw_sw = SoftwareMlDsa87Signer::from_seed(&[0x61; 32]);
        let sw_identity = raw_sw.identity().clone();
        let sw_job = InstrumentedSoftwareJob {
            inner: raw_sw,
            in_flight: Arc::clone(&in_flight),
            peak_in_flight: Arc::clone(&peak_in_flight),
            gate: sw_gate.clone(),
        };
        let sw_scheduled = ScheduledSigner::new_software_job(
            sw_identity,
            Arc::new(sw_job),
            SigningSchedulerConfig::default().with_software_workers(2),
        );
        let sw_signer = IdentitySigner::new(sw_scheduled);
        let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x62; 32]);

        let admission = ServingHandshakeAdmission::default();
        let server_tls = QuicTlsServerConfig::new(
            &sw_signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let server_ep =
            Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let client_ep = Endpoint::client(loopback_v4()).unwrap();
        let pinned = QuicPinnedClient::new(
            sw_signer.fingerprint(),
            &client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();

        let mut tasks = Vec::new();
        for _ in 0..8usize {
            let ep_c = client_ep.clone();
            let pinned_c = pinned.clone();
            let cli_h = tokio::spawn(async move {
                connect_quic_with_context(
                    &ep_c,
                    &pinned_c,
                    server_addr,
                    "shaman.invalid",
                    QuicConnectOptions::default().with_sign_context(SignContext::local()),
                )
                .await
            });
            let inc = server_ep.accept().await.unwrap();
            let admission_c = admission.clone();
            let tls_c = server_tls.clone();
            tasks.push(tokio::spawn(async move {
                let srv = accept_quic_incoming(
                    &admission_c,
                    ArrivalKind::Quic,
                    &tls_c,
                    inc,
                    QuicAcceptOptions::default(),
                )
                .await
                .expect("sw QUIC accept");
                let cli = cli_h.await.unwrap().expect("sw QUIC connect");
                assert_eq!(
                    cli.authenticated.peer_identity().kind(),
                    IdentityKind::SoftwareMlDsa87
                );
                assert_eq!(
                    srv.authenticated.peer_identity().kind(),
                    IdentityKind::SoftwareMlDsa87
                );
            }));
        }

        // Exactly 2 software workers run in parallel, 6 wait in queue!
        wait_for_condition(Duration::from_secs(2), || {
            let snap = sw_signer.signing_metrics().unwrap();
            snap.active_jobs == 2 && snap.waiting_inbound == 6
        })
        .await;
        assert_eq!(peak_in_flight.load(Ordering::Acquire), 2);

        sw_gate.release_all();
        for t in tasks {
            t.await.unwrap();
        }
        let snap = sw_signer.signing_metrics().unwrap();
        assert_eq!(snap.spawned_workers, 2);
        assert_eq!(snap.peak_active_jobs, 2);
        assert_eq!(snap.active_jobs, 0);
        assert_eq!(snap.waiting_total(), 0);
        assert_eq!(peak_in_flight.load(Ordering::Acquire), 2);
        assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);

        server_ep.close(0u32.into(), b"done");
        client_ep.close(0u32.into(), b"done");
    }

    // ---- Part B: Hybrid (ML-DSA-65 + hardware P-256) as ONE job on ONE worker ----
    {
        let (hybrid_signer, between_halves_gate, half1, half2) =
            spawn_gated_hybrid_signer([0x63; 32], false, SigningSchedulerConfig::default());
        let client_signer =
            deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [0x64; 32]);

        let admission = ServingHandshakeAdmission::default();
        let server_tls = QuicTlsServerConfig::new(
            &hybrid_signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let server_ep =
            Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let client_ep = Endpoint::client(loopback_v4()).unwrap();
        let pinned = QuicPinnedClient::new(
            hybrid_signer.fingerprint(),
            &client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();

        // 1. Complete a real hybrid QUIC handshake -> both halves run in 1 job.
        let (srv_ok, cli_ok) = tokio::join!(
            async {
                let inc = server_ep.accept().await.unwrap();
                accept_quic_incoming(
                    &admission,
                    ArrivalKind::Quic,
                    &server_tls,
                    inc,
                    QuicAcceptOptions::default(),
                )
                .await
                .expect("hybrid accept")
            },
            connect_quic_with_context(
                &client_ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local())
            )
        );
        let cli_ok = cli_ok.expect("hybrid client");
        assert_eq!(
            cli_ok.authenticated.peer_identity().kind(),
            IdentityKind::HybridMlDsa65EcdsaP256Sha512
        );
        assert_eq!(
            srv_ok.authenticated.peer_identity().kind(),
            IdentityKind::HybridMlDsa65EcdsaP256Sha512
        );
        assert_eq!(half1.load(Ordering::Acquire), 1);
        assert_eq!(half2.load(Ordering::Acquire), 1);
        assert_eq!(hybrid_signer.signing_metrics().unwrap().spawned_workers, 1);

        // 2. Gate between half 1 (P-256) and half 2 (ML-DSA-65), cancel the
        //    QUIC handshake -> `AttemptGuard::check` aborts before half 2!
        between_halves_gate.set_blocked(true);
        let cancel_hybrid = SignCancelToken::new();
        let cli_cancel = tokio::spawn({
            let ep = client_ep.clone();
            let pinned = pinned.clone();
            async move {
                connect_quic_with_context(
                    &ep,
                    &pinned,
                    server_addr,
                    "shaman.invalid",
                    QuicConnectOptions::default().with_sign_context(SignContext::local()),
                )
                .await
            }
        });
        let inc_cancel = server_ep.accept().await.unwrap();
        let srv_cancel = tokio::spawn({
            let admission = admission.clone();
            let tls = server_tls.clone();
            let cancel = cancel_hybrid.clone();
            async move {
                accept_quic_incoming(
                    &admission,
                    ArrivalKind::Quic,
                    &tls,
                    inc_cancel,
                    QuicAcceptOptions::default().with_cancel(cancel.clone()),
                )
                .await
            }
        });
        between_halves_gate.wait_until_blocked(1).await;
        assert_eq!(half1.load(Ordering::Acquire), 2);
        assert_eq!(half2.load(Ordering::Acquire), 1);

        cancel_hybrid.cancel();
        let res = srv_cancel.await.unwrap();
        assert!(matches!(res, Err(QuicServingHandshakeError::Cancelled)));

        between_halves_gate.release_all();
        wait_for_condition(Duration::from_secs(2), || {
            hybrid_signer.signing_metrics().unwrap().active_jobs == 0
        })
        .await;
        let _ = cli_cancel.await;
        assert_eq!(
            half2.load(Ordering::Acquire),
            1,
            "cancelled hybrid job must stop via AttemptGuard before running ML-DSA-65 half 2"
        );
        assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);

        server_ep.close(0u32.into(), b"done");
        client_ep.close(0u32.into(), b"done");
    }
}

// ---------------------------------------------------------------------------
// 6. One reopen on HandleLost, capped at 1 reopen, permanent invalidation,
//    and zero weaker retries
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_reopen_on_handle_loss_and_zero_weaker_retries_on_permanent_invalidation() {
    let invalidated = Arc::new(AtomicBool::new(false));
    let invalidated_flag = Arc::clone(&invalidated);
    let config =
        SigningSchedulerConfig::default().with_invalidation_listener(Arc::new(move |_err| {
            invalidated_flag.store(true, Ordering::Release);
        }));

    let hw = spawn_scripted_hardware_signer([0x71; 32], false, config);
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x72; 32]);
    let admission = ServingHandshakeAdmission::default();

    let server_tls = QuicTlsServerConfig::new(
        &hw.signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let server_ep =
        Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let pinned = QuicPinnedClient::new(
        hw.signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Part A: Single HandleLost -> exactly ONE reopen -> handshake succeeds
    // under the exact same HardwareMlDsa87 identity (zero weaker retries!).
    {
        let mut steps = hw.steps.lock().unwrap();
        steps.push_back(ScriptedStep::HandleLost);
        steps.push_back(ScriptedStep::Sign);
    }
    let (srv_a, cli_a) = tokio::join!(
        async {
            let inc = server_ep.accept().await.unwrap();
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_addr,
            "shaman.invalid",
            QuicConnectOptions::default().with_sign_context(SignContext::local())
        )
    );
    let srv_a = srv_a.expect("QUIC handshake succeeds after single reopen");
    let cli_a = cli_a.expect("client handshake succeeds after single reopen");
    assert_eq!(
        cli_a.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert_eq!(
        srv_a.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert_eq!(hw.reopen_calls.load(Ordering::Acquire), 1);
    assert_eq!(hw.signer.signing_metrics().unwrap().reopens, 1);
    assert!(!invalidated.load(Ordering::Acquire));

    // Part B: Two HandleLosts within one job -> at most ONE reopen attempted,
    // fails cleanly without spawning another worker or weakening identity.
    {
        let mut steps = hw.steps.lock().unwrap();
        steps.push_back(ScriptedStep::HandleLost);
        steps.push_back(ScriptedStep::HandleLost);
    }
    let (srv_b, cli_b) = tokio::join!(
        async {
            let inc = server_ep.accept().await.unwrap();
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_addr,
            "shaman.invalid",
            QuicConnectOptions::default().with_sign_context(SignContext::local())
        )
    );
    assert!(srv_b.is_err(), "second HandleLost in same job must fail");
    assert!(cli_b.is_err(), "client must observe failed handshake");
    assert_eq!(
        hw.reopen_calls.load(Ordering::Acquire),
        2,
        "exactly one additional reopen allowed for job B"
    );
    assert!(!invalidated.load(Ordering::Acquire));
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);

    // Part C: Permanent failure -> immediately invalidates loaded identity,
    // invokes listener, rejects subsequent QUIC handshake without touching
    // hardware again, and performs zero weaker retries.
    {
        let mut steps = hw.steps.lock().unwrap();
        steps.push_back(ScriptedStep::Permanent);
    }
    let (srv_c, cli_c) = tokio::join!(
        async {
            let inc = server_ep.accept().await.unwrap();
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_addr,
            "shaman.invalid",
            QuicConnectOptions::default().with_sign_context(SignContext::local())
        )
    );
    assert!(
        srv_c.is_err(),
        "permanent signing failure must fail handshake"
    );
    assert!(cli_c.is_err());
    assert!(
        invalidated.load(Ordering::Acquire),
        "permanent failure must trigger invalidation listener immediately"
    );

    let calls_at_invalidation = hw.sign_calls.load(Ordering::Acquire);
    let (srv_d, cli_d) = tokio::join!(
        async {
            let inc = server_ep.accept().await.unwrap();
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_addr,
            "shaman.invalid",
            QuicConnectOptions::default().with_sign_context(SignContext::local())
        )
    );
    assert!(srv_d.is_err(), "post-invalidation handshake must fail fast");
    assert!(cli_d.is_err());
    assert_eq!(
        hw.sign_calls.load(Ordering::Acquire),
        calls_at_invalidation,
        "invalidated identity must never touch hardware again or fall back to weaker signing"
    );
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    assert_eq!(hw.signer.signing_metrics().unwrap().spawned_workers, 1);

    server_ep.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

// ---------------------------------------------------------------------------
// 7. Deterministic queue expiry (carried deadline & 5s cap), late disposal,
//    and full permit recovery under FakeSigningClock
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn queue_expiry_carried_deadline_late_disposal_and_full_permit_recovery() {
    let clock = FakeSigningClock::new();
    let sched_cfg = SigningSchedulerConfig::default().with_clock(clock.clone());
    let hw = spawn_scripted_hardware_signer([0x81; 32], true, sched_cfg);
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x82; 32]);

    let admission =
        ServingHandshakeAdmission::new(ServingAdmissionConfig::default().with_clock(clock.clone()));
    let server_tls = QuicTlsServerConfig::new(
        &hw.signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let server_ep =
        Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let pinned = QuicPinnedClient::new(
        hw.signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Job 1: enters the single hardware worker and blocks at the gate.
    let cli1 = tokio::spawn({
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }
    });
    let inc1 = server_ep.accept().await.unwrap();
    let srv1 = tokio::spawn({
        let admission = admission.clone();
        let tls = server_tls.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc1,
                QuicAcceptOptions::default(),
            )
            .await
        }
    });
    hw.gate.wait_until_blocked(1).await;

    // Job 2: queued behind job 1 with a short carried deadline (200 ms < 5 s).
    let carried_deadline_2 = clock.now() + Duration::from_millis(200);
    let cli2 = tokio::spawn({
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }
    });
    let inc2 = server_ep.accept().await.unwrap();
    let srv2 = tokio::spawn({
        let admission = admission.clone();
        let tls = server_tls.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Relay,
                &tls,
                inc2,
                QuicAcceptOptions::default()
                    .with_enclosing_deadline(carried_deadline_2)
                    .with_carried_opening_duration(Duration::from_millis(12)),
            )
            .await
        }
    });

    // Job 3: queued behind job 1 with default 10 s serving deadline -> bounded
    // by the 5 s signing cap (`min(5s, 10s)`).
    let cli3 = tokio::spawn({
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }
    });
    let inc3 = server_ep.accept().await.unwrap();
    let srv3 = tokio::spawn({
        let admission = admission.clone();
        let tls = server_tls.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc3,
                QuicAcceptOptions::default(),
            )
            .await
        }
    });

    wait_for_condition(Duration::from_secs(2), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1 && snap.waiting_inbound == 2
    })
    .await;
    assert_eq!(admission.metrics_snapshot().active_handshakes, 3);

    // Advance FakeSigningClock by 250 ms -> ONLY job 2 expires in the queue!
    clock.advance(Duration::from_millis(250));
    let res2 = tokio::time::timeout(Duration::from_millis(500), srv2)
        .await
        .expect("job 2 must expire immediately on FakeSigningClock advance")
        .expect("join job 2");
    assert!(
        matches!(res2, Err(QuicServingHandshakeError::TimedOut)),
        "expected job 2 TimedOut, got {res2:?}"
    );
    wait_for_condition(Duration::from_millis(500), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1
            && snap.waiting_inbound == 1
            && admission.metrics_snapshot().active_handshakes == 2
    })
    .await;

    // Advance FakeSigningClock by 5 s -> BOTH job 3 (in queue, 5s signing cap)
    // AND job 1 (stalled in hardware worker, 5s signing cap) time out while
    // the hardware worker is STILL blocked at the gate!
    clock.advance(Duration::from_secs(5));
    let res3 = tokio::time::timeout(Duration::from_millis(500), srv3)
        .await
        .expect("job 3 must expire at 5s signing cap")
        .expect("join job 3");
    assert!(
        matches!(res3, Err(QuicServingHandshakeError::TimedOut)),
        "expected job 3 TimedOut, got {res3:?}"
    );
    let res1 = tokio::time::timeout(Duration::from_millis(500), srv1)
        .await
        .expect("stalled active job 1 must time out independently of blocked worker")
        .expect("join job 1");
    assert!(
        matches!(res1, Err(QuicServingHandshakeError::TimedOut)),
        "expected job 1 TimedOut, got {res1:?}"
    );

    // All serving handshake slots are already recovered even BEFORE the stalled
    // native call finishes!
    assert_eq!(admission.metrics_snapshot().active_handshakes, 0);
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    assert_eq!(admission.metrics_snapshot().carried_opening_samples, 1);
    assert_eq!(hw.signer.signing_metrics().unwrap().spawned_workers, 1);

    // Late disposal: now release the stalled native call -> worker finishes and
    // discards the late result, never spawning a replacement worker.
    hw.gate.release_all();
    wait_for_condition(Duration::from_secs(2), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 0 && snap.late_results_discarded >= 1
    })
    .await;
    let _ = cli1.await;
    let _ = cli2.await;
    let _ = cli3.await;

    // Only job 1 ever touched the hardware worker; jobs 2 & 3 expired in queue!
    assert_eq!(hw.sign_calls.load(Ordering::Acquire), 1);

    // Fresh QUIC handshake succeeds immediately on the recovered worker!
    let (srv4, cli4) = tokio::join!(
        async {
            let inc = server_ep.accept().await.unwrap();
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &server_tls,
                inc,
                QuicAcceptOptions::default(),
            )
            .await
            .expect("post-recovery QUIC accept")
        },
        connect_quic_with_context(
            &client_ep,
            &pinned,
            server_addr,
            "shaman.invalid",
            QuicConnectOptions::default()
                .with_sign_context(SignContext::local())
                .with_clock(clock.clone()),
        )
    );
    assert_eq!(
        srv4.authenticated.peer_identity().kind(),
        IdentityKind::HardwareMlDsa87
    );
    assert!(cli4.is_ok());

    let final_admit = admission.metrics_snapshot();
    let final_sign = hw.signer.signing_metrics().unwrap();
    assert_eq!(final_admit.active_handshakes, 0);
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    assert_eq!(final_sign.active_jobs, 0);
    assert_eq!(final_sign.waiting_total(), 0);
    assert_eq!(final_sign.spawned_workers, 1);
    assert!(final_sign.late_results_discarded >= 1);

    server_ep.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

// ---------------------------------------------------------------------------
// 8. Dropping an in-flight QUIC handshake future cancels queued signing and
//    recovers permits immediately on both server and client
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn dropping_in_flight_quic_handshake_future_cancels_queued_signing_and_recovers_permits() {
    let hw = spawn_scripted_hardware_signer([0x91; 32], true, SigningSchedulerConfig::default());
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0x92; 32]);
    let admission = ServingHandshakeAdmission::default();

    let server_tls = QuicTlsServerConfig::new(
        &hw.signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let server_ep =
        Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let pinned = QuicPinnedClient::new(
        hw.signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Job 1 holds the single hardware worker.
    let cli1 = tokio::spawn({
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }
    });
    let inc1 = server_ep.accept().await.unwrap();
    let srv1 = tokio::spawn({
        let admission = admission.clone();
        let tls = server_tls.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc1,
                QuicAcceptOptions::default(),
            )
            .await
        }
    });
    hw.gate.wait_until_blocked(1).await;

    // Job 2 queues behind job 1, then its server accept task is aborted (future dropped!).
    let cli2 = tokio::spawn({
        let ep = client_ep.clone();
        let pinned = pinned.clone();
        async move {
            connect_quic_with_context(
                &ep,
                &pinned,
                server_addr,
                "shaman.invalid",
                QuicConnectOptions::default().with_sign_context(SignContext::local()),
            )
            .await
        }
    });
    let inc2 = server_ep.accept().await.unwrap();
    let srv2 = tokio::spawn({
        let admission = admission.clone();
        let tls = server_tls.clone();
        async move {
            accept_quic_incoming(
                &admission,
                ArrivalKind::Quic,
                &tls,
                inc2,
                QuicAcceptOptions::default(),
            )
            .await
        }
    });
    wait_for_condition(Duration::from_secs(2), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1 && snap.waiting_inbound == 1
    })
    .await;
    assert_eq!(admission.metrics_snapshot().active_handshakes, 2);

    // Abort/drop srv2 while job 1 is still held: waiting slot and HandshakeSlot
    // MUST release immediately!
    srv2.abort();
    let _ = srv2.await;
    wait_for_condition(Duration::from_millis(500), || {
        let snap = hw.signer.signing_metrics().unwrap();
        snap.active_jobs == 1
            && snap.waiting_inbound == 0
            && snap.inbound.cancelled == 1
            && admission.metrics_snapshot().active_handshakes == 1
    })
    .await;

    hw.gate.release_all();
    assert!(srv1.await.unwrap().is_ok());
    assert!(cli1.await.unwrap().is_ok());
    let _ = cli2.await;
    assert_eq!(hw.sign_calls.load(Ordering::Acquire), 1);
    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);

    server_ep.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}

fn empty_transport_params(side: Side) -> TransportParameters {
    TransportParameters::read(side, &mut std::io::Cursor::new(&[][..])).unwrap()
}

// ---------------------------------------------------------------------------
// 9. Reject partial and complete unexpected CRYPTO fragments while suspended
//    in AwaitServerSignature and AwaitClientSignature (Spec #1182 finding 1)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn rejects_partial_and_complete_crypto_while_suspended_in_server_and_client_signing() {
    let unexpected_msg_code =
        TransportErrorCode::crypto(AlertDescription::UnexpectedMessage.into());

    // ---- Part A: Server suspended in AwaitServerSignature ----
    {
        let srv_hw =
            spawn_scripted_hardware_signer([0xa1; 32], true, SigningSchedulerConfig::default());
        let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0xa2; 32]);
        let server_tls = QuicTlsServerConfig::new(
            &srv_hw.signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let pinned = QuicPinnedClient::new(
            srv_hw.signer.fingerprint(),
            &client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();

        // Occupy the single server hardware worker with a filler job so each
        // test session's signing job queues at `waiting_inbound == 1`.
        let _filler = srv_hw
            .signer
            .submit_with_context(b"server-filler".to_vec(), &SignContext::inbound())
            .expect("submit server filler");
        srv_hw.gate.wait_until_blocked(1).await;

        let bad_payloads: [(&str, &[u8]); 2] = [
            ("2-byte partial fragment", &[0x0b, 0x00]),
            (
                "complete unexpected handshake message",
                &[0x0b, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00],
            ),
        ];

        for (label, payload) in bad_payloads {
            let mut client = pinned
                .for_attempt()
                .unwrap()
                .config
                .start_session(
                    QUIC_V1_VERSION,
                    "shaman.invalid",
                    &empty_transport_params(Side::Client),
                )
                .expect("start client session");
            let mut server =
                server_tls.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Client));

            let mut client_hello = Vec::new();
            assert!(client.write_handshake(&mut client_hello).is_none());
            assert!(!client_hello.is_empty());

            // Server consumes ClientHello -> suspends in AwaitServerSignature!
            server
                .read_handshake_in_space(&client_hello, EncryptionLevel::Initial)
                .expect("server accepts ClientHello and suspends");
            let mut server_hello = Vec::new();
            assert!(
                server.write_handshake(&mut server_hello).is_some(),
                "ServerHello + Handshake keys ready before signing completes"
            );
            assert_eq!(
                srv_hw.signer.signing_metrics().unwrap().waiting_inbound,
                1,
                "{label}: server signing job must be queued"
            );

            // Inject unexpected Handshake CRYPTO bytes while suspended.
            let err = server
                .read_handshake_in_space(payload, EncryptionLevel::Handshake)
                .expect_err("server must reject unexpected CRYPTO data while suspended");
            assert_eq!(
                err.code, unexpected_msg_code,
                "{label}: expected fatal UnexpectedMessage crypto alert, got {err:?}"
            );

            // Pending signing job MUST be cancelled/evicted immediately!
            let snap = srv_hw.signer.signing_metrics().unwrap();
            assert_eq!(
                snap.waiting_inbound, 0,
                "{label}: queued server signing job must be dropped immediately"
            );

            // Subsequent poll_handshake must stay failed (never resume).
            let noop = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(noop);
            assert!(
                matches!(
                    server.poll_handshake(&mut cx),
                    std::task::Poll::Ready(Err(_))
                ),
                "{label}: failed suspended server session must not resume"
            );
        }

        // Direct `rustls::quic::ServerConnection` check: trailing 2 partial
        // bytes concatenated in the SAME `read_hs_in_space` call after ClientHello!
        {
            let mut client = pinned
                .for_attempt()
                .unwrap()
                .config
                .start_session(
                    QUIC_V1_VERSION,
                    "shaman.invalid",
                    &empty_transport_params(Side::Client),
                )
                .unwrap();
            let mut client_hello = Vec::new();
            let _ = client.write_handshake(&mut client_hello);
            let mut combined = client_hello;
            combined.extend_from_slice(&[0x0b, 0x00]);

            let mut params = Vec::new();
            empty_transport_params(Side::Server).write(&mut params);
            let mut raw_server = RustlsQuicServerConnection::new_with_initial(
                server_tls.rustls_config().clone(),
                RustlsQuicVersion::V1,
                params,
                quic_v1_initial_suite(),
            )
            .expect("raw rustls quic server");

            let err = raw_server
                .read_hs_in_space(&combined, Space::Initial)
                .expect_err("trailing partial bytes in same call must fail immediately");
            assert!(
                matches!(
                    err,
                    TlsError::PeerMisbehaved(rustls::PeerMisbehaved::KeyEpochWithPendingFragment)
                ),
                "expected KeyEpochWithPendingFragment from synced aligned_handshake, got {err:?}"
            );
            assert_eq!(
                raw_server.alert(),
                Some(AlertDescription::UnexpectedMessage)
            );
            assert_eq!(
                srv_hw.signer.signing_metrics().unwrap().waiting_inbound,
                0,
                "trailing partial bytes must immediately drop/cancel queued signing job"
            );
        }

        drop(_filler);
        srv_hw.gate.release_all();
        wait_for_condition(Duration::from_secs(2), || {
            let snap = srv_hw.signer.signing_metrics().unwrap();
            snap.active_jobs == 0 && snap.waiting_total() == 0
        })
        .await;
    }

    // ---- Part B: Client suspended in AwaitClientSignature ----
    {
        let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [0xa3; 32]);
        let cli_hw =
            spawn_scripted_hardware_signer([0xa4; 32], true, SigningSchedulerConfig::default());
        let server_tls = QuicTlsServerConfig::new(
            &server_signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let pinned = QuicPinnedClient::new(
            server_signer.fingerprint(),
            &cli_hw.signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();

        let _filler = cli_hw
            .signer
            .submit_with_context(b"client-filler".to_vec(), &SignContext::local())
            .expect("submit client filler");
        cli_hw.gate.wait_until_blocked(1).await;

        let bad_payloads: [(&str, &[u8]); 2] = [
            ("2-byte partial fragment", &[0x14, 0x00]),
            (
                "complete unexpected handshake message",
                &[0x14, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00],
            ),
        ];

        for (label, payload) in bad_payloads {
            let mut client = pinned
                .for_attempt()
                .unwrap()
                .config
                .start_session(
                    QUIC_V1_VERSION,
                    "shaman.invalid",
                    &empty_transport_params(Side::Client),
                )
                .unwrap();
            let mut server =
                server_tls.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Client));

            // Exchange ClientHello -> ServerHello + Server Handshake flight.
            let mut ch = Vec::new();
            let _ = client.write_handshake(&mut ch);
            server
                .read_handshake_in_space(&ch, EncryptionLevel::Initial)
                .unwrap();
            let mut sh = Vec::new();
            assert!(server.write_handshake(&mut sh).is_some());
            let mut srv_hs = Vec::new();
            assert!(server.write_handshake(&mut srv_hs).is_some());

            // Client consumes ServerHello + Server Handshake flight -> suspends in AwaitClientSignature!
            client
                .read_handshake_in_space(&sh, EncryptionLevel::Initial)
                .unwrap();
            let mut discard = Vec::new();
            assert!(client.write_handshake(&mut discard).is_some());
            client
                .read_handshake_in_space(&srv_hs, EncryptionLevel::Handshake)
                .unwrap();
            assert_eq!(
                cli_hw.signer.signing_metrics().unwrap().waiting_local,
                1,
                "{label}: client signing job must be queued"
            );

            // Inject unexpected Handshake CRYPTO bytes while suspended.
            let err = client
                .read_handshake_in_space(payload, EncryptionLevel::Handshake)
                .expect_err("client must reject unexpected CRYPTO data while suspended");
            assert_eq!(
                err.code, unexpected_msg_code,
                "{label}: expected fatal UnexpectedMessage crypto alert, got {err:?}"
            );

            // Queued client signing job must be cancelled/evicted immediately,
            // and client MUST NOT emit 1-RTT keys!
            assert_eq!(
                cli_hw.signer.signing_metrics().unwrap().waiting_local,
                0,
                "{label}: queued client signing job must be dropped immediately"
            );
            let mut out = Vec::new();
            assert!(
                client.write_handshake(&mut out).is_none(),
                "{label}: rejected client must never switch to 1-RTT keys"
            );
            assert!(out.is_empty());
        }

        // Direct `rustls::quic::ClientConnection` check: Server Handshake flight
        // concatenated with 2 trailing partial bytes in a SINGLE `read_hs_in_space` call!
        {
            let attempt = pinned.for_attempt().unwrap();
            let mut params = Vec::new();
            empty_transport_params(Side::Server).write(&mut params);
            let mut raw_client = RustlsQuicClientConnection::new_with_initial(
                attempt.config.rustls_config().clone(),
                RustlsQuicVersion::V1,
                ServerName::try_from("shaman.invalid").unwrap().to_owned(),
                params,
                quic_v1_initial_suite(),
            )
            .expect("raw rustls quic client");
            let mut server =
                server_tls.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Client));

            let mut ch = Vec::new();
            assert!(raw_client.write_hs(&mut ch).is_none());
            server
                .read_handshake_in_space(&ch, EncryptionLevel::Initial)
                .unwrap();
            let mut sh = Vec::new();
            assert!(server.write_handshake(&mut sh).is_some());
            let mut srv_hs = Vec::new();
            assert!(server.write_handshake(&mut srv_hs).is_some());

            raw_client
                .read_hs_in_space(&sh, Space::Initial)
                .expect("raw client consumes ServerHello");
            let mut discard = Vec::new();
            assert!(raw_client.write_hs(&mut discard).is_some());

            let mut combined_hs = srv_hs;
            combined_hs.extend_from_slice(&[0x14, 0x00]);
            let err = raw_client
                .read_hs_in_space(&combined_hs, Space::Handshake)
                .expect_err("trailing partial bytes after ServerFinished must fail immediately");
            assert!(
                matches!(err, TlsError::InappropriateMessage { .. }),
                "expected InappropriateMessage, got {err:?}"
            );
            assert_eq!(
                raw_client.alert(),
                Some(AlertDescription::UnexpectedMessage)
            );
            assert_eq!(
                cli_hw.signer.signing_metrics().unwrap().waiting_local,
                0,
                "trailing partial bytes after ServerFinished must immediately drop queued client signing job"
            );
        }

        drop(_filler);
        cli_hw.gate.release_all();
        wait_for_condition(Duration::from_secs(2), || {
            let snap = cli_hw.signer.signing_metrics().unwrap();
            snap.active_jobs == 0 && snap.waiting_total() == 0
        })
        .await;
    }
}

// ---------------------------------------------------------------------------
// 10. Pre-expired carried deadline at start_sign returns TimedOut (not
//     TransportFailed / Connection) and recovers all permits (Spec #1182 finding 2)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn pre_expired_carried_deadline_at_start_sign_returns_timed_out_and_recovers_permits() {
    let clock = FakeSigningClock::new();
    let srv_hw = spawn_scripted_hardware_signer(
        [0xb1; 32],
        false,
        SigningSchedulerConfig::default().with_clock(clock.clone()),
    );
    let cli_hw = spawn_scripted_hardware_signer(
        [0xb2; 32],
        false,
        SigningSchedulerConfig::default().with_clock(clock.clone()),
    );

    let admission =
        ServingHandshakeAdmission::new(ServingAdmissionConfig::default().with_clock(clock.clone()));
    let server_tls = QuicTlsServerConfig::new(
        &srv_hw.signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let server_ep =
        Endpoint::server(server_tls.clone().into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();
    let client_ep = Endpoint::client(loopback_v4()).unwrap();
    let pinned = QuicPinnedClient::new(
        srv_hw.signer.fingerprint(),
        &cli_hw.signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Case 1: Server acquires a valid HandshakeSlot (deadline 50 ms out), then
    // the carried deadline expires BEFORE `accept_quic_with_slot` / `start_sign`
    // submits to `ScheduledSigner` (`"signing deadline already expired"`).
    {
        let carried_deadline = clock.now() + Duration::from_millis(50);
        let slot = admission
            .try_acquire_slot(ArrivalKind::Quic, Some(carried_deadline))
            .expect("slot valid before expiry");

        let cli_task = tokio::spawn({
            let ep = client_ep.clone();
            let pinned = pinned.clone();
            async move {
                connect_quic_with_context(
                    &ep,
                    &pinned,
                    server_addr,
                    "shaman.invalid",
                    QuicConnectOptions::default(),
                )
                .await
            }
        });
        let inc = server_ep.accept().await.expect("incoming arrival");

        // Advance FakeSigningClock past the carried deadline right before
        // `accept_quic_with_slot` invokes `incoming.accept_with` -> `start_sign`!
        clock.advance(Duration::from_millis(60));
        let srv_res = accept_quic_with_slot(
            &admission,
            slot,
            &server_tls,
            inc,
            QuicAcceptOptions::default(),
        )
        .await;
        assert!(
            matches!(srv_res, Err(QuicServingHandshakeError::TimedOut)),
            "pre-expired carried deadline must classify as TimedOut, got {srv_res:?}"
        );
        let _ = cli_task.await;

        let snap = admission.metrics_snapshot();
        assert_eq!(snap.quic.timed_out, 1);
        assert_eq!(
            snap.quic.failed_transport, 0,
            "pre-expired deadline must NOT be misclassified as failed_transport"
        );
        assert_eq!(snap.active_handshakes, 0);
        assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    }

    // Case 2: Client-side carried deadline expires mid-handshake right before
    // `start_sign` runs (triggers `"signing deadline already expired"` directly
    // inside `QuicPqSigningKey::start_sign`!).
    {
        // Pause server briefly so client has sent ClientHello, then advance
        // clock past client's carried deadline right before server finishes
        // sending ServerFinished -> client's `start_sign` hits scheduler.rs:1694!
        let srv_gate_hw = spawn_scripted_hardware_signer(
            [0xb3; 32],
            true,
            SigningSchedulerConfig::default().with_clock(clock.clone()),
        );
        let srv_tls_2 = QuicTlsServerConfig::new(
            &srv_gate_hw.signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let srv_ep_2 =
            Endpoint::server(srv_tls_2.clone().into_noq_server_config(), loopback_v4()).unwrap();
        let srv_addr_2 = srv_ep_2.local_addr().unwrap();
        let pinned_2 = QuicPinnedClient::new(
            srv_gate_hw.signer.fingerprint(),
            &cli_hw.signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();

        // Direct session test proving `start_sign` itself rejects a pre-expired
        // carried deadline with `"signing deadline already expired"` and latches
        // TimedOut (zero hardware worker invocation!).
        let pre_expired = clock.now();
        clock.advance(Duration::from_millis(5));
        let pre_expired_ctx = SignContext::local().with_enclosing_deadline(pre_expired);
        let cli_res = connect_quic_with_context(
            &client_ep,
            &pinned_2,
            srv_addr_2,
            "shaman.invalid",
            QuicConnectOptions::default()
                .with_sign_context(pre_expired_ctx)
                .with_clock(clock.clone()),
        )
        .await;
        assert!(
            matches!(cli_res, Err(QuicClientConnectError::TimedOut)),
            "pre-expired client carried deadline must return TimedOut, got {cli_res:?}"
        );

        // Now verify mid-handshake expiry right at `start_sign` on server side:
        // server `for_sign_context` with an already-expired deadline fails
        // `read_handshake_in_space` immediately via `"signing deadline already expired"`
        // WITHOUT invoking the hardware worker, AND `accept_quic_with_slot`
        // maps that failure to `TimedOut` even if the outer clock hasn't been
        // checked yet.
        let sign_calls_before = srv_gate_hw.sign_calls.load(Ordering::Acquire);
        let expired_server_tls = srv_tls_2
            .for_sign_context(SignContext::inbound().with_enclosing_deadline(pre_expired))
            .unwrap();
        let mut srv_sess = expired_server_tls
            .start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Client));
        let mut cli_sess = pinned_2
            .for_attempt()
            .unwrap()
            .config
            .start_session(
                QUIC_V1_VERSION,
                "shaman.invalid",
                &empty_transport_params(Side::Client),
            )
            .unwrap();
        let mut ch = Vec::new();
        let _ = cli_sess.write_handshake(&mut ch);
        let err = srv_sess
            .read_handshake_in_space(&ch, EncryptionLevel::Initial)
            .expect_err("pre-expired start_sign must fail immediately");
        assert!(
            err.reason.contains("deadline") || err.reason.contains("expired"),
            "expected deadline expiry reason from scheduler, got: {err:?}"
        );
        assert_eq!(
            srv_gate_hw.sign_calls.load(Ordering::Acquire),
            sign_calls_before,
            "pre-expired job must be rejected at submission without touching hardware worker"
        );

        srv_gate_hw.gate.release_all();
        srv_ep_2.close(0u32.into(), b"done");
    }

    assert_eq!(admission.available_slots(), SERVING_HANDSHAKES_AT_ONCE);
    assert_eq!(srv_hw.signer.signing_metrics().unwrap().active_jobs, 0);
    assert_eq!(cli_hw.signer.signing_metrics().unwrap().active_jobs, 0);

    server_ep.close(0u32.into(), b"done");
    client_ep.close(0u32.into(), b"done");
}
