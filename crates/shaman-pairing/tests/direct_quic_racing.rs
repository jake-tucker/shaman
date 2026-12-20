//! Focused regression tests for Phase 2 direct QUIC-vs-TCP candidate racing,
//! WSL preference, shared 4-attempt budget, single bounded late upgrade without
//! request duplication, per-network/per-destination 2-failure 5-minute UDP
//! suppression, proxy restrictions, attempt-local failure isolation, and route
//! cuts (Spec #1168, ADR-0121, #1189).

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZeroU16,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Full};
use shaman_identity::{CanonicalIdentity, Fingerprint};
use shaman_pairing::{
    AttemptFailure, BoxAnswerBody, ByteStream, CarrierKind, CustomCarrier, CustomUnanswered,
    DirectAddressPolicy, DirectDialLimits, DirectHostname, DirectHostnameEndpoint,
    DirectIpEndpoint, DirectPorts, DirectProxies, DirectQuicConfig, DirectQuicDialRequest,
    DirectQuicDialSuccess, DirectQuicDialer, GivenIdentity, GivenRelays, HostnameProvenance,
    IdentityMaterial, IpProvenance, Keepalive, MULTIPLEXED, OsHostResolver,
    PAIRING_PROTOCOL_HEADER, PairingHealth, PairingHttpClient, PairingProtocol, PinnedTls,
    QuicDialError, Redeemer, RedeemerTimings, RelayJoin, RelayWays, RequestBody, StagedDialInput,
    StagedDirectWay, StagedWay, UdpSuppressionDecision, UdpSuppressionKey, UdpSuppressionTable,
    UnsupportedWslTransport, VmId, Wanted, WayDialer, WslDial, WslListener, WslTransport,
    dial_staged_input_with_upgrade,
    invite_v2::InviteToken,
    pq::{
        AuthenticatedServerConnection, ClientEligibility, pq_server_config,
        pq_tls_accept_with_context,
    },
};
use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, StatedGrant, Way};
use tokio::{
    net::TcpListener,
    sync::{Notify, watch},
};

fn fresh_identity() -> IdentityMaterial {
    IdentityMaterial::new(shaman_identity::testing::fresh_signer(
        shaman_identity::IdentityKind::SoftwareMlDsa87,
    ))
}

fn test_grant() -> PeerGrant {
    PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
}

// ---------------------------------------------------------------------------
// Synthetic HTTP/2 TCP + Relay + WSL test server helpers
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct AllowAllClients;

impl ClientEligibility for AllowAllClients {
    fn is_eligible(&self, _identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        true
    }
}

struct TestH2Server {
    addr: SocketAddr,
    requests_received: Arc<AtomicUsize>,
    _task: tokio::task::JoinHandle<()>,
}

impl TestH2Server {
    async fn start(identity: IdentityMaterial, response_delay: Duration) -> Self {
        Self::start_with_accept_delay(identity, Duration::ZERO, response_delay).await
    }

    async fn start_with_accept_delay(
        identity: IdentityMaterial,
        accept_delay: Duration,
        response_delay: Duration,
    ) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tls_cfg = pq_server_config(
            &identity.signer,
            Arc::new(AllowAllClients),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(tls_cfg.config);
        let requests_received = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests_received);

        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let counter = Arc::clone(&counter);
                tokio::spawn(async move {
                    if !accept_delay.is_zero() {
                        tokio::time::sleep(accept_delay).await;
                    }
                    let Ok(tls) = pq_tls_accept_with_context(
                        &acceptor,
                        stream,
                        shaman_identity::SignContext::inbound(),
                    )
                    .await
                    else {
                        return;
                    };
                    let svc =
                        hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                            let counter = Arc::clone(&counter);
                            async move {
                                let path = req.uri().path().to_owned();
                                if path != "/health" {
                                    counter.fetch_add(1, Ordering::AcqRel);
                                }
                                if !response_delay.is_zero() && path != "/health" {
                                    tokio::time::sleep(response_delay).await;
                                }
                                let resp = if path == "/health" {
                                    let health = PairingHealth {
                                        protocol_version: PairingProtocol::CURRENT.version,
                                        host: None,
                                        grant: StatedGrant::from(test_grant()),
                                        transport_support: Default::default(),
                                    };
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(header::CONTENT_TYPE, "application/json")
                                        .header(
                                            PAIRING_PROTOCOL_HEADER,
                                            PairingProtocol::CURRENT.header_value(),
                                        )
                                        .body(Full::new(Bytes::from(
                                            serde_json::to_vec(&health).unwrap(),
                                        )))
                                        .unwrap()
                                } else {
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(
                                            PAIRING_PROTOCOL_HEADER,
                                            PairingProtocol::CURRENT.header_value(),
                                        )
                                        .body(Full::new(Bytes::from("tcp-ok")))
                                        .unwrap()
                                };
                                Ok::<_, std::convert::Infallible>(resp)
                            }
                        });
                    let _ = hyper::server::conn::http2::Builder::new(
                        hyper_util::rt::TokioExecutor::new(),
                    )
                    .serve_connection(hyper_util::rt::TokioIo::new(tls), svc)
                    .await;
                });
            }
        });

        Self {
            addr,
            requests_received,
            _task: task,
        }
    }
}

// ---------------------------------------------------------------------------
// Synthetic CustomCarrier + DirectQuicDialer
// ---------------------------------------------------------------------------

struct MockQuicCarrier {
    upgrades: Arc<AtomicBool>,
    relay_permitted: AtomicBool,
    kind: CarrierKind,
    closed: AtomicBool,
    give_up_called: Arc<AtomicBool>,
    requests_received: Arc<AtomicUsize>,
    tag: &'static str,
}

impl MockQuicCarrier {
    fn new(tag: &'static str) -> (Arc<Self>, Arc<AtomicBool>, Arc<AtomicUsize>) {
        let give_up = Arc::new(AtomicBool::new(false));
        let reqs = Arc::new(AtomicUsize::new(0));
        (
            Arc::new(Self {
                upgrades: Arc::default(),
                relay_permitted: AtomicBool::default(),
                kind: CarrierKind::Http3DirectQuic,
                closed: AtomicBool::new(false),
                give_up_called: Arc::clone(&give_up),
                requests_received: Arc::clone(&reqs),
                tag,
            }),
            give_up,
            reqs,
        )
    }
}

impl CustomCarrier for MockQuicCarrier {
    fn set_packet_demand(&self, demand: shaman_pairing::PacketDemand) {
        self.relay_permitted
            .store(demand.relay.is_some(), Ordering::Release);
        self.upgrades.store(
            demand.upgrades && demand.foreground && demand.relay.is_some(),
            Ordering::Release,
        );
    }

    fn send(
        &self,
        request: Request<RequestBody>,
    ) -> BoxFuture<'static, Result<Response<BoxAnswerBody>, CustomUnanswered>> {
        if self.closed.load(Ordering::Acquire) {
            return Box::pin(async {
                Err(CustomUnanswered {
                    delivered: false,
                    stale: true,
                })
            });
        }
        let path = request.uri().path().to_owned();
        if path != "/health" {
            self.requests_received.fetch_add(1, Ordering::AcqRel);
        }
        if path == shaman_pairing::PAIRING_WITHDRAWAL_PATH {
            return Box::pin(std::future::pending());
        }
        let tag = self.tag;
        Box::pin(async move {
            let resp = if path == "/health" {
                let health = PairingHealth {
                    protocol_version: PairingProtocol::CURRENT.version,
                    host: None,
                    grant: StatedGrant::from(test_grant()),
                    transport_support: Default::default(),
                };
                let body: BoxAnswerBody = Box::pin(
                    Full::new(Bytes::from(serde_json::to_vec(&health).unwrap()))
                        .map_err(|never| match never {}),
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(body)
                    .unwrap()
            } else {
                let body: BoxAnswerBody =
                    Box::pin(Full::new(Bytes::from(tag)).map_err(|never| match never {}));
                Response::builder()
                    .status(StatusCode::OK)
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.header_value(),
                    )
                    .body(body)
                    .unwrap()
            };
            Ok(resp)
        })
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn give_up(&self) {
        self.closed.store(true, Ordering::Release);
        self.give_up_called.store(true, Ordering::Release);
    }

    fn kind(&self) -> CarrierKind {
        self.kind
    }
}

#[derive(Clone)]
enum QuicBehavior {
    SucceedAfter {
        delay: Duration,
        tag: &'static str,
    },
    WaitForGate {
        gate: Arc<Notify>,
        tag: &'static str,
    },
    FailAfter {
        delay: Duration,
        error: QuicDialError,
    },
    BlockUntilCancelledOrTimeout,
}

struct ScriptedQuicDialer {
    server_identity: IdentityMaterial,
    behavior_by_addr: StdMutex<HashMap<SocketAddr, QuicBehavior>>,
    default_behavior: StdMutex<QuicBehavior>,
    calls: AtomicUsize,
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
    cancelled: AtomicUsize,
    created_carriers: StdMutex<Vec<(Arc<AtomicBool>, Arc<AtomicUsize>)>>,
    seen_addrs: StdMutex<Vec<SocketAddr>>,
    call_timestamps: StdMutex<Vec<tokio::time::Instant>>,
}

impl ScriptedQuicDialer {
    fn new(server_identity: IdentityMaterial, default_behavior: QuicBehavior) -> Arc<Self> {
        Arc::new(Self {
            server_identity,
            behavior_by_addr: StdMutex::new(HashMap::new()),
            default_behavior: StdMutex::new(default_behavior),
            calls: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            peak_in_flight: AtomicUsize::new(0),
            cancelled: AtomicUsize::new(0),
            created_carriers: StdMutex::new(Vec::new()),
            seen_addrs: StdMutex::new(Vec::new()),
            call_timestamps: StdMutex::new(Vec::new()),
        })
    }

    fn set_default(&self, behavior: QuicBehavior) {
        *self.default_behavior.lock().unwrap() = behavior;
    }

    fn set_for_addr(&self, addr: SocketAddr, behavior: QuicBehavior) {
        self.behavior_by_addr.lock().unwrap().insert(addr, behavior);
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }

    fn peak_in_flight(&self) -> usize {
        self.peak_in_flight.load(Ordering::Acquire)
    }

    fn cancelled(&self) -> usize {
        self.cancelled.load(Ordering::Acquire)
    }
}

struct InFlightGuard<'a> {
    in_flight: &'a AtomicUsize,
    cancelled: &'a AtomicUsize,
    completed: bool,
}
impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        if !self.completed {
            self.cancelled.fetch_add(1, Ordering::AcqRel);
        }
    }
}

struct ScriptedQuicHarness {
    inner: Arc<ScriptedQuicDialer>,
}

impl ScriptedQuicHarness {
    fn new(server_identity: IdentityMaterial, default_behavior: QuicBehavior) -> Arc<Self> {
        Arc::new(Self {
            inner: ScriptedQuicDialer::new(server_identity, default_behavior),
        })
    }

    fn set_default(&self, behavior: QuicBehavior) {
        self.inner.set_default(behavior);
    }

    fn set_for_addr(&self, addr: SocketAddr, behavior: QuicBehavior) {
        self.inner.set_for_addr(addr, behavior);
    }

    fn calls(&self) -> usize {
        self.inner.calls()
    }

    fn peak_in_flight(&self) -> usize {
        self.inner.peak_in_flight()
    }

    fn cancelled(&self) -> usize {
        self.inner.cancelled()
    }

    fn created_carriers(&self) -> Vec<(Arc<AtomicBool>, Arc<AtomicUsize>)> {
        self.inner.created_carriers.lock().unwrap().clone()
    }
}

impl DirectQuicDialer for ScriptedQuicHarness {
    fn dial(
        &self,
        request: DirectQuicDialRequest,
    ) -> BoxFuture<'static, Result<DirectQuicDialSuccess, QuicDialError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner.calls.fetch_add(1, Ordering::AcqRel);
            inner.seen_addrs.lock().unwrap().push(request.address);
            inner
                .call_timestamps
                .lock()
                .unwrap()
                .push(tokio::time::Instant::now());
            let cur = inner.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
            inner.peak_in_flight.fetch_max(cur, Ordering::AcqRel);
            let mut guard = InFlightGuard {
                in_flight: &inner.in_flight,
                cancelled: &inner.cancelled,
                completed: false,
            };

            let behavior = inner
                .behavior_by_addr
                .lock()
                .unwrap()
                .get(&request.address)
                .cloned()
                .unwrap_or_else(|| inner.default_behavior.lock().unwrap().clone());

            let mut interest = request.wanted.0;
            let make_ok = |tag: &'static str| {
                let (carrier, give_up, reqs) = MockQuicCarrier::new(tag);
                inner.created_carriers.lock().unwrap().push((give_up, reqs));
                Ok(DirectQuicDialSuccess {
                    carrier,
                    server: AuthenticatedServerConnection::from_verified_identity(
                        inner.server_identity.identity().clone(),
                        &inner.server_identity.fingerprint(),
                    )
                    .unwrap(),
                })
            };

            match behavior {
                QuicBehavior::SucceedAfter { delay, tag } => {
                    tokio::select! {
                        biased;
                        () = async { while interest.changed().await.is_ok() {} } => {
                            Err(QuicDialError::cancelled("cancelled"))
                        }
                        () = tokio::time::sleep(delay) => {
                            guard.completed = true;
                            make_ok(tag)
                        }
                    }
                }
                QuicBehavior::WaitForGate { gate, tag } => {
                    tokio::select! {
                        biased;
                        () = async { while interest.changed().await.is_ok() {} } => {
                            Err(QuicDialError::cancelled("cancelled"))
                        }
                        () = gate.notified() => {
                            guard.completed = true;
                            make_ok(tag)
                        }
                    }
                }
                QuicBehavior::FailAfter { delay, error } => {
                    tokio::select! {
                        biased;
                        () = async { while interest.changed().await.is_ok() {} } => {
                            Err(QuicDialError::cancelled("cancelled"))
                        }
                        () = tokio::time::sleep(delay) => {
                            guard.completed = true;
                            Err(error)
                        }
                    }
                }
                QuicBehavior::BlockUntilCancelledOrTimeout => {
                    tokio::select! {
                        biased;
                        () = async { while interest.changed().await.is_ok() {} } => {
                            Err(QuicDialError::cancelled("cancelled"))
                        }
                        () = tokio::time::sleep(request.timeout) => {
                            guard.completed = true;
                            Err(QuicDialError::udp_reachability("UDP didn't answer"))
                        }
                    }
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Synthetic WSL and Relay helpers
// ---------------------------------------------------------------------------

struct FakeWslTransport {
    target_addr: SocketAddr,
    dials: AtomicUsize,
}

impl WslTransport for FakeWslTransport {
    fn can_dial(&self) -> bool {
        true
    }

    fn bind(&self, _vm_id: Option<VmId>, _port: u32) -> std::io::Result<Box<dyn WslListener>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "not needed",
        ))
    }

    fn dial(&self, _vm_id: Option<VmId>, _port: u32, _wanted: Wanted) -> WslDial {
        self.dials.fetch_add(1, Ordering::AcqRel);
        let addr = self.target_addr;
        Box::pin(async move {
            let stream = tokio::net::TcpStream::connect(addr).await?;
            Ok(Box::new(stream) as Box<dyn ByteStream>)
        })
    }

    fn current_vm_id(&self) -> Option<VmId> {
        None
    }

    fn set_vm_id(&self, _vm_id: Option<VmId>) {}
}

struct FakeRelayWays {
    byte_started: Notify,
    relay_url: String,
    target_addr: SocketAddr,
    joins: AtomicUsize,
    join_timestamps: StdMutex<Vec<tokio::time::Instant>>,
}

impl RelayWays for FakeRelayWays {
    fn served_through(&self, relay: &str) -> Option<String> {
        (relay == self.relay_url).then(|| self.relay_url.clone())
    }

    fn chosen(&self, relay: &str) -> bool {
        relay == self.relay_url
    }

    fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
        self.byte_started.notify_one();
        self.joins.fetch_add(1, Ordering::AcqRel);
        self.join_timestamps
            .lock()
            .unwrap()
            .push(tokio::time::Instant::now());
        let addr = self.target_addr;
        Box::pin(async move {
            let stream = tokio::net::TcpStream::connect(addr).await?;
            Ok(Box::new(stream) as Box<dyn ByteStream>)
        })
    }
}

fn base_dialer(
    server_pin: Fingerprint,
    direct_quic: DirectQuicConfig,
    proxies: DirectProxies,
    relays: GivenRelays,
    wsl: Arc<dyn WslTransport>,
    direct_head_start: Duration,
) -> WayDialer {
    WayDialer {
        proxies,
        relays,
        wsl,
        server: server_pin,
        handshake_timeout: Duration::from_secs(5),
        direct_head_start,
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(15),
            timeout: Duration::from_secs(30),
        },
        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
        keepalive_pause: None,
        direct_quic,
    }
}

fn dual_ip_way(addr: SocketAddr, udp_port: u16) -> StagedDirectWay {
    StagedDirectWay::Ip(
        DirectIpEndpoint::new(
            addr,
            NonZeroU16::new(udp_port),
            IpProvenance::Automatic,
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        )
        .unwrap(),
    )
}

// ---------------------------------------------------------------------------
// 1. WSL preference over direct QUIC and TCP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsl_preference_beats_direct_quic_and_tcp() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::SucceedAfter {
            delay: Duration::ZERO,
            tag: "quic",
        },
    );
    let wsl = Arc::new(FakeWslTransport {
        target_addr: server.addr,
        dials: AtomicUsize::new(0),
    });
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        wsl.clone(),
        Duration::from_millis(250),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let input = StagedDialInput {
        wsl_ports: vec![5001],
        unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
        ..Default::default()
    };
    let (wanted_tx, wanted_rx) = watch::channel(());
    let result = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer,
        Arc::new(OsHostResolver::default()),
        DirectDialLimits::default(),
        Wanted(wanted_rx),
        None,
    )
    .await
    .expect("WSL should win");
    drop(wanted_tx);

    assert_eq!(result.winner.way, StagedWay::Wsl { port: 5001 });
    assert_eq!(result.winner.carrier.kind(), CarrierKind::Http2Wsl);
    assert_eq!(wsl.dials.load(Ordering::Acquire), 1);
    assert_eq!(
        quic.calls(),
        0,
        "WSL preference must win before starting direct QUIC"
    );
    assert!(result.late_upgrade.is_none());
}

// ---------------------------------------------------------------------------
// 2. QUIC at 0 ms, TCP at 100 ms (or earlier on QUIC fail), Relay at 250 ms
// ---------------------------------------------------------------------------

#[tokio::test]
async fn quic_starts_immediately_tcp_after_head_start_and_earlier_on_quic_failure() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    // Case A: QUIC responds quickly -> QUIC wins at t=0 before TCP head start elapses.
    let quic_fast = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::SucceedAfter {
            delay: Duration::from_millis(5),
            tag: "quic-fast",
        },
    );
    let dialer_a = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic_fast.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_millis(250),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(100),
        direct_attempt_timeout: Duration::from_millis(400),
        late_upgrade_timeout: Duration::from_millis(400),
        ..DirectDialLimits::default()
    };
    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
        ..Default::default()
    };
    let (_tx, rx) = watch::channel(());
    let win_a = dial_staged_input_with_upgrade(
        input.clone(),
        tls.clone(),
        dialer_a,
        Arc::new(OsHostResolver::default()),
        limits,
        Wanted(rx),
        None,
    )
    .await
    .expect("QUIC should win");
    assert_eq!(win_a.winner.carrier.kind(), CarrierKind::Http3DirectQuic);
    assert!(win_a.late_upgrade.is_none());

    // Case B: QUIC hangs (blocked UDP) -> TCP starts after `quic_tcp_head_start` (80ms) and wins!
    let quic_blocked = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::BlockUntilCancelledOrTimeout,
    );
    let dialer_b = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic_blocked.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_millis(250),
    );
    let limits_b = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(80),
        direct_attempt_timeout: Duration::from_millis(400),
        late_upgrade_timeout: Duration::from_millis(400),
        ..DirectDialLimits::default()
    };
    let start_b = tokio::time::Instant::now();
    let (_tx, rx) = watch::channel(());
    let win_b = dial_staged_input_with_upgrade(
        input.clone(),
        tls.clone(),
        dialer_b,
        Arc::new(OsHostResolver::default()),
        limits_b,
        Wanted(rx),
        None,
    )
    .await
    .expect("TCP fallback should win");
    let elapsed_b = start_b.elapsed();
    assert_eq!(win_b.winner.carrier.kind(), CarrierKind::Http2Tcp);
    assert!(
        elapsed_b >= Duration::from_millis(70),
        "TCP should wait for QUIC head start (~80ms), elapsed={elapsed_b:?}"
    );
    assert!(
        win_b.late_upgrade.is_some(),
        "in-flight QUIC should attach as single bounded late upgrade"
    );

    // Case C: QUIC fails immediately (5ms) -> TCP launches IMMEDIATELY without waiting 200ms!
    let quic_fail_fast = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(5),
            error: QuicDialError::udp_reachability("ICMP port unreachable"),
        },
    );
    let dialer_c = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic_fail_fast),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_millis(250),
    );
    let limits_c = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(250),
        direct_attempt_timeout: Duration::from_millis(500),
        ..DirectDialLimits::default()
    };
    let start_c = tokio::time::Instant::now();
    let (_tx, rx) = watch::channel(());
    let win_c = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer_c,
        Arc::new(OsHostResolver::default()),
        limits_c,
        Wanted(rx),
        None,
    )
    .await
    .expect("TCP fallback should win early on fast QUIC failure");
    let elapsed_c = start_c.elapsed();
    assert_eq!(win_c.winner.carrier.kind(), CarrierKind::Http2Tcp);
    assert!(
        elapsed_c < Duration::from_millis(180),
        "TCP should launch immediately on early QUIC failure instead of waiting 250ms, elapsed={elapsed_c:?}"
    );
    assert_eq!(win_c.failed_udp_keys_for_winner.len(), 1);
}

struct SlowPacketDialer {
    upgrades: Arc<AtomicBool>,
    attempts: AtomicUsize,
    stall: bool,
    relay: Arc<FakeRelayWays>,
    server: IdentityMaterial,
}

impl DirectQuicDialer for SlowPacketDialer {
    fn dial_packet(
        &self,
        request: shaman_pairing::direct_quic::PacketQuicDialRequest,
    ) -> BoxFuture<'static, Option<DirectQuicDialSuccess>> {
        self.attempts.fetch_add(1, Ordering::Relaxed);
        let upgrades = self.upgrades.clone();
        let stall = self.stall;
        let relay = self.relay.clone();
        let server = self.server.identity().clone();
        Box::pin(async move {
            // Release the packet handshake only when the byte fallback starts.
            relay.byte_started.notified().await;
            if stall {
                std::future::pending::<()>().await;
            }
            let (mut carrier, _, _) = MockQuicCarrier::new("relay");
            Arc::get_mut(&mut carrier).unwrap().upgrades = upgrades;
            Arc::get_mut(&mut carrier).unwrap().kind = CarrierKind::Http3Relay;
            Some(DirectQuicDialSuccess {
                carrier,
                server: AuthenticatedServerConnection::from_verified_identity(
                    server,
                    &request.server_pin,
                )
                .unwrap(),
            })
        })
    }

    fn dial(
        &self,
        _: DirectQuicDialRequest,
    ) -> BoxFuture<'static, Result<DirectQuicDialSuccess, QuicDialError>> {
        panic!("no direct candidates")
    }
}

#[tokio::test]
async fn relay_quic_can_finish_while_http2_fallback_is_connecting() {
    assert_eq!(
        race_slow_packet_join(false).await.carrier.kind(),
        CarrierKind::Http3Relay
    );
}

#[tokio::test]
async fn relay_http2_can_win_while_packet_join_stalls() {
    assert_eq!(
        race_slow_packet_join(true).await.carrier.kind(),
        CarrierKind::Http2Relay
    );
}

struct RelayRace {
    carrier: shaman_pairing::Carrier,
    relay: Arc<FakeRelayWays>,
    server: IdentityMaterial,
    backend: TestH2Server,
    peer: IdentityMaterial,
}

async fn race_slow_packet_join(stall: bool) -> RelayRace {
    let server = fresh_identity();
    let backend = TestH2Server::start(server.clone(), Duration::ZERO).await;
    let relay = Arc::new(FakeRelayWays {
        relay_url: "https://relay.example.test".to_owned(),
        byte_started: Notify::new(),
        target_addr: backend.addr,
        joins: AtomicUsize::new(0),
        join_timestamps: StdMutex::new(Vec::new()),
    });
    let given = GivenRelays::default();
    assert!(given.set(relay.clone()).is_ok());
    let peer = fresh_identity();
    let tls = PinnedTls::new(server.fingerprint(), &peer, None).unwrap();
    let mut dialer = base_dialer(
        server.fingerprint(),
        DirectQuicConfig::with_dialer(Arc::new(SlowPacketDialer {
            upgrades: Arc::default(),
            stall,
            attempts: AtomicUsize::new(0),
            relay: relay.clone(),
            server: server.clone(),
        })),
        DirectProxies::given("", ""),
        given,
        Arc::new(UnsupportedWslTransport),
        Duration::ZERO,
    );
    dialer.handshake_timeout = Duration::from_millis(400);
    let input = StagedDialInput {
        relays: vec![relay.relay_url.clone()],
        ..Default::default()
    };
    let (_tx, rx) = watch::channel(());
    let start = tokio::time::Instant::now();
    let win = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer,
        Arc::new(OsHostResolver::default()),
        DirectDialLimits::default(),
        Wanted(rx),
        None,
    )
    .await
    .unwrap();
    assert_eq!(relay.joins.load(Ordering::Acquire), 1);
    assert!(relay.join_timestamps.lock().unwrap()[0] >= start + Duration::from_millis(200));
    assert_eq!(backend.requests_received.load(Ordering::Acquire), 0);
    RelayRace {
        carrier: win.winner.carrier,
        relay,
        server,
        backend,
        peer,
    }
}

#[tokio::test]
async fn foreground_listing_allows_one_authenticated_packet_upgrade() {
    check_phone_relay_upgrade(UpgradeCase::Succeeds).await;
}

#[tokio::test]
async fn stalled_packet_upgrade_leaves_byte_relay_standing_without_redialling() {
    check_phone_relay_upgrade(UpgradeCase::Stalls).await;
}

#[tokio::test]
async fn backgrounding_cancels_a_pending_packet_upgrade() {
    check_phone_relay_upgrade(UpgradeCase::Background).await;
}

struct RelayFixture {
    redeemer: Redeemer,
    client: shaman_pairing::StrongClient,
    quic: Arc<SlowPacketDialer>,
    relay: Arc<FakeRelayWays>,
    fallback: shaman_pairing::Carrier,
    backend: TestH2Server,
    server: IdentityMaterial,
    _dir: tempfile::TempDir,
    logins: watch::Sender<shaman_protocol::RelayListing>,
}

impl RelayFixture {
    async fn start(stall: bool) -> Self {
        use shaman_protocol::{Remote, RemoteStatus};
        let RelayRace {
            carrier: fallback,
            relay,
            server,
            backend,
            peer,
        } = race_slow_packet_join(true).await;
        let quic = Arc::new(SlowPacketDialer {
            upgrades: Arc::default(),
            attempts: AtomicUsize::new(0),
            stall,
            relay: relay.clone(),
            server: server.clone(),
        });
        let dir = tempfile::tempdir().unwrap();
        let redeemer = Redeemer::new(
            dir.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(peer)),
            RedeemerTimings {
                direct_retry_interval: Duration::from_millis(5),
                handshake_timeout: Duration::from_millis(100),
                ..Default::default()
            },
        )
        .unwrap()
        .with_direct_quic_dialer(quic.clone());
        redeemer.reach_relays_through(relay.clone());
        let way = Way::Relay(relay.relay_url.clone());
        let origin = server.fingerprint().to_hex();
        let stored = shaman_pairing::StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "desk".into(),
                fingerprint: origin.clone(),
                ways: vec![way.clone()],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server.fingerprint(),
            answered: vec![],
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: Default::default(),
        };
        redeemer
            .change_remotes(|v| {
                v.push(stored.clone());
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));
        let client = redeemer
            .staged_pairing_client(&stored)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let route = client.over(&way);
        route.install_standing(fallback.clone());

        Self {
            redeemer,
            client,
            quic,
            relay,
            fallback,
            backend,
            server,
            _dir: dir,
            logins: watch::Sender::new(shaman_protocol::RelayListing {
                instance: uuid::Uuid::new_v4(),
                revision: 0,
                relays: vec![],
            }),
        }
    }

    fn direct_carrier(&self) -> (shaman_pairing::Carrier, Arc<AtomicBool>) {
        let (transport, _, _) = MockQuicCarrier::new("direct");
        let upgrades = transport.upgrades.clone();
        let facts = AuthenticatedServerConnection::from_verified_identity(
            self.server.identity().clone(),
            &self.server.fingerprint(),
        )
        .unwrap();
        (
            shaman_pairing::Carrier::from_custom(transport, facts),
            upgrades,
        )
    }

    fn app(&self) -> impl Drop + use<> {
        self.redeemer.open_app(self.logins.subscribe())
    }
}

#[tokio::test]
async fn pending_withdrawals_pause_upgrades_without_cutting_the_authenticated_relay() {
    let fixture = RelayFixture::start(false).await;
    let (mut transport, _, received) = MockQuicCarrier::new("relay");
    Arc::get_mut(&mut transport).unwrap().kind = CarrierKind::Http3Relay;
    let facts = AuthenticatedServerConnection::from_verified_identity(
        fixture.server.identity().clone(),
        &fixture.server.fingerprint(),
    )
    .unwrap();
    fixture
        .client
        .install_replaced_winner(shaman_pairing::StagedDialWinner {
            way: StagedWay::Relay(fixture.relay.relay_url.clone()),
            resolved_address: None,
            lan_candidate: None,
            carrier: shaman_pairing::Carrier::from_custom(transport.clone(), facts),
        });
    let _app = fixture.app();
    wait_for_upgrades(&transport.upgrades).await;
    let mut one = Box::pin(fixture.redeemer.remove_remote("desk"));
    assert!(futures_util::poll!(&mut one).is_pending());
    tokio::time::timeout(Duration::from_millis(250), async {
        while transport.upgrades.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("withdrawal should stop upgrades before its response");
    assert!(transport.relay_permitted.load(Ordering::Acquire));
    assert_eq!(received.load(Ordering::Acquire), 1);

    let mut all = Box::pin(
        fixture
            .redeemer
            .ask_every_remote_to_withdraw(Duration::from_millis(500)),
    );
    assert!(futures_util::poll!(&mut all).is_pending());
    drop(one);
    tokio::task::yield_now().await;
    assert!(!transport.upgrades.load(Ordering::Acquire));
    assert_eq!(received.load(Ordering::Acquire), 2);
    drop(all);
    wait_for_upgrades(&transport.upgrades).await;
}

#[tokio::test]
async fn apps_keep_the_relay_upgrade_wanted_until_the_last_app_leaves() {
    let fixture = RelayFixture::start(false).await;
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(fixture.quic.attempts.load(Ordering::Acquire), 0);
    let first = fixture.app();
    let second = fixture.app();
    drop(first);
    tokio::time::timeout(Duration::from_millis(500), async {
        while fixture.quic.attempts.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("open app should retry packet QUIC");
    drop(second);
    fixture.relay.byte_started.notify_one();
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        fixture
            .client
            .over(&Way::Relay(fixture.relay.relay_url.clone()))
            .peek_standing_kind(),
        Some(CarrierKind::Http2Relay)
    );
}

#[tokio::test]
async fn app_demand_follows_a_replacement_carrier() {
    let fixture = RelayFixture::start(false).await;
    let first = fixture.app();
    let second = fixture.app();
    fixture.relay.byte_started.notify_one();
    wait_for_upgrades(&fixture.quic.upgrades).await;
    drop(first);
    assert!(fixture.quic.upgrades.load(Ordering::Acquire));
    drop(second);
    assert!(!fixture.quic.upgrades.load(Ordering::Acquire));
    assert_eq!(
        fixture
            .client
            .over(&Way::Relay(fixture.relay.relay_url.clone()))
            .peek_standing_kind(),
        Some(CarrierKind::Http3Relay)
    );
}

#[tokio::test]
async fn app_demand_reaches_a_newly_installed_lan_carrier() {
    let fixture = RelayFixture::start(true).await;
    let app = fixture.app();
    let (carrier, upgrades) = fixture.direct_carrier();
    fixture.client.install_standing_lan(
        shaman_pairing::DiscoveryCandidateKey::new(
            1,
            Ipv4Addr::LOCALHOST.into(),
            DirectPorts::from_dual(7443, 7443).unwrap(),
        ),
        carrier,
    );
    wait_for_upgrades(&upgrades).await;
    drop(app);
    assert!(!upgrades.load(Ordering::Acquire));
}

#[tokio::test]
async fn app_demand_reaches_a_winner_installed_after_health() {
    let fixture = RelayFixture::start(true).await;
    let app = fixture.app();
    let (carrier, upgrades) = fixture.direct_carrier();
    fixture
        .client
        .install_staged_winner(shaman_pairing::StagedDialWinner {
            way: StagedWay::Direct(dual_ip_way(fixture.backend.addr, 7443)),
            resolved_address: Some(fixture.backend.addr),
            lan_candidate: None,
            carrier,
        });
    wait_for_upgrades(&upgrades).await;
    drop(app);
    assert!(!upgrades.load(Ordering::Acquire));
}

async fn wait_for_upgrades(upgrades: &AtomicBool) {
    tokio::time::timeout(Duration::from_millis(500), async {
        while !upgrades.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement should inherit app demand");
}

enum UpgradeCase {
    Succeeds,
    Stalls,
    Background,
}

async fn check_phone_relay_upgrade(case: UpgradeCase) {
    let RelayFixture {
        redeemer,
        client,
        quic,
        relay,
        backend,
        fallback,
        server,
        _dir,
        ..
    } = RelayFixture::start(matches!(case, UpgradeCase::Stalls)).await;
    let origin = server.fingerprint().to_hex();
    let route = client.over(&Way::Relay(relay.relay_url.clone()));
    use shaman_pairing::PhonePacketDemand::{Listing, Suspended, Viewing};
    let report = |demand| redeemer.update_phone_demand("desk", &origin, demand);
    report(Suspended);
    redeemer.set_low_data_mode(true);
    report(Viewing);
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(quic.attempts.load(Ordering::Acquire), 0);
    redeemer.set_low_data_mode(false);
    report(Listing);
    report(Listing);
    tokio::time::timeout(Duration::from_millis(500), async {
        while quic.attempts.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("active HTTP/2 fallback should retry packet QUIC");
    assert_eq!(route.peek_standing_kind(), Some(CarrierKind::Http2Relay));
    if matches!(case, UpgradeCase::Background) {
        report(Suspended);
        relay.byte_started.notify_one();
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(route.peek_standing_kind(), Some(CarrierKind::Http2Relay));
    } else if matches!(case, UpgradeCase::Stalls) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        report(Listing);
        report(Viewing);
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(route.peek_standing_kind(), Some(CarrierKind::Http2Relay));
    } else {
        relay.byte_started.notify_one();
        tokio::time::timeout(Duration::from_millis(500), async {
            while route.peek_standing_kind() != Some(CarrierKind::Http3Relay) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("authenticated QUIC must replace byte fallback");
        assert!(route.standing().unwrap().verified_health.is_some());
    }
    assert_eq!(quic.attempts.load(Ordering::Acquire), 1);
    assert_eq!(relay.joins.load(Ordering::Acquire), 1);
    assert!(!fallback.is_closed());
    assert_eq!(backend.requests_received.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn relays_start_independently_at_250ms_when_direct_quic_and_tcp_stall() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let relay_backend = TestH2Server::start(server_id.clone(), Duration::ZERO).await;
    // Direct TCP listener accepts sockets but never speaks TLS (simulates blackhole).
    let blackhole = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let blackhole_addr = blackhole.local_addr().unwrap();
    let _blackhole_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = blackhole.accept().await {
            held.push(sock);
        }
    });

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::BlockUntilCancelledOrTimeout,
    );
    let relay_url = "https://relay.example.test".to_owned();
    let relay = Arc::new(FakeRelayWays {
        byte_started: Notify::new(),
        relay_url: relay_url.clone(),
        target_addr: relay_backend.addr,
        joins: AtomicUsize::new(0),
        join_timestamps: StdMutex::new(Vec::new()),
    });
    let given = GivenRelays::default();
    let _ = given.set(relay.clone());

    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        given,
        Arc::new(UnsupportedWslTransport),
        Duration::from_millis(90),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(30),
        direct_attempt_timeout: Duration::from_secs(2),
        ..DirectDialLimits::default()
    };
    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(blackhole_addr, blackhole_addr.port())],
        relays: vec![relay_url.clone()],
        ..Default::default()
    };
    let start = tokio::time::Instant::now();
    let (_tx, rx) = watch::channel(());
    let win = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer,
        Arc::new(OsHostResolver::default()),
        limits,
        Wanted(rx),
        None,
    )
    .await
    .expect("Relay should win independently after direct head start");
    let elapsed = start.elapsed();

    assert_eq!(win.winner.way, StagedWay::Relay(relay_url));
    assert_eq!(win.winner.carrier.kind(), CarrierKind::Http2Relay);
    assert!(
        elapsed >= Duration::from_millis(80) && elapsed < Duration::from_millis(1000),
        "Relay should start at ~90ms head start without waiting for 2s direct timeout; elapsed={elapsed:?}"
    );
    assert_eq!(relay.joins.load(Ordering::Acquire), 1);
}

// ---------------------------------------------------------------------------
// 3. Shared 4-attempt budget across QUIC + TCP never starves TCP fallback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shared_4_attempt_budget_across_quic_and_tcp_never_starves_tcp_fallback() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let working_tcp = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    // 5 blocked-UDP targets (the 1st has working TCP; targets 2..=5 are blackholed).
    let mut ways = vec![dual_ip_way(working_tcp.addr, 41001)];
    let mut blackholes = Vec::new();
    for i in 0..4u16 {
        let bh = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = bh.local_addr().unwrap();
        blackholes.push(bh);
        ways.push(dual_ip_way(addr, 41002 + i));
    }

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::BlockUntilCancelledOrTimeout,
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    // Stagger (5ms) is deliberately MUCH shorter than quic_tcp_head_start (40ms):
    // without TCP-fallback reservation, 4 blocked QUIC attempts would occupy all 4 permits!
    let limits = DirectDialLimits {
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(5),
        quic_tcp_head_start: Duration::from_millis(40),
        direct_attempt_timeout: Duration::from_secs(2),
        late_upgrade_timeout: Duration::from_millis(100),
        ..DirectDialLimits::default()
    };
    let input = StagedDialInput {
        unproven_direct: ways,
        ..Default::default()
    };
    let start = tokio::time::Instant::now();
    let (_tx, rx) = watch::channel(());
    let win = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer,
        Arc::new(OsHostResolver::default()),
        limits,
        Wanted(rx),
        None,
    )
    .await
    .expect("TCP fallback on target 1 must not be starved");
    let elapsed = start.elapsed();

    assert_eq!(win.winner.carrier.kind(), CarrierKind::Http2Tcp);
    assert!(
        elapsed < Duration::from_millis(500),
        "TCP fallback must succeed promptly without waiting 2s direct_attempt_timeout; elapsed={elapsed:?}"
    );
    assert!(
        quic.peak_in_flight() <= 4,
        "peak concurrent QUIC attempts must respect shared 4-attempt budget: got {}",
        quic.peak_in_flight()
    );
}

// ---------------------------------------------------------------------------
// 4. Immediate winner use, ONE bounded late upgrade, ZERO request duplication
// ---------------------------------------------------------------------------

#[tokio::test]
async fn immediate_tcp_winner_one_bounded_late_upgrade_and_zero_request_duplication() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    // TCP handles requests with a small 60ms delay so an in-flight TCP request
    // overlaps the late QUIC upgrade!
    let server = TestH2Server::start(server_id.clone(), Duration::from_millis(60)).await;

    let quic_gate = Arc::new(Notify::new());
    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::WaitForGate {
            gate: Arc::clone(&quic_gate),
            tag: "quic-upgraded",
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(30),
        direct_attempt_timeout: Duration::from_secs(2),
        late_upgrade_timeout: Duration::from_secs(2),
        allow_late_upgrade: true,
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // First dial: TCP wins after 30ms head start while QUIC is still gated!
    let mut asked = Default::default();
    let (_way1, _key1, carrier1, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP winner returned immediately");
    assert_eq!(carrier1.kind(), CarrierKind::Http2Tcp);

    // Send an in-flight request over TCP immediately; while it is in flight,
    // release the QUIC gate so the single bounded late upgrade promotes!
    let in_flight_req = tokio::spawn(async move {
        let resp = carrier1
            .send(
                Request::post("/v1/action")
                    .body(RequestBody::from("once"))
                    .unwrap(),
            )
            .await
            .unwrap_or_else(|_| panic!("in-flight TCP request must finish where it started"));
        resp.into_body().collect().await.unwrap().to_bytes()
    });

    // Release the single late QUIC upgrade while TCP request is still running.
    tokio::time::sleep(Duration::from_millis(15)).await;
    quic_gate.notify_one();

    // Wait for in-flight TCP request to complete — must finish on TCP with ZERO duplication!
    let body1 = in_flight_req.await.unwrap();
    assert_eq!(&body1[..], b"tcp-ok");
    assert_eq!(
        server.requests_received.load(Ordering::Acquire),
        1,
        "TCP request must be delivered exactly once (no duplication)"
    );

    // Wait briefly for the single bounded late upgrade task to pass /health & install.
    let mut upgraded_carrier = None;
    for _ in 0..40 {
        let mut asked2 = Default::default();
        if let Ok(Some((_, _, c, _))) = client
            .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
            .await
            && c.kind() == CarrierKind::Http3DirectQuic
        {
            upgraded_carrier = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let carrier2 = upgraded_carrier.expect("standing carrier must promote to direct QUIC");
    let resp2 = carrier2
        .send(
            Request::get("/v1/after-upgrade")
                .body(RequestBody::default())
                .unwrap(),
        )
        .await
        .unwrap_or_else(|_| panic!("new request rides upgraded QUIC carrier"));
    let body2 = resp2.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body2[..], b"quic-upgraded");

    // Verify zero request duplication: TCP saw only request 1, QUIC saw only request 2!
    assert_eq!(server.requests_received.load(Ordering::Acquire), 1);
    let carriers = quic.created_carriers();
    assert_eq!(carriers.len(), 1, "at most ONE late QUIC carrier created");
    assert_eq!(carriers[0].1.load(Ordering::Acquire), 1);
}

// ---------------------------------------------------------------------------
// 5. Per-network & per-destination UDP suppression (2 failures, 5 min, active
//    retry, success reset, network reset, working-TCP requirement)
// ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn udp_suppression_table_enforces_2_failures_5min_active_retry_success_and_network_reset() {
    let table = UdpSuppressionTable::default();
    assert_eq!(table.window(), Duration::from_secs(300));
    assert_eq!(table.threshold(), 2);

    let pin = fresh_identity().fingerprint();
    let dest_a = UdpSuppressionKey {
        network_generation: 1,
        server_pin: pin,
        udp_address: SocketAddr::from(([192, 0, 2, 10], 7777)),
    };
    let dest_b = UdpSuppressionKey {
        network_generation: 1,
        server_pin: pin,
        udp_address: SocketAddr::from(([192, 0, 2, 20], 7777)),
    };

    // Initially unsuppressed.
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::TryQuicFirst
    );

    // 1st UDP reachability failure with working TCP does NOT suppress yet.
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    assert_eq!(table.consecutive_failures(dest_a), 1);
    assert!(!table.is_suppressed(dest_a));
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::TryQuicFirst
    );

    // 2nd consecutive failure suppresses dest_a for 5 min, leaving dest_b untouched!
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    assert!(table.is_suppressed(dest_a));
    assert!(!table.is_suppressed(dest_b));
    assert_eq!(
        table.take_dial_plan(dest_b, true),
        UdpSuppressionDecision::TryQuicFirst
    );

    // During 5-min window: 1st active use gets PreferTcpWithOneActiveRetry;
    // subsequent uses in the same interval get PreferTcpOnly!
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::PreferTcpWithOneActiveRetry
    );
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::PreferTcpOnly
    );
    // Active retry failing keeps suppression active without granting a second retry.
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::PreferTcpOnly
    );

    // Still suppressed at 4m59s; expires at 5m00s!
    tokio::time::advance(Duration::from_secs(299)).await;
    assert!(table.is_suppressed(dest_a));
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::PreferTcpOnly
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(!table.is_suppressed(dest_a));
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::TryQuicFirst
    );

    // Suppress again, then verify QUIC success clears suppression immediately!
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    assert!(table.is_suppressed(dest_a));
    table.record_quic_success(dest_a);
    assert!(!table.is_suppressed(dest_a));
    assert_eq!(table.consecutive_failures(dest_a), 0);
    assert_eq!(
        table.take_dial_plan(dest_a, true),
        UdpSuppressionDecision::TryQuicFirst
    );

    // Suppress again, then verify network change resets suppression immediately!
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    table.record_udp_reachability_failure_with_working_tcp(dest_a);
    assert!(table.is_suppressed(dest_a));
    table.on_network_change(2);
    assert!(!table.is_suppressed(dest_a));
    let dest_a_net2 = UdpSuppressionKey {
        network_generation: 2,
        ..dest_a
    };
    assert!(!table.is_suppressed(dest_a_net2));
    assert_eq!(
        table.take_dial_plan(dest_a_net2, true),
        UdpSuppressionDecision::TryQuicFirst
    );
}

#[tokio::test]
async fn live_dialler_triggers_suppression_only_after_two_udp_failures_with_working_tcp_and_resets_on_network_change()
 {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(300), 2));
    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(2),
            error: QuicDialError::udp_reachability("UDP blocked"),
        },
    );
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id.clone())),
        RedeemerTimings {
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            ..RedeemerTimings::default()
        },
    )
    .unwrap()
    .with_direct_quic_dialer(quic.clone())
    .with_udp_suppression(Arc::clone(&suppression));

    let udp_addr = server.addr;
    let key_net0 = UdpSuppressionKey {
        network_generation: redeemer.network_generation(),
        server_pin: server_id.fingerprint(),
        udp_address: udp_addr,
    };

    let run_dial = |direct_quic: DirectQuicConfig, way_addr: SocketAddr| {
        let server_pin = server_id.fingerprint();
        let client_id = client_id.clone();
        async move {
            let dialer = base_dialer(
                server_pin,
                direct_quic,
                DirectProxies::given("", ""),
                GivenRelays::default(),
                Arc::new(UnsupportedWslTransport),
                Duration::from_secs(5),
            );
            let tls = PinnedTls::new(server_pin, &client_id, None).unwrap();
            let input = StagedDialInput {
                unproven_direct: vec![dual_ip_way(way_addr, way_addr.port())],
                ..Default::default()
            };
            let limits = DirectDialLimits {
                quic_tcp_head_start: Duration::from_millis(80),
                direct_attempt_timeout: Duration::from_millis(200),
                allow_late_upgrade: false,
                ..DirectDialLimits::default()
            };
            let (_tx, rx) = watch::channel(());
            let res = dial_staged_input_with_upgrade(
                input,
                tls,
                dialer.clone(),
                Arc::new(OsHostResolver::default()),
                limits,
                Wanted(rx),
                None,
            )
            .await;
            if let Ok(ref ok) = res {
                for key in &ok.failed_udp_keys_for_winner {
                    dialer
                        .direct_quic
                        .suppression
                        .record_udp_reachability_failure_with_working_tcp(*key);
                }
            }
            res
        }
    };

    let make_quic_cfg = |net_gen: u64| {
        DirectQuicConfig::shared(
            Arc::new(StdMutex::new(Some(
                quic.clone() as Arc<dyn DirectQuicDialer>
            ))),
            Arc::clone(&suppression),
            Arc::new(std::sync::atomic::AtomicU64::new(net_gen)),
        )
    };

    // First: 2 UDP failures when TCP ALSO fails (unreachable port) MUST NOT suppress!
    let dead_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);
    let dead_key = UdpSuppressionKey {
        network_generation: 0,
        server_pin: server_id.fingerprint(),
        udp_address: dead_addr,
    };
    assert!(run_dial(make_quic_cfg(0), dead_addr).await.is_err());
    assert!(run_dial(make_quic_cfg(0), dead_addr).await.is_err());
    assert_eq!(suppression.consecutive_failures(dead_key), 0);
    assert!(!suppression.is_suppressed(dead_key));

    let calls_before = quic.calls();
    // Dial 1 & Dial 2 against working TCP -> 2 consecutive UDP failures -> suppressed!
    assert!(run_dial(make_quic_cfg(0), server.addr).await.is_ok());
    assert_eq!(suppression.consecutive_failures(key_net0), 1);
    assert!(!suppression.is_suppressed(key_net0));

    assert!(run_dial(make_quic_cfg(0), server.addr).await.is_ok());
    assert!(suppression.is_suppressed(key_net0));
    assert_eq!(quic.calls() - calls_before, 2);

    // Dial 3 during suppression -> TCP wins immediately AND spends the 1 active QUIC retry!
    assert!(run_dial(make_quic_cfg(0), server.addr).await.is_ok());
    // Wait briefly so the parallel active retry registers its call if spawned.
    tokio::time::sleep(Duration::from_millis(10)).await;
    let calls_after_active_retry = quic.calls();
    assert!(calls_after_active_retry <= calls_before + 3);

    // Dial 4 & Dial 5 during same suppression interval -> ZERO additional QUIC attempts!
    assert!(run_dial(make_quic_cfg(0), server.addr).await.is_ok());
    assert!(run_dial(make_quic_cfg(0), server.addr).await.is_ok());
    assert_eq!(
        quic.calls(),
        calls_after_active_retry,
        "suppressed dials after active retry must make zero QUIC attempts"
    );

    // Network change resets suppression immediately!
    let net1 = redeemer.note_network_change();
    assert!(!suppression.is_suppressed(key_net0));
    quic.set_default(QuicBehavior::SucceedAfter {
        delay: Duration::from_millis(2),
        tag: "quic-after-net-reset",
    });
    let after_reset = run_dial(make_quic_cfg(net1), server.addr)
        .await
        .expect("QUIC succeeds immediately after network reset");
    assert_eq!(
        after_reset.winner.carrier.kind(),
        CarrierKind::Http3DirectQuic
    );
}

// ---------------------------------------------------------------------------
// 6. Never count auth, overload, cancellation, lost race, policy, slow signing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn never_counts_auth_overload_cancellation_lost_race_policy_or_slow_signing_as_udp_failure() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;
    let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(300), 2));

    let excluded_errors = [
        QuicDialError::authentication(
            AttemptFailure::WrongPin {
                expected: server_id.fingerprint(),
                actual: fresh_identity().fingerprint(),
            },
            "wrong pin",
        ),
        QuicDialError::authentication(AttemptFailure::FailedProof, "failed proof"),
        QuicDialError::overload("admission full"),
        QuicDialError::slow_signing("hardware signer busy"),
        QuicDialError::policy("local policy denied"),
        QuicDialError::cancelled("lost race"),
    ];

    let key = UdpSuppressionKey {
        network_generation: 0,
        server_pin: server_id.fingerprint(),
        udp_address: server.addr,
    };

    for error in excluded_errors {
        let quic = ScriptedQuicHarness::new(
            server_id.clone(),
            QuicBehavior::FailAfter {
                delay: Duration::from_millis(2),
                error,
            },
        );
        let cfg = DirectQuicConfig::shared(
            Arc::new(StdMutex::new(Some(quic as Arc<dyn DirectQuicDialer>))),
            Arc::clone(&suppression),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
        );
        let dialer = base_dialer(
            server_id.fingerprint(),
            cfg,
            DirectProxies::given("", ""),
            GivenRelays::default(),
            Arc::new(UnsupportedWslTransport),
            Duration::from_secs(5),
        );
        let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
        let input = StagedDialInput {
            unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
            ..Default::default()
        };
        let limits = DirectDialLimits {
            quic_tcp_head_start: Duration::from_millis(100),
            allow_late_upgrade: false,
            ..DirectDialLimits::default()
        };
        // Repeat twice per error class — TCP succeeds every time, yet suppression MUST stay 0!
        for _ in 0..2 {
            let (_tx, rx) = watch::channel(());
            let res = dial_staged_input_with_upgrade(
                input.clone(),
                tls.clone(),
                dialer.clone(),
                Arc::new(OsHostResolver::default()),
                limits,
                Wanted(rx),
                None,
            )
            .await
            .expect("TCP fallback succeeds despite QUIC attempt failure");
            assert_eq!(res.winner.carrier.kind(), CarrierKind::Http2Tcp);
            assert!(
                res.failed_udp_keys_for_winner.is_empty(),
                "non-reachability QUIC failure must never enter failed_udp_keys_for_winner"
            );
        }
        assert_eq!(suppression.consecutive_failures(key), 0);
        assert!(!suppression.is_suppressed(key));
    }

    // Also verify lost race (QUIC cancelled when TCP wins with allow_late_upgrade=false)
    // NEVER increments UDP failure count!
    let quic_slow = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::SucceedAfter {
            delay: Duration::from_secs(2),
            tag: "too-slow",
        },
    );
    let cfg = DirectQuicConfig::shared(
        Arc::new(StdMutex::new(Some(
            quic_slow.clone() as Arc<dyn DirectQuicDialer>
        ))),
        Arc::clone(&suppression),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        cfg,
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(10),
        allow_late_upgrade: false,
        ..DirectDialLimits::default()
    };
    for _ in 0..3 {
        let (_tx, rx) = watch::channel(());
        let res = dial_staged_input_with_upgrade(
            input.clone(),
            tls.clone(),
            dialer.clone(),
            Arc::new(OsHostResolver::default()),
            limits,
            Wanted(rx),
            None,
        )
        .await
        .expect("TCP wins lost race");
        assert!(res.failed_udp_keys_for_winner.is_empty());
    }
    assert_eq!(suppression.consecutive_failures(key), 0);
    assert!(!suppression.is_suppressed(key));
}

// ---------------------------------------------------------------------------
// 7. Proxy restrictions prevent QUIC bypass; NO_PROXY exempts QUIC
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proxy_restrictions_block_quic_bypass_and_no_proxy_allows_quic() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    // Case A: Unsupported SOCKS5 proxy intercepts target -> QUIC MUST NOT bypass it!
    let quic_blocked_by_proxy = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::SucceedAfter {
            delay: Duration::ZERO,
            tag: "must-not-bypass",
        },
    );
    let dialer_socks = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic_blocked_by_proxy.clone()),
        DirectProxies::given("socks5://127.0.0.1:9", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
        ..Default::default()
    };
    let (_tx, rx) = watch::channel(());
    let res = dial_staged_input_with_upgrade(
        input.clone(),
        tls.clone(),
        dialer_socks,
        Arc::new(OsHostResolver::default()),
        DirectDialLimits::default(),
        Wanted(rx),
        None,
    )
    .await;
    assert!(res.is_err(), "SOCKS5 proxy refusal must not be bypassed");
    assert_eq!(
        quic_blocked_by_proxy.calls(),
        0,
        "QUIC must NEVER be attempted when a proxy intercepts the destination"
    );

    // Case B: NO_PROXY exempts 127.0.0.1 -> QUIC IS permitted and wins!
    let quic_exempt = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::SucceedAfter {
            delay: Duration::from_millis(2),
            tag: "quic-no-proxy",
        },
    );
    let dialer_exempt = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic_exempt.clone()),
        DirectProxies::given("http://127.0.0.1:9", "127.0.0.1"),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let (_tx, rx) = watch::channel(());
    let win = dial_staged_input_with_upgrade(
        input,
        tls,
        dialer_exempt,
        Arc::new(OsHostResolver::default()),
        DirectDialLimits::default(),
        Wanted(rx),
        None,
    )
    .await
    .expect("NO_PROXY exemption allows QUIC");
    assert_eq!(win.winner.carrier.kind(), CarrierKind::Http3DirectQuic);
    assert_eq!(quic_exempt.calls(), 1);
}

// ---------------------------------------------------------------------------
// 8. Route cuts cancel active QUIC carrier and in-flight bounded late upgrade
// ---------------------------------------------------------------------------

#[tokio::test]
async fn route_cuts_cancel_active_quic_and_in_flight_late_upgrade() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic_gate = Arc::new(Notify::new());
    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::WaitForGate {
            gate: Arc::clone(&quic_gate),
            tag: "quic-gated",
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(server.addr, server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(20),
        direct_attempt_timeout: Duration::from_secs(2),
        late_upgrade_timeout: Duration::from_secs(2),
        allow_late_upgrade: true,
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    let mut asked = Default::default();
    let (_way, _key, carrier, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP wins while QUIC late upgrade is pending");
    assert_eq!(carrier.kind(), CarrierKind::Http2Tcp);

    // Cut direct routes (e.g. listener Closed or network change) BEFORE QUIC finishes!
    client.cancel_direct_retry(true);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        quic.cancelled() >= 1,
        "route cut must immediately cancel in-flight bounded late QUIC upgrade"
    );

    // Verify give_up on a standing QUIC carrier cuts it immediately!
    let (mock_carrier, give_up_flag, _) = MockQuicCarrier::new("active-quic");
    let custom = shaman_pairing::Carrier::from_custom(
        mock_carrier,
        AuthenticatedServerConnection::from_verified_identity(
            server_id.identity().clone(),
            &server_id.fingerprint(),
        )
        .unwrap(),
    );
    assert!(!custom.is_closed());
    custom.give_up();
    assert!(give_up_flag.load(Ordering::Acquire));
    assert!(custom.is_closed());

    // Silence unused imports for hostname/ip/pin tests.
    let _ = (
        DirectHostname::parse("example.test").unwrap(),
        DirectHostnameEndpoint {
            host: DirectHostname::parse("example.test").unwrap(),
            ports: DirectPorts::from_tcp(7777).unwrap(),
            provenance: HostnameProvenance::Persistent,
            follows_listener: true,
        },
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        Pin::new(&0u8),
    );
}

// ---------------------------------------------------------------------------
// 9. Standing HTTP/3 carriers close on give_up_all_standing and failed checks
// ---------------------------------------------------------------------------

struct HangingQuicCarrier {
    closed: AtomicBool,
    give_up_called: Arc<AtomicBool>,
}

impl HangingQuicCarrier {
    fn new() -> (Arc<Self>, Arc<AtomicBool>) {
        let give_up = Arc::new(AtomicBool::new(false));
        (
            Arc::new(Self {
                closed: AtomicBool::new(false),
                give_up_called: Arc::clone(&give_up),
            }),
            give_up,
        )
    }
}

impl CustomCarrier for HangingQuicCarrier {
    fn send(
        &self,
        _request: Request<RequestBody>,
    ) -> BoxFuture<'static, Result<Response<BoxAnswerBody>, CustomUnanswered>> {
        Box::pin(std::future::pending())
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn give_up(&self) {
        self.closed.store(true, Ordering::Release);
        self.give_up_called.store(true, Ordering::Release);
    }

    fn kind(&self) -> CarrierKind {
        CarrierKind::Http3DirectQuic
    }
}

#[tokio::test]
async fn give_up_all_standing_and_failed_liveness_checks_close_standing_http3_carriers() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::default(),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let client = Arc::new(PairingHttpClient::asking_over(tls, dialer));

    let make_custom = |inner: Arc<dyn CustomCarrier>| {
        shaman_pairing::Carrier::from_custom(
            inner,
            AuthenticatedServerConnection::from_verified_identity(
                server_id.identity().clone(),
                &server_id.fingerprint(),
            )
            .unwrap(),
        )
    };

    // 1. Standing direct-IP HTTP/3 carrier closes immediately on `give_up_all_standing()`.
    let direct_addr: SocketAddr = "127.0.0.1:7443".parse().unwrap();
    let direct_way = Way::Direct(direct_addr);
    let (ip_mock, ip_give_up, _) = MockQuicCarrier::new("standing-ip");
    let ip_carrier = make_custom(ip_mock);
    client
        .over(&direct_way)
        .install_standing_replacing(ip_carrier.clone());
    assert!(!ip_carrier.is_closed());
    client.give_up_all_standing();
    assert!(
        ip_give_up.load(Ordering::Acquire),
        "give_up_all_standing must invoke give_up() on standing direct-IP HTTP/3 carrier"
    );
    assert!(ip_carrier.is_closed());
    assert!(client.over(&direct_way).standing().is_none());

    // 2. Failed liveness check on SharedConnection closes custom HTTP/3 carrier.
    let (hang_ip, hang_ip_give_up) = HangingQuicCarrier::new();
    let hang_ip_carrier = make_custom(hang_ip);
    client
        .over(&direct_way)
        .install_standing_replacing(hang_ip_carrier.clone());
    let _ = client
        .over(&direct_way)
        .check(
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap(),
            Duration::from_millis(15),
        )
        .await;
    assert!(
        hang_ip_give_up.load(Ordering::Acquire),
        "SharedConnection::check timeout must close custom HTTP/3 carrier"
    );
    assert!(hang_ip_carrier.is_closed());
    assert!(client.over(&direct_way).standing().is_none());

    // 3. Failed liveness check on standing hostname HTTP/3 carrier closes it.
    let (hang_host, hang_host_give_up) = HangingQuicCarrier::new();
    let hang_host_carrier = make_custom(hang_host);
    let host_key = shaman_pairing::HostnameKey {
        canonical_ascii: "peer.example".to_owned(),
        ports: DirectPorts::from_dual(7443, 7443).unwrap(),
    };
    *client.standing_direct_hostname.lock().unwrap() =
        Some((host_key, direct_addr, hang_host_carrier.clone()));
    let _ = client
        .check_standing_hostname(
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap(),
            Duration::from_millis(15),
        )
        .await;
    assert!(
        hang_host_give_up.load(Ordering::Acquire),
        "check_standing_hostname timeout must close custom HTTP/3 carrier"
    );
    assert!(hang_host_carrier.is_closed());
    assert!(client.standing_hostname_direct_with_key().is_none());

    // 4. Failed liveness check on standing LAN HTTP/3 carrier closes it.
    let (hang_lan, hang_lan_give_up) = HangingQuicCarrier::new();
    let hang_lan_carrier = make_custom(hang_lan);
    let lan_key = shaman_pairing::DiscoveryCandidateKey::new(
        1,
        direct_addr.ip(),
        DirectPorts::from_dual(7443, 7443).unwrap(),
    );
    client.install_standing_lan(lan_key, hang_lan_carrier.clone());
    let _ = client
        .check_standing_lan(
            Request::get("/health")
                .body(RequestBody::default())
                .unwrap(),
            Duration::from_millis(15),
        )
        .await;
    assert!(
        hang_lan_give_up.load(Ordering::Acquire),
        "check_standing_lan timeout must close custom HTTP/3 carrier"
    );
    assert!(hang_lan_carrier.is_closed());
    assert!(client.standing_lan_direct().is_none());
}

// ---------------------------------------------------------------------------
// 10. Cross-IP late QUIC upgrade: no false suppression on unproven IP, and
//     retiring superseded TCP carrier on cross-IP / hostname cutover
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_ip_late_quic_upgrade_does_not_suppress_unproven_ip_on_failure_and_retires_tcp_on_success()
 {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    // IP A (127.0.0.1): real working TCP server (no UDP advertised).
    let tcp_server_a = TestH2Server::start(server_id.clone(), Duration::from_millis(25)).await;
    // IP B (127.0.0.2): distinct IP whose TCP is never proven working; QUIC is advertised on UDP.
    let ip_b_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), 44444);
    let ip_b_udp = SocketAddr::new(ip_b_addr.ip(), 44445);

    // Part A: Cross-IP late QUIC upgrade on IP B fails with UdpReachability after TCP wins on IP A
    // -> IP B MUST NOT receive any UDP suppression failure because TCP was only proven on IP A!
    {
        let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(300), 1));
        let quic = ScriptedQuicHarness::new(
            server_id.clone(),
            QuicBehavior::FailAfter {
                delay: Duration::from_millis(60),
                error: QuicDialError::udp_reachability("UDP didn't answer on IP B"),
            },
        );
        let direct_quic = DirectQuicConfig::shared(
            Arc::new(StdMutex::new(Some(quic.clone()))),
            Arc::clone(&suppression),
            Arc::new(AtomicU64::new(0)),
        );
        let dialer = base_dialer(
            server_id.fingerprint(),
            direct_quic,
            DirectProxies::given("", ""),
            GivenRelays::default(),
            Arc::new(UnsupportedWslTransport),
            Duration::from_secs(5),
        );
        let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
        let mut client = PairingHttpClient::asking_over(tls, dialer);
        client.health_protocol = Some(PairingProtocol::CURRENT);
        let client = Arc::new(client);

        let ip_a_tcp_only = StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                tcp_server_a.addr,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        );
        let ip_b_dual = dual_ip_way(ip_b_addr, ip_b_udp.port());
        // Put IP B first so IP B's QUIC starts at t=0, and IP A's TCP starts after 5ms stagger and wins!
        let input = StagedDialInput {
            unproven_direct: vec![ip_b_dual, ip_a_tcp_only],
            ..Default::default()
        };
        let limits = DirectDialLimits {
            address_attempt_stagger: Duration::from_millis(5),
            quic_tcp_head_start: Duration::from_millis(200),
            direct_attempt_timeout: Duration::from_secs(2),
            late_upgrade_timeout: Duration::from_millis(200),
            allow_late_upgrade: true,
            ..DirectDialLimits::default()
        };
        let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());
        let mut asked = Default::default();
        let (_way, _key, carrier, _) = client
            .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
            .await
            .unwrap()
            .expect("TCP on IP A wins while IP B QUIC is still in flight");
        assert_eq!(carrier.kind(), CarrierKind::Http2Tcp);

        // Wait for IP B's detached late QUIC upgrade to fail with UdpReachability.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let key_b = UdpSuppressionKey {
            network_generation: 0,
            server_pin: server_id.fingerprint(),
            udp_address: ip_b_udp,
        };
        assert_eq!(
            suppression.consecutive_failures(key_b),
            0,
            "cross-IP late QUIC failure on IP B must NOT record suppression when TCP only worked on IP A"
        );
        assert!(!suppression.is_suppressed(key_b));
    }

    // Part B: Cross-IP late QUIC upgrade on IP B SUCCEEDS after TCP won on IP A
    // -> in-flight TCP request on IP A finishes with zero duplication AND subsequent
    //    `carrier_staged` immediately uses the upgraded HTTP/3 carrier on IP B!
    {
        let quic_gate = Arc::new(Notify::new());
        let quic = ScriptedQuicHarness::new(
            server_id.clone(),
            QuicBehavior::BlockUntilCancelledOrTimeout,
        );
        quic.set_for_addr(
            ip_b_udp,
            QuicBehavior::WaitForGate {
                gate: Arc::clone(&quic_gate),
                tag: "quic-ip-b",
            },
        );
        let dialer = base_dialer(
            server_id.fingerprint(),
            DirectQuicConfig::with_dialer(quic.clone()),
            DirectProxies::given("", ""),
            GivenRelays::default(),
            Arc::new(UnsupportedWslTransport),
            Duration::from_secs(5),
        );
        let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
        let mut client = PairingHttpClient::asking_over(tls, dialer);
        client.health_protocol = Some(PairingProtocol::CURRENT);
        let client = Arc::new(client);

        let ip_a_tcp_only = StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                tcp_server_a.addr,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        );
        let ip_b_dual = dual_ip_way(ip_b_addr, ip_b_udp.port());
        let input = StagedDialInput {
            unproven_direct: vec![ip_b_dual, ip_a_tcp_only],
            ..Default::default()
        };
        let limits = DirectDialLimits {
            address_attempt_stagger: Duration::from_millis(5),
            quic_tcp_head_start: Duration::from_millis(200),
            direct_attempt_timeout: Duration::from_secs(2),
            late_upgrade_timeout: Duration::from_secs(2),
            allow_late_upgrade: true,
            ..DirectDialLimits::default()
        };
        let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

        let mut asked = Default::default();
        let (way1, _key1, carrier1, _) = client
            .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
            .await
            .unwrap()
            .expect("TCP on IP A wins first");
        assert_eq!(way1, Way::Direct(tcp_server_a.addr));
        assert_eq!(carrier1.kind(), CarrierKind::Http2Tcp);

        let before_reqs = tcp_server_a.requests_received.load(Ordering::Acquire);
        let in_flight = tokio::spawn(async move {
            let resp = carrier1
                .send(
                    Request::post("/v1/in-flight")
                        .body(RequestBody::from("once"))
                        .unwrap(),
                )
                .await
                .unwrap_or_else(|_| panic!("in-flight TCP on IP A must finish cleanly"));
            resp.into_body().collect().await.unwrap().to_bytes()
        });

        // Unblock IP B's late QUIC upgrade while IP A's TCP request is in flight!
        tokio::time::sleep(Duration::from_millis(5)).await;
        quic_gate.notify_one();

        let body1 = in_flight.await.unwrap();
        assert_eq!(&body1[..], b"tcp-ok");
        assert_eq!(
            tcp_server_a.requests_received.load(Ordering::Acquire),
            before_reqs + 1,
            "in-flight TCP request must complete exactly once on IP A"
        );

        // Wait for IP B's late QUIC upgrade to promote and retire IP A's standing TCP!
        let mut promoted = None;
        for _ in 0..40 {
            let mut asked2 = Default::default();
            if let Ok(Some((way2, _, c2, _))) = client
                .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
                .await
                && c2.kind() == CarrierKind::Http3DirectQuic
            {
                promoted = Some((way2, c2));
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (way2, carrier2) =
            promoted.expect("carrier_staged must cut over from IP A TCP to IP B HTTP/3");
        assert_eq!(way2, Way::Direct(ip_b_addr));
        assert!(
            client
                .over(&Way::Direct(tcp_server_a.addr))
                .standing()
                .is_none(),
            "superseded TCP standing carrier on IP A must be retired on cross-IP QUIC upgrade"
        );
        let resp2 = carrier2
            .send(
                Request::get("/v1/after-cross-ip-upgrade")
                    .body(RequestBody::default())
                    .unwrap(),
            )
            .await
            .unwrap_or_else(|_| panic!("new request must ride upgraded IP B HTTP/3 carrier"));
        let body2 = resp2.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body2[..], b"quic-ip-b");
    }
}

#[tokio::test]
async fn standing_direct_tcp_upgrades_to_quic_in_background_after_backoff() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(1),
            error: QuicDialError::udp_reachability("initial udp blocked"),
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(50),
        direct_attempt_timeout: Duration::from_secs(2),
        quic_upgrade_backoff: [
            Duration::from_millis(25),
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(200),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // 1. Initial dial: QUIC fails fast, TCP wins and becomes standing.
    let mut asked = Default::default();
    let (way1, _, carrier1, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP must win initial dial");
    assert_eq!(way1, Way::Direct(tcp_server.addr));
    assert_eq!(carrier1.kind(), CarrierKind::Http2Tcp);
    assert_eq!(quic.calls(), 1);

    // 2. UDP recovers (e.g., firewall opened). Before backoff elapses, a
    //    request reuses standing TCP without triggering a QUIC dial yet.
    *quic.inner.default_behavior.lock().unwrap() = QuicBehavior::SucceedAfter {
        delay: Duration::from_millis(5),
        tag: "quic-upgraded",
    };
    let mut asked2 = Default::default();
    let (_, _, carrier2, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
        .await
        .unwrap()
        .expect("standing TCP must answer immediately");
    assert_eq!(carrier2.kind(), CarrierKind::Http2Tcp);
    assert_eq!(
        quic.calls(),
        1,
        "background QUIC upgrade must wait for initial backoff"
    );

    // 3. After backoff elapses, the background QUIC upgrade promotes the
    //    standing carrier to HTTP/3 (with no request latency penalty).
    tokio::time::sleep(Duration::from_millis(30)).await;

    let mut promoted = None;
    for _ in 0..40 {
        let mut asked_check = Default::default();
        if let Ok(Some((_, _, c, _))) = client
            .carrier_staged(&input, &resolver, limits, &mut asked_check, true, None)
            .await
            && c.kind() == CarrierKind::Http3DirectQuic
        {
            promoted = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let upgraded = promoted.expect("standing direct TCP must upgrade to direct QUIC");
    let resp = upgraded
        .send(
            Request::get("/v1/after-bg-quic-upgrade")
                .body(RequestBody::default())
                .unwrap(),
        )
        .await
        .unwrap_or_else(|_| panic!("upgraded HTTP/3 carrier must answer"));
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"quic-upgraded");
}

#[tokio::test]
async fn standing_direct_tcp_background_quic_upgrade_backs_off_and_resets_on_network_change() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    // Use Overload (non-UDP-reachability) so UDP suppression doesn't mask
    // exponential backoff timing on repeated failures.
    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(1),
            error: QuicDialError::overload("temporarily busy"),
        },
    );
    let network_gen = Arc::new(AtomicU64::new(1));
    let quic_cfg = DirectQuicConfig::shared(
        Arc::new(StdMutex::new(Some(quic.clone()))),
        Arc::new(UdpSuppressionTable::default()),
        Arc::clone(&network_gen),
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        quic_cfg,
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(50),
        direct_attempt_timeout: Duration::from_secs(2),
        quic_upgrade_backoff: [
            Duration::from_millis(20),
            Duration::from_millis(80),
            Duration::from_millis(400),
            Duration::from_millis(800),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // 1. Initial dial lands on direct TCP (QUIC call #1).
    let mut asked = Default::default();
    let (_, _, c1, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP wins initial dial");
    assert_eq!(c1.kind(), CarrierKind::Http2Tcp);
    assert_eq!(quic.calls(), 1);

    // 2. Wait backoff[0] (20ms) -> triggers background retry #1 (QUIC call #2),
    //    which fails and arms backoff[1] (80ms).
    tokio::time::sleep(Duration::from_millis(25)).await;
    let mut asked2 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
        .await
        .unwrap();
    for _ in 0..20 {
        if quic.calls() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        quic.calls(),
        2,
        "first background retry must fire after backoff[0]"
    );

    // 3. Before backoff[1] (80ms) elapses, another request must NOT fire retry #2.
    tokio::time::sleep(Duration::from_millis(25)).await;
    let mut asked3 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked3, true, None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        quic.calls(),
        2,
        "second background retry must wait for backoff[1] (exponential backoff)"
    );

    // 4. After backoff[1] elapses, retry #2 fires (QUIC call #3) and arms backoff[2] (400ms).
    tokio::time::sleep(Duration::from_millis(65)).await;
    let mut asked4 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked4, true, None)
        .await
        .unwrap();
    for _ in 0..20 {
        if quic.calls() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        quic.calls(),
        3,
        "second background retry must fire after backoff[1]"
    );

    // 5. Network changes while in backoff[2] (400ms): QUIC now succeeds and
    //    network generation bump resets backoff immediately!
    *quic.inner.default_behavior.lock().unwrap() = QuicBehavior::SucceedAfter {
        delay: Duration::from_millis(5),
        tag: "quic-after-net-change",
    };
    network_gen.store(2, Ordering::Release);
    let mut asked5 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked5, true, None)
        .await
        .unwrap();

    let mut promoted = None;
    for _ in 0..30 {
        let mut asked_check = Default::default();
        if let Ok(Some((_, _, c, _))) = client
            .carrier_staged(&input, &resolver, limits, &mut asked_check, true, None)
            .await
            && c.kind() == CarrierKind::Http3DirectQuic
        {
            promoted = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        promoted.is_some(),
        "network change must reset backoff and upgrade standing direct TCP to QUIC immediately"
    );
}

#[tokio::test]
async fn standing_direct_tcp_background_quic_upgrade_respects_speculative_upgrades_and_udp_suppression()
 {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(1),
            error: QuicDialError::udp_reachability("udp blocked"),
        },
    );
    let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(60), 2));
    let quic_cfg = DirectQuicConfig::shared(
        Arc::new(StdMutex::new(Some(quic.clone()))),
        Arc::clone(&suppression),
        Arc::new(AtomicU64::new(1)),
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        quic_cfg,
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(50),
        direct_attempt_timeout: Duration::from_secs(2),
        allow_suppressed_active_retry: false,
        quic_upgrade_backoff: [
            Duration::from_millis(15),
            Duration::from_millis(15),
            Duration::from_millis(15),
            Duration::from_millis(15),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // 1. Initial dial: 1st UDP failure recorded with working TCP.
    let mut asked = Default::default();
    let (_, _, c1, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP wins initial dial");
    assert_eq!(c1.kind(), CarrierKind::Http2Tcp);
    assert_eq!(quic.calls(), 1);

    // 2. When speculative upgrades are disabled (e.g., Low Data Mode), no
    //    background QUIC upgrade fires even after backoff elapses.
    client.low_data_mode.store(true, Ordering::Release);
    tokio::time::sleep(Duration::from_millis(25)).await;
    let mut asked2 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(
        quic.calls(),
        1,
        "low-data-mode client must not launch speculative QUIC upgrade"
    );

    // 3. Re-enable speculative upgrades: 1st background retry fails with
    //    UdpReachability (2nd consecutive failure -> triggers UDP suppression).
    client.low_data_mode.store(false, Ordering::Release);
    let mut asked3 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked3, true, None)
        .await
        .unwrap();
    for _ in 0..20 {
        if quic.calls() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(quic.calls(), 2);

    // 4. Wait for backoff to elapse again: because UDP is now suppressed
    //    (PreferTcpOnly with allow_suppressed_active_retry = false), the
    //    background retry must NOT dial QUIC again.
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mut asked4 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked4, true, None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        quic.calls(),
        2,
        "suppressed UDP destination must not be dialed by background QUIC retry"
    );
}

#[tokio::test]
async fn standing_direct_tcp_background_quic_upgrade_cancels_cleanly_and_waits_for_late_upgrade() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let gate = Arc::new(Notify::new());
    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::WaitForGate {
            gate: Arc::clone(&gate),
            tag: "quic-gated",
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(20),
        direct_attempt_timeout: Duration::from_secs(2),
        late_upgrade_timeout: Duration::from_secs(2),
        allow_late_upgrade: true,
        quic_upgrade_backoff: [
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(40),
            Duration::from_millis(80),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // 1. Initial dial: TCP wins while QUIC is gated in PendingLateUpgrade.
    let mut asked = Default::default();
    let (_, _, c1, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP wins while QUIC is gated");
    assert_eq!(c1.kind(), CarrierKind::Http2Tcp);
    assert_eq!(quic.calls(), 1);

    // 2. Even after backoff[0] (10ms) elapses, while PendingLateUpgrade is
    //    still in flight, carrier_staged must NOT launch a second QUIC attempt.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut asked2 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        quic.calls(),
        1,
        "must not overlap a background QUIC upgrade while PendingLateUpgrade is in flight"
    );

    // 3. Cancel the late upgrade via cancel_direct_retry, then trigger a
    //    background QUIC upgrade and cancel it mid-flight -> stale carrier must
    //    never be installed.
    client.cancel_direct_retry(false);
    // Give the cancelled late-upgrade task a moment to clear its in-flight flag.
    tokio::time::sleep(Duration::from_millis(15)).await;

    let mut asked3 = Default::default();
    let _ = client
        .carrier_staged(&input, &resolver, limits, &mut asked3, true, None)
        .await
        .unwrap();
    for _ in 0..20 {
        if quic.calls() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        quic.calls(),
        2,
        "background QUIC upgrade must start after cancel_direct_retry"
    );

    client.cancel_direct_retry(false);
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_millis(25)).await;

    // Standing carrier must still be direct TCP (cancelled QUIC upgrade must not install).
    assert_eq!(
        client
            .over(&Way::Direct(tcp_server.addr))
            .standing()
            .expect("standing TCP must remain")
            .kind(),
        CarrierKind::Http2Tcp,
        "cancelled background QUIC upgrade must not replace standing TCP"
    );
}

#[tokio::test]
async fn standing_direct_tcp_upgrades_to_quic_on_timer_without_new_requests() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(1),
            error: QuicDialError::udp_reachability("initial udp blocked"),
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(50),
        direct_attempt_timeout: Duration::from_secs(2),
        quic_upgrade_backoff: [
            Duration::from_millis(25),
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(200),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // 1. Initial dial lands on direct TCP (e.g., an SSE stream opens once).
    let mut asked = Default::default();
    let (_, _, c1, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked, true, None)
        .await
        .unwrap()
        .expect("TCP wins initial dial");
    assert_eq!(c1.kind(), CarrierKind::Http2Tcp);
    assert_eq!(quic.calls(), 1);

    // 2. UDP recovers. Make ZERO further carrier_staged calls; the background
    //    timer must wake after backoff[0] and promote the standing carrier.
    *quic.inner.default_behavior.lock().unwrap() = QuicBehavior::SucceedAfter {
        delay: Duration::from_millis(5),
        tag: "quic-timer-upgraded",
    };

    let mut promoted = false;
    for _ in 0..40 {
        if client
            .over(&Way::Direct(tcp_server.addr))
            .standing()
            .is_some_and(|c| c.kind() == CarrierKind::Http3DirectQuic)
        {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        promoted,
        "background timer must upgrade standing direct TCP to direct QUIC without new requests"
    );
}

#[tokio::test]
async fn standing_direct_tcp_timer_refreshes_stale_promotion_hook_and_retries() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(1),
            error: QuicDialError::udp_reachability("initial udp blocked"),
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(50),
        direct_attempt_timeout: Duration::from_secs(2),
        quic_upgrade_backoff: [
            Duration::from_millis(20),
            Duration::from_millis(30),
            Duration::from_millis(60),
            Duration::from_millis(120),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // 1. Initial dial lands on direct TCP with a stale/rejecting hook.
    let stale_rejections = Arc::new(AtomicUsize::new(0));
    let stale_counter = Arc::clone(&stale_rejections);
    let stale_hook: shaman_pairing::ConnectionUpgradedHook = Arc::new(move |_client, winner| {
        stale_counter.fetch_add(1, Ordering::AcqRel);
        winner.carrier.give_up();
        None
    });
    let mut asked = Default::default();
    let (_, _, c1, _) = client
        .carrier_staged(
            &input,
            &resolver,
            limits,
            &mut asked,
            true,
            Some(&stale_hook),
        )
        .await
        .unwrap()
        .expect("TCP wins initial dial");
    assert_eq!(c1.kind(), CarrierKind::Http2Tcp);

    // 2. UDP recovers; first timer probe hits the stale hook and is rejected.
    *quic.inner.default_behavior.lock().unwrap() = QuicBehavior::SucceedAfter {
        delay: Duration::from_millis(5),
        tag: "quic-after-hook-refresh",
    };
    for _ in 0..30 {
        if stale_rejections.load(Ordering::Acquire) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        stale_rejections.load(Ordering::Acquire),
        1,
        "stale promotion hook must reject first winner"
    );
    assert_eq!(
        client
            .over(&Way::Direct(tcp_server.addr))
            .standing()
            .expect("standing TCP remains after stale rejection")
            .kind(),
        CarrierKind::Http2Tcp
    );

    // 3. Refresh the promotion hook via a subsequent carrier_staged call; the
    //    still-running timer must pick up the fresh hook and promote to QUIC!
    let fresh_hook: shaman_pairing::ConnectionUpgradedHook = Arc::new(|client, winner| {
        let (_, direct_key, _) = client.install_upgraded_direct_winner(winner);
        Some(direct_key)
    });
    let mut asked2 = Default::default();
    let _ = client
        .carrier_staged(
            &input,
            &resolver,
            limits,
            &mut asked2,
            true,
            Some(&fresh_hook),
        )
        .await
        .unwrap();

    let mut promoted = false;
    for _ in 0..40 {
        if client
            .over(&Way::Direct(tcp_server.addr))
            .standing()
            .is_some_and(|c| c.kind() == CarrierKind::Http3DirectQuic)
        {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        promoted,
        "timer loop must pick up refreshed promotion hook and upgrade standing direct TCP to QUIC"
    );
}

#[tokio::test]
async fn install_replaced_winner_with_direct_tcp_arms_backoff_against_immediate_redial() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tcp_server = TestH2Server::start(server_id.clone(), Duration::ZERO).await;

    let quic = ScriptedQuicHarness::new(
        server_id.clone(),
        QuicBehavior::FailAfter {
            delay: Duration::from_millis(1),
            error: QuicDialError::udp_reachability("udp blocked"),
        },
    );
    let dialer = base_dialer(
        server_id.fingerprint(),
        DirectQuicConfig::with_dialer(quic.clone()),
        DirectProxies::given("", ""),
        GivenRelays::default(),
        Arc::new(UnsupportedWslTransport),
        Duration::from_secs(5),
    );
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = Some(PairingProtocol::CURRENT);
    let client = Arc::new(client);

    let input = StagedDialInput {
        unproven_direct: vec![dual_ip_way(tcp_server.addr, tcp_server.addr.port())],
        ..Default::default()
    };
    let limits = DirectDialLimits {
        quic_tcp_head_start: Duration::from_millis(50),
        direct_attempt_timeout: Duration::from_secs(2),
        quic_upgrade_backoff: [
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(200),
            Duration::from_millis(400),
        ],
        ..DirectDialLimits::default()
    };
    let resolver: Arc<dyn shaman_pairing::HostResolver> = Arc::new(OsHostResolver::default());

    // Dial TCP outside `client` (so `client.direct_quic_upgrade` is completely
    // fresh and unarmed), then install via `install_replaced_winner`.
    let (_cancel_tx, cancel_rx) = watch::channel(());
    let dialed = dial_staged_input_with_upgrade(
        input.clone(),
        client.tls.clone(),
        client.dialer.clone(),
        Arc::clone(&resolver),
        limits,
        Wanted(cancel_rx),
        None,
    )
    .await
    .expect("TCP wins direct dial");
    assert_eq!(dialed.winner.carrier.kind(), CarrierKind::Http2Tcp);
    assert_eq!(quic.calls(), 1);

    // Installing on a fresh client arms `arm_if_unarmed` (default 10s), which
    // prevents a 0s duplicate QUIC probe on the immediate follow-up request.
    client.install_replaced_winner(dialed.winner);

    *quic.inner.default_behavior.lock().unwrap() = QuicBehavior::SucceedAfter {
        delay: Duration::from_millis(5),
        tag: "quic-after-clamped-backoff",
    };

    let mut asked2 = Default::default();
    let (_, _, c2, _) = client
        .carrier_staged(&input, &resolver, limits, &mut asked2, true, None)
        .await
        .unwrap()
        .expect("standing TCP answers immediately");
    assert_eq!(c2.kind(), CarrierKind::Http2Tcp);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        quic.calls(),
        1,
        "install_replaced_winner must arm initial backoff and prevent 0s duplicate QUIC probe"
    );

    // The injected 50ms backoff must clamp the 10s default so the timer fires
    // promptly instead of waiting out the production 10s delay.
    let mut promoted = false;
    for _ in 0..30 {
        if client
            .over(&Way::Direct(tcp_server.addr))
            .standing()
            .is_some_and(|c| c.kind() == CarrierKind::Http3DirectQuic)
        {
            promoted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        promoted,
        "injected quic_upgrade_backoff must clamp arm_if_unarmed's 10s default and promote to QUIC"
    );
}
