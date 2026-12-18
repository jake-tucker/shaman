//! End-to-end integration tests for bounded per-dial hostname resolution and
//! staged direct/hostname/relay dialling (ADR-0119, #506).
//!
//! Uses real PQ mTLS 1.3 + HTTP/2 in-process servers, a real in-process HTTP
//! CONNECT proxy, synthetic RFC 2606 / `.example` / `.local` hostnames, an
//! injectable `HostResolver`, and millisecond-scale `DirectDialLimits`.

use std::{
    collections::VecDeque,
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, Mutex as StdMutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentityKind};
use shaman_pairing::{
    ByteStream, DirectAddressPolicy, DirectDialLimits, DirectHostname, DirectHostnameEndpoint,
    DirectIpEndpoint, DirectPorts, DirectProxies, GivenRelays, HostResolver, HostnameProvenance,
    HostnameSpec, IdentityMaterial, IpProvenance, Keepalive, MULTIPLEXED, PinnedTls,
    PrimaryUnreached, RelayJoin, RelayWays, StagedDirectWay, StagedInvitePreview, StagedOffer,
    StagedOfferInput, StagedWay, UnsupportedWslTransport, Wanted, WayDialer, dial_staged_ways,
    invite_v2::InviteToken,
    pq::{ClientEligibility, pq_server_config},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, watch},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

fn fresh_identity() -> IdentityMaterial {
    IdentityMaterial::new(shaman_identity::testing::fresh_signer(
        IdentityKind::SoftwareMlDsa87,
    ))
}

/// Always admits the test client's PQ identity without needing an invite token.
#[derive(Debug)]
struct AdmitAll;

impl ClientEligibility for AdmitAll {
    fn is_eligible(&self, _identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        true
    }
}

/// Minimal real PQ mTLS 1.3 + HTTP/2 server returning a caller-supplied tag in
/// the response body so tests can prove exactly which server answered.
struct TestPqServer {
    identity: IdentityMaterial,
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl TestPqServer {
    async fn start_on(
        bind: SocketAddr,
        identity: IdentityMaterial,
        tag: &'static str,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind).await?;
        let addr = listener.local_addr()?;
        let pq = pq_server_config(
            &identity.signer,
            Arc::new(AdmitAll),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .expect("build PQ server config");
        let acceptor = TlsAcceptor::from(pq.config);
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&connections);
        let task = tokio::spawn(async move {
            while let Ok((stream, _peer)) = listener.accept().await {
                counter.fetch_add(1, Ordering::AcqRel);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |_req: Request<Incoming>| async move {
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .body(Full::new(Bytes::from_static(tag.as_bytes())))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        });
        Ok(Self {
            identity,
            addr,
            connections,
            task,
        })
    }

    async fn start(identity: IdentityMaterial, tag: &'static str) -> Self {
        Self::start_on(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            identity,
            tag,
        )
        .await
        .expect("bind loopback PQ server")
    }

    fn pin(&self) -> Fingerprint {
        self.identity.fingerprint()
    }
}

impl Drop for TestPqServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Real in-process HTTP CONNECT proxy used to verify proxy tunnelling and
/// `NO_PROXY` exemptions for hostname ways.
struct TestConnectProxy {
    addr: SocketAddr,
    tunnels: Arc<AtomicUsize>,
    targets: Arc<StdMutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl TestConnectProxy {
    async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind CONNECT proxy");
        let addr = listener.local_addr().unwrap();
        let tunnels = Arc::new(AtomicUsize::new(0));
        let targets = Arc::new(StdMutex::new(Vec::new()));
        let tunnels_bg = Arc::clone(&tunnels);
        let targets_bg = Arc::clone(&targets);
        let task = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let tunnels = Arc::clone(&tunnels_bg);
                let targets = Arc::clone(&targets_bg);
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(512);
                    let mut chunk = [0u8; 256];
                    loop {
                        let Ok(n) = client.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 4096 {
                            break;
                        }
                    }
                    let req = String::from_utf8_lossy(&buf);
                    let Some(first_line) = req.lines().next() else {
                        return;
                    };
                    let mut parts = first_line.split_whitespace();
                    if parts.next() != Some("CONNECT") {
                        return;
                    }
                    let Some(authority) = parts.next() else {
                        return;
                    };
                    tunnels.fetch_add(1, Ordering::AcqRel);
                    targets.lock().unwrap().push(authority.to_owned());
                    let Ok(mut upstream) = TcpStream::connect(authority).await else {
                        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                        return;
                    };
                    if client
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                });
            }
        });
        Self {
            addr,
            tunnels,
            targets,
            task,
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for TestConnectProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Test `RelayWays` bridging a Relay join straight to an in-process PQ server
/// over TCP so an independent relay win can be proven end to end.
struct DirectRelayStandIn {
    relay_url: String,
    target_addr: SocketAddr,
    joins: AtomicUsize,
}

impl RelayWays for DirectRelayStandIn {
    fn served_through(&self, relay: &str) -> Option<String> {
        (relay == self.relay_url).then(|| self.relay_url.clone())
    }

    fn chosen(&self, relay: &str) -> bool {
        relay == self.relay_url
    }

    fn join(&self, _relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
        self.joins.fetch_add(1, Ordering::AcqRel);
        let addr = self.target_addr;
        Box::pin(async move {
            let stream = TcpStream::connect(addr).await?;
            Ok(Box::new(stream) as Box<dyn ByteStream>)
        })
    }
}

struct QueueResolver {
    calls: AtomicUsize,
    seen: StdMutex<Vec<(String, u16)>>,
    responses: StdMutex<VecDeque<std::io::Result<Vec<SocketAddr>>>>,
}

impl QueueResolver {
    fn new(responses: Vec<std::io::Result<Vec<SocketAddr>>>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            seen: StdMutex::new(Vec::new()),
            responses: StdMutex::new(responses.into()),
        }
    }
}

impl HostResolver for QueueResolver {
    fn lookup(
        &self,
        ascii_host: &str,
        port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        self.seen
            .lock()
            .unwrap()
            .push((ascii_host.to_owned(), port));
        let next = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(Vec::new()));
        Box::pin(async move { next })
    }
}

/// Hanging resolver that notifies when dropped so cancellation is directly
/// observable.
struct HangingResolver {
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
    dropped_notify: Arc<Notify>,
}

struct DropFlag {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

impl HostResolver for HangingResolver {
    fn lookup(
        &self,
        _ascii_host: &str,
        _port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        let started = Arc::clone(&self.started);
        let flag = DropFlag {
            flag: Arc::clone(&self.dropped),
            notify: Arc::clone(&self.dropped_notify),
        };
        Box::pin(async move {
            let _guard = flag;
            started.notify_waiters();
            std::future::pending().await
        })
    }
}

fn test_dialer(
    server_pin: Fingerprint,
    proxies: DirectProxies,
    relays: Option<Arc<dyn RelayWays>>,
    head_start: Duration,
    handshake_timeout: Duration,
) -> WayDialer {
    let given: GivenRelays = Arc::new(OnceLock::new());
    if let Some(relays) = relays {
        let _ = given.set(relays);
    }
    WayDialer {
        proxies,
        relays: given,
        wsl: Arc::new(UnsupportedWslTransport),
        server: server_pin,
        handshake_timeout,
        direct_head_start: head_start,
        direct_retry_interval: Duration::from_secs(5),
        keepalive: Keepalive {
            interval: Duration::from_secs(15),
            timeout: Duration::from_secs(30),
        },
        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
        keepalive_pause: None,
        direct_quic: shaman_pairing::DirectQuicConfig::default(),
    }
}

fn fast_limits() -> DirectDialLimits {
    DirectDialLimits {
        lookup_timeout: Duration::from_millis(150),
        max_addresses_per_name: 16,
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(25),
        direct_attempt_timeout: Duration::from_millis(500),
        ..DirectDialLimits::default()
    }
}

fn hostname_way(name: &str, port: u16, provenance: HostnameProvenance) -> StagedWay {
    StagedWay::Direct(StagedDirectWay::Hostname(DirectHostnameEndpoint {
        host: DirectHostname::parse(name).unwrap(),
        ports: DirectPorts::from_tcp(port).unwrap(),
        provenance,
        follows_listener: false,
    }))
}

async fn read_tag(carrier: shaman_pairing::Carrier) -> String {
    let req = Request::get("/health")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = carrier
        .send(req)
        .await
        .unwrap_or_else(|_| panic!("GET /health over carrier failed"));
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn hostname_dial_resolves_fresh_on_each_dial_and_follows_changing_dns_results() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestPqServer::start(server_id.clone(), "server-live").await;
    let tls = PinnedTls::new(server.pin(), &client_id, None).unwrap();

    // Dial 1 returns an unlistening loopback address on the same port (`[::1]:port`),
    // so it fails cleanly without retaining DNS state; Dial 2 returns the live
    // IPv4 server address -> succeeds! Also verifies preserved absolute
    // trailing-dot IDNA lookup semantics.
    let resolver = Arc::new(QueueResolver::new(vec![
        Ok(vec![SocketAddr::new(
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            server.addr.port(),
        )]),
        Ok(vec![server.addr]),
    ]));
    let ways = vec![hostname_way(
        "Büro.Example.",
        server.addr.port(),
        HostnameProvenance::Persistent,
    )];
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::from_environment(),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let (tx, _) = watch::channel(());

    let first = dial_staged_ways(
        &ways,
        tls.clone(),
        dialer.clone(),
        Arc::clone(&resolver) as Arc<dyn HostResolver>,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await;
    assert!(
        first.is_err(),
        "first dial against unlistening address should fail"
    );

    let second = dial_staged_ways(
        &ways,
        tls,
        dialer,
        Arc::clone(&resolver) as Arc<dyn HostResolver>,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    .expect("second dial must re-resolve fresh DNS and connect");
    assert_eq!(second.resolved_address, Some(server.addr));
    assert_eq!(read_tag(second.carrier).await, "server-live");

    // Resolver was called anew for each dial with the exact trailing-dot IDNA
    // punycode lookup name.
    assert_eq!(resolver.calls.load(Ordering::Acquire), 2);
    assert_eq!(
        *resolver.seen.lock().unwrap(),
        vec![
            ("xn--bro-hoa.example.".to_owned(), server.addr.port()),
            ("xn--bro-hoa.example.".to_owned(), server.addr.port()),
        ]
    );
}

#[tokio::test]
async fn hostname_dial_honours_http_connect_proxy_no_proxy_and_rejects_non_http_proxy() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestPqServer::start(server_id, "proxied-ok").await;
    let proxy = TestConnectProxy::start().await;
    let tls = PinnedTls::new(server.pin(), &client_id, None).unwrap();
    let ways = vec![hostname_way(
        "Büro.Example.",
        server.addr.port(),
        HostnameProvenance::InviteOnly,
    )];
    let (tx, _) = watch::channel(());

    // 1. HTTP proxy applies -> traffic tunnels through CONNECT proxy.
    let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![server.addr])]));
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::given(&proxy.url(), ""),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let winner = dial_staged_ways(
        &ways,
        tls.clone(),
        dialer,
        resolver,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    .expect("dial through HTTP CONNECT proxy");
    assert_eq!(read_tag(winner.carrier).await, "proxied-ok");
    assert_eq!(proxy.tunnels.load(Ordering::Acquire), 1);
    assert_eq!(
        *proxy.targets.lock().unwrap(),
        vec![server.addr.to_string()]
    );

    // 2. NO_PROXY matches canonical ASCII hostname -> bypasses proxy completely.
    let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![server.addr])]));
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::given(&proxy.url(), "xn--bro-hoa.example"),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let winner = dial_staged_ways(
        &ways,
        tls.clone(),
        dialer,
        resolver,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    .expect("dial bypassing proxy via hostname NO_PROXY");
    assert_eq!(read_tag(winner.carrier).await, "proxied-ok");
    assert_eq!(
        proxy.tunnels.load(Ordering::Acquire),
        1,
        "NO_PROXY hostname exemption must bypass proxy"
    );

    // 3. NO_PROXY matches resolved IP CIDR -> bypasses proxy completely.
    let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![server.addr])]));
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::given(&proxy.url(), "127.0.0.0/8"),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let winner = dial_staged_ways(
        &ways,
        tls.clone(),
        dialer,
        resolver,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    .expect("dial bypassing proxy via resolved IP NO_PROXY");
    assert_eq!(read_tag(winner.carrier).await, "proxied-ok");
    assert_eq!(
        proxy.tunnels.load(Ordering::Acquire),
        1,
        "NO_PROXY resolved-IP exemption must bypass proxy"
    );

    // 4. Non-HTTP proxy (`https://` or `socks5://`) is refused BEFORE dialling
    //    the server.
    let before = server.connections.load(Ordering::Acquire);
    for unsupported in ["https://proxy.example:8443", "socks5://proxy.example:1080"] {
        let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![server.addr])]));
        let dialer = test_dialer(
            server.pin(),
            DirectProxies::given(unsupported, ""),
            None,
            Duration::from_millis(25),
            Duration::from_secs(2),
        );
        let err = dial_staged_ways(
            &ways,
            tls.clone(),
            dialer,
            resolver,
            fast_limits(),
            Wanted(tx.subscribe()),
        )
        .await;
        assert!(err.is_err(), "{unsupported} must be refused");
    }
    assert_eq!(
        server.connections.load(Ordering::Acquire),
        before,
        "unsupported proxy schemes must fail before connecting to server"
    );
}

#[tokio::test]
async fn hostname_dial_handles_empty_failed_and_timed_out_lookups_and_falls_back() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestPqServer::start(server_id, "fallback-ok").await;
    let tls = PinnedTls::new(server.pin(), &client_id, None).unwrap();
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::from_environment(),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let (tx, _) = watch::channel(());

    // First hostname returns empty, second fails with NXDOMAIN, third succeeds!
    let resolver = Arc::new(QueueResolver::new(vec![
        Ok(Vec::new()),
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "nxdomain",
        )),
        Ok(vec![server.addr]),
    ]));
    let ways = vec![
        hostname_way(
            "empty.example",
            server.addr.port(),
            HostnameProvenance::Persistent,
        ),
        hostname_way(
            "broken.example",
            server.addr.port(),
            HostnameProvenance::Persistent,
        ),
        hostname_way(
            "good.example",
            server.addr.port(),
            HostnameProvenance::InviteOnly,
        ),
    ];
    let winner = dial_staged_ways(
        &ways,
        tls.clone(),
        dialer.clone(),
        resolver,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    .expect("healthy hostname must succeed after empty and failed lookups");
    assert_eq!(read_tag(winner.carrier).await, "fallback-ok");

    // When only a hanging lookup exists, the 2 s (injectable 40 ms) lookup limit
    // expires cleanly without waiting out the overall handshake timeout.
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_notify = Arc::new(Notify::new());
    let hanging = Arc::new(HangingResolver {
        started,
        dropped: Arc::clone(&dropped),
        dropped_notify,
    });
    let slow_only = vec![hostname_way(
        "slow.example",
        server.addr.port(),
        HostnameProvenance::Persistent,
    )];
    let limits = DirectDialLimits {
        lookup_timeout: Duration::from_millis(40),
        ..fast_limits()
    };
    let failed = dial_staged_ways(
        &slow_only,
        tls,
        dialer,
        hanging,
        limits,
        Wanted(tx.subscribe()),
    )
    .await;
    assert!(failed.is_err());
    assert!(
        dropped.load(Ordering::Acquire),
        "timed-out lookup future must be dropped"
    );
}

#[tokio::test]
async fn hostname_dial_cancels_pending_lookup_when_wanted_drops() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();
    let dialer = test_dialer(
        server_id.fingerprint(),
        DirectProxies::from_environment(),
        None,
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_notify = Arc::new(Notify::new());
    let resolver = Arc::new(HangingResolver {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
        dropped_notify: Arc::clone(&dropped_notify),
    });
    let ways = vec![hostname_way(
        "hang.example",
        7777,
        HostnameProvenance::Persistent,
    )];
    let (tx, _) = watch::channel(());
    let wanted = Wanted(tx.subscribe());

    let handle = tokio::spawn(async move {
        dial_staged_ways(
            &ways,
            tls,
            dialer,
            resolver,
            DirectDialLimits {
                lookup_timeout: Duration::from_secs(5),
                ..fast_limits()
            },
            wanted,
        )
        .await
    });

    started.notified().await;
    drop(tx);
    let outcome = handle.await.unwrap();
    assert!(matches!(outcome, Err(ref failed) if failed.cancelled));
    // Wait briefly for aborted task cleanup if needed.
    if !dropped.load(Ordering::Acquire) {
        let _ = tokio::time::timeout(Duration::from_millis(200), dropped_notify.notified()).await;
    }
    assert!(
        dropped.load(Ordering::Acquire),
        "cancelled dial must drop the pending OS lookup"
    );
}

#[tokio::test]
async fn hostname_dial_keeps_wrong_identity_attempt_local_and_reports_wrong_pin_when_all_mismatch()
{
    let expected_id = fresh_identity();
    let wrong_id = fresh_identity();
    let client_id = fresh_identity();

    let good_server = TestPqServer::start(expected_id.clone(), "good-pin").await;
    let tls = PinnedTls::new(good_server.pin(), &client_id, None).unwrap();
    let dialer = test_dialer(
        good_server.pin(),
        DirectProxies::from_environment(),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let (tx, _) = watch::channel(());

    // 1. Single hostname whose first resolved address presents a WRONG PQ pin
    //    and whose second resolved address presents the expected PQ pin.
    //    Try binding the wrong server on `[::1]:port` so both live on the exact
    //    same port; if IPv6 loopback is unavailable, fall back to a second
    //    hostname way on a different port.
    let same_port_wrong = TestPqServer::start_on(
        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), good_server.addr.port()),
        wrong_id.clone(),
        "wrong-pin",
    )
    .await;

    if let Ok(wrong_server) = same_port_wrong {
        let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![
            wrong_server.addr,
            good_server.addr,
        ])]));
        let ways = vec![hostname_way(
            "dual.example",
            good_server.addr.port(),
            HostnameProvenance::Persistent,
        )];
        let winner = dial_staged_ways(
            &ways,
            tls.clone(),
            dialer.clone(),
            resolver,
            fast_limits(),
            Wanted(tx.subscribe()),
        )
        .await
        .expect("wrong identity on first address must not prevent second address from succeeding");
        assert_eq!(winner.resolved_address, Some(good_server.addr));
        assert_eq!(read_tag(winner.carrier).await, "good-pin");
    } else {
        let wrong_server = TestPqServer::start(wrong_id.clone(), "wrong-pin").await;
        let resolver = Arc::new(QueueResolver::new(vec![
            Ok(vec![wrong_server.addr]),
            Ok(vec![good_server.addr]),
        ]));
        let ways = vec![
            hostname_way(
                "wrong.example",
                wrong_server.addr.port(),
                HostnameProvenance::Persistent,
            ),
            hostname_way(
                "good.example",
                good_server.addr.port(),
                HostnameProvenance::InviteOnly,
            ),
        ];
        let winner = dial_staged_ways(
            &ways,
            tls.clone(),
            dialer.clone(),
            resolver,
            fast_limits(),
            Wanted(tx.subscribe()),
        )
        .await
        .expect(
            "wrong identity on first hostname must not prevent second hostname from succeeding",
        );
        assert_eq!(read_tag(winner.carrier).await, "good-pin");
    }

    // 2. When ALL resolved addresses present the wrong identity, the dial fails
    //    with `PrimaryUnreached::WrongPin` and never authorizes.
    let wrong_only = TestPqServer::start(wrong_id, "wrong-only").await;
    let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![wrong_only.addr])]));
    let ways = vec![hostname_way(
        "impostor.example",
        wrong_only.addr.port(),
        HostnameProvenance::Persistent,
    )];
    let Err(failed) = dial_staged_ways(
        &ways,
        tls,
        dialer,
        resolver,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    else {
        panic!("impostor identity must never succeed");
    };
    assert!(matches!(
        failed.failures.primary(),
        PrimaryUnreached::WrongPin
    ));
}

#[tokio::test]
async fn independent_relay_timer_wins_while_hostname_dns_hangs_and_cancels_lookup() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestPqServer::start(server_id, "relay-won").await;
    let relay_url = "https://relay.example".to_owned();
    let relay = Arc::new(DirectRelayStandIn {
        relay_url: relay_url.clone(),
        target_addr: server.addr,
        joins: AtomicUsize::new(0),
    });

    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let dropped_notify = Arc::new(Notify::new());
    let hanging_dns = Arc::new(HangingResolver {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
        dropped_notify: Arc::clone(&dropped_notify),
    });

    let tls = PinnedTls::new(server.pin(), &client_id, None).unwrap();
    // Lookup timeout is much longer (5 s) than direct_head_start (40 ms):
    // relay must start at 40 ms WITHOUT waiting on DNS, win immediately, and
    // cancel the hanging DNS lookup!
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::from_environment(),
        Some(Arc::clone(&relay) as Arc<dyn RelayWays>),
        Duration::from_millis(40),
        Duration::from_secs(5),
    );
    let ways = vec![
        hostname_way("hanging-dns.example", 7777, HostnameProvenance::Persistent),
        StagedWay::Relay(relay_url.clone()),
    ];
    let (tx, _) = watch::channel(());

    let started_at = tokio::time::Instant::now();
    let winner = dial_staged_ways(
        &ways,
        tls,
        dialer,
        hanging_dns,
        DirectDialLimits {
            lookup_timeout: Duration::from_secs(5),
            ..fast_limits()
        },
        Wanted(tx.subscribe()),
    )
    .await
    .expect("relay must win independently while DNS hangs");

    assert!(
        started_at.elapsed() < Duration::from_secs(2),
        "relay win must not wait for the 5 s DNS lookup limit"
    );
    assert_eq!(winner.way, StagedWay::Relay(relay_url));
    assert_eq!(winner.resolved_address, None);
    assert_eq!(relay.joins.load(Ordering::Acquire), 1);
    assert_eq!(read_tag(winner.carrier).await, "relay-won");

    if !dropped.load(Ordering::Acquire) {
        let _ = tokio::time::timeout(Duration::from_millis(200), dropped_notify.notified()).await;
    }
    assert!(
        dropped.load(Ordering::Acquire),
        "losing hanging DNS lookup must be cancelled once relay wins"
    );
}

#[tokio::test]
async fn deduplicates_overlapping_origins_and_never_resolves_suggested_display_name() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestPqServer::start(server_id, "dedup-ok").await;

    let offer = StagedOffer::build(&StagedOfferInput {
        listener_ports: Some(DirectPorts::from_tcp(server.addr.port()).unwrap()),
        automatic_ips: vec![],
        persistent_hostnames: vec![HostnameSpec::parse("Workstation.Example").unwrap()],
        omit_automatic_direct: false,
        invite_only_hostnames: vec![
            HostnameSpec::parse(&format!("workstation.example:{}", server.addr.port())).unwrap(),
        ],
        manual_ips: vec![],
        relays: vec![],
        wsl_port: None,
        policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
    })
    .unwrap();
    // Both persistent and invite-only origins stay in the offer.
    assert_eq!(offer.ways.len(), 2);

    // Build preview with a valid-looking FQDN as the suggested display name:
    // it must NEVER be resolved or dialled.
    let preview = StagedInvitePreview::from_offer("suggested-only.example", server.pin(), &offer);
    assert_eq!(preview.suggested_name, "suggested-only.example");

    let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![server.addr])]));
    let tls = PinnedTls::new(server.pin(), &client_id, None).unwrap();
    let dialer = test_dialer(
        server.pin(),
        DirectProxies::from_environment(),
        None,
        Duration::from_millis(25),
        Duration::from_secs(2),
    );
    let (tx, _) = watch::channel(());

    let winner = dial_staged_ways(
        preview.dial_ways(),
        tls,
        dialer,
        Arc::clone(&resolver) as Arc<dyn HostResolver>,
        fast_limits(),
        Wanted(tx.subscribe()),
    )
    .await
    .expect("deduplicated overlapping hostname must dial once and succeed");

    assert_eq!(read_tag(winner.carrier).await, "dedup-ok");
    // Only ONE lookup happened (for `workstation.example`), never two, and
    // never for `suggested-only.example`.
    assert_eq!(
        *resolver.seen.lock().unwrap(),
        vec![("workstation.example".to_owned(), server.addr.port())]
    );
}

/// Counts concurrent hanging lookups and how many were dropped on cancellation.
struct CountingHangingResolver {
    started: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    dropped_notify: Arc<Notify>,
}

struct CountingDropGuard {
    dropped: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl Drop for CountingDropGuard {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }
}

impl HostResolver for CountingHangingResolver {
    fn lookup(
        &self,
        _ascii_host: &str,
        _port: u16,
    ) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        self.started.fetch_add(1, Ordering::AcqRel);
        let guard = CountingDropGuard {
            dropped: Arc::clone(&self.dropped),
            notify: Arc::clone(&self.dropped_notify),
        };
        Box::pin(async move {
            let _guard = guard;
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn direct_attempts_respect_max_four_concurrency_bound_and_cancel_stalled_losers() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let tls = PinnedTls::new(server_id.fingerprint(), &client_id, None).unwrap();

    // Spin up 6 silent TCP listeners that accept connections and stall the TLS
    // handshake so we can observe active simultaneous connections and verify
    // that all stalled losers are closed when the dial ends.
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let active_changed = Arc::new(Notify::new());
    let mut stalled_ways = Vec::new();
    let mut stalled_tasks = Vec::new();

    for _ in 0..6 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        stalled_ways.push(StagedWay::Direct(StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                addr,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        )));
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        let active_changed = Arc::clone(&active_changed);
        stalled_tasks.push(tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let now = active.fetch_add(1, Ordering::AcqRel) + 1;
                peak.fetch_max(now, Ordering::AcqRel);
                let active = Arc::clone(&active);
                let active_changed = Arc::clone(&active_changed);
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    // Hold connection open until the client cancels and closes it.
                    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
                    active.fetch_sub(1, Ordering::AcqRel);
                    active_changed.notify_waiters();
                });
            }
        }));
    }

    let dialer = test_dialer(
        server_id.fingerprint(),
        DirectProxies::from_environment(),
        None,
        Duration::from_secs(5),
        Duration::from_millis(240),
    );
    let limits = DirectDialLimits {
        lookup_timeout: Duration::from_millis(100),
        max_addresses_per_name: 16,
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(15),
        direct_attempt_timeout: Duration::from_secs(5),
        ..DirectDialLimits::default()
    };
    let resolver = Arc::new(QueueResolver::new(vec![]));
    let (tx, _) = watch::channel(());

    let result = dial_staged_ways(
        &stalled_ways,
        tls,
        dialer,
        resolver,
        limits,
        Wanted(tx.subscribe()),
    )
    .await;
    assert!(matches!(result, Err(ref failed) if failed.timed_out));

    let observed_peak = peak.load(Ordering::Acquire);
    assert!(
        (2..=4).contains(&observed_peak),
        "concurrent direct attempts must exercise concurrency and stay bounded at 2..=4 (observed peak: {observed_peak})"
    );

    // Every stalled loser socket must be closed promptly after cancellation.
    let drained = tokio::time::timeout(Duration::from_millis(500), async {
        while active.load(Ordering::Acquire) > 0 {
            active_changed.notified().await;
        }
    })
    .await;
    assert!(
        drained.is_ok() && active.load(Ordering::Acquire) == 0,
        "all stalled loser connections must be closed after dial ends (remaining: {})",
        active.load(Ordering::Acquire)
    );

    for task in stalled_tasks {
        task.abort();
    }
}

#[tokio::test]
async fn literal_ip_never_waits_behind_four_hanging_hostname_lookups() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server = TestPqServer::start(server_id, "manual-ip-fast").await;
    let tls = PinnedTls::new(server.pin(), &client_id, None).unwrap();

    let started = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let dropped_notify = Arc::new(Notify::new());
    let hanging = Arc::new(CountingHangingResolver {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
        dropped_notify: Arc::clone(&dropped_notify),
    });

    // Place 4 hanging hostnames BEFORE a working manual IP endpoint:
    // the manual IP must dial and win immediately without waiting for the
    // 5 s DNS lookup limit.
    let ways = vec![
        hostname_way("hang-1.example", 7777, HostnameProvenance::Persistent),
        hostname_way("hang-2.example", 7777, HostnameProvenance::Persistent),
        hostname_way("hang-3.example", 7777, HostnameProvenance::Persistent),
        hostname_way("hang-4.example", 7777, HostnameProvenance::Persistent),
        StagedWay::Direct(StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                server.addr,
                None,
                IpProvenance::Manual,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        )),
    ];

    let dialer = test_dialer(
        server.pin(),
        DirectProxies::from_environment(),
        None,
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    let limits = DirectDialLimits {
        lookup_timeout: Duration::from_secs(5),
        max_addresses_per_name: 16,
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(20),
        direct_attempt_timeout: Duration::from_secs(2),
        ..DirectDialLimits::default()
    };
    let (tx, _) = watch::channel(());

    let started_at = tokio::time::Instant::now();
    let winner = dial_staged_ways(&ways, tls, dialer, hanging, limits, Wanted(tx.subscribe()))
        .await
        .expect("literal manual IP must win immediately without waiting on hanging DNS");

    assert!(
        started_at.elapsed() < Duration::from_secs(2),
        "literal IP must not wait behind 5 s DNS timeouts (elapsed: {:?})",
        started_at.elapsed()
    );
    assert_eq!(winner.resolved_address, Some(server.addr));
    assert_eq!(read_tag(winner.carrier).await, "manual-ip-fast");

    // Any DNS lookups that started must be cancelled and dropped once the IP wins.
    let started_count = started.load(Ordering::Acquire);
    let cancelled = tokio::time::timeout(Duration::from_millis(500), async {
        while dropped.load(Ordering::Acquire) < started_count {
            dropped_notify.notified().await;
        }
    })
    .await;
    assert!(
        cancelled.is_ok(),
        "every started hanging lookup ({started_count}) must be dropped after IP wins (dropped: {})",
        dropped.load(Ordering::Acquire)
    );
}

#[tokio::test]
async fn four_stalled_addresses_time_out_per_attempt_and_allow_fifth_hostname_to_win() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let good_server = TestPqServer::start(server_id, "fifth-hostname-won").await;
    let tls = PinnedTls::new(good_server.pin(), &client_id, None).unwrap();

    // Spin up 4 stalled TCP listeners that accept connections and never speak TLS.
    let active = Arc::new(AtomicUsize::new(0));
    let active_changed = Arc::new(Notify::new());
    let mut ways = Vec::new();
    let mut stalled_tasks = Vec::new();

    for _ in 0..4 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        ways.push(StagedWay::Direct(StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                addr,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        )));
        let active = Arc::clone(&active);
        let active_changed = Arc::clone(&active_changed);
        stalled_tasks.push(tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                active.fetch_add(1, Ordering::AcqRel);
                let active = Arc::clone(&active);
                let active_changed = Arc::clone(&active_changed);
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {}
                    active.fetch_sub(1, Ordering::AcqRel);
                    active_changed.notify_waiters();
                });
            }
        }));
    }

    // Add a 5th working hostname candidate behind the 4 stalled addresses.
    ways.push(hostname_way(
        "working-fifth.example",
        good_server.addr.port(),
        HostnameProvenance::Persistent,
    ));

    let resolver = Arc::new(QueueResolver::new(vec![Ok(vec![good_server.addr])]));
    let dialer = test_dialer(
        good_server.pin(),
        DirectProxies::from_environment(),
        None,
        Duration::from_secs(5),
        // Overall dial budget is much longer than the per-attempt timeout.
        Duration::from_secs(2),
    );
    let limits = DirectDialLimits {
        lookup_timeout: Duration::from_millis(200),
        max_addresses_per_name: 16,
        max_concurrent_direct_attempts: 4,
        address_attempt_stagger: Duration::from_millis(10),
        direct_attempt_timeout: Duration::from_millis(75),
        ..DirectDialLimits::default()
    };
    let (tx, _) = watch::channel(());

    let winner = dial_staged_ways(&ways, tls, dialer, resolver, limits, Wanted(tx.subscribe()))
        .await
        .expect(
            "per-attempt timeout must free stalled slots so the 5th hostname wins within budget",
        );

    assert_eq!(winner.resolved_address, Some(good_server.addr));
    assert_eq!(read_tag(winner.carrier).await, "fifth-hostname-won");

    // All stalled sockets are closed once their per-attempt timeouts fire or
    // the winner cancels remaining attempts.
    let drained = tokio::time::timeout(Duration::from_millis(500), async {
        while active.load(Ordering::Acquire) > 0 {
            active_changed.notified().await;
        }
    })
    .await;
    assert!(
        drained.is_ok() && active.load(Ordering::Acquire) == 0,
        "all stalled attempts must close cleanly"
    );

    for task in stalled_tasks {
        task.abort();
    }
}
