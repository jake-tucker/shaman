// Disposable lab. Can one HTTP/3 subscription survive loss of a route and its standby?
mod leg;
use shaman_identity::{
    CanonicalIdentity, IdentityKind::*, IdentitySigner, testing::deterministic_signer,
};
use shaman_pairing::{invite_v2::InviteToken, pq::*};
use std::sync::Arc;

#[derive(Debug)]
struct Expected(CanonicalIdentity, Option<InviteToken>);
impl ClientEligibility for Expected {
    fn is_eligible(&self, id: &CanonicalIdentity, t: Option<&InviteToken>) -> bool {
        id == &self.0 && t == self.1.as_ref()
    }
}
fn initial() -> rustls::quic::Suite {
    rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .unwrap()
        .quic_suite()
        .unwrap()
}
fn policy(c: &PqClientTls, s: &PqServerTls) {
    use rustls::CipherSuite::*;
    for provider in [c.config.crypto_provider(), s.config.crypto_provider()] {
        assert_eq!(
            provider
                .kx_groups
                .iter()
                .map(|g| g.name())
                .collect::<Vec<_>>(),
            [rustls::NamedGroup::X25519MLKEM768]
        );
        assert!(provider.cipher_suites.iter().all(|cs| matches!(
            cs.suite(),
            TLS13_AES_256_GCM_SHA384 | TLS13_CHACHA20_POLY1305_SHA256
        )));
    }
    assert!(!c.config.enable_early_data);
    assert_eq!(s.config.max_early_data_size, 0);
    assert_eq!(s.config.send_tls13_tickets, 0);
    assert!(!s.config.ticketer.enabled() && !s.config.session_storage.can_cache());
}
fn pair(c: &IdentitySigner, s: &IdentitySigner, alpn: &[u8]) -> (PqClientTls, PqServerTls) {
    let client = pq_client_config(s.fingerprint(), c, None, vec![alpn.to_vec()]).unwrap();
    let server = pq_server_config(
        s,
        Arc::new(Expected(c.identity().clone(), None)),
        vec![alpn.to_vec()],
        false,
    )
    .unwrap();
    policy(&client, &server);
    (client, server)
}
use shaman_identity::SignContext;
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    time::{sleep, timeout},
};
const LOCAL: &str = "127.0.0.1:0";
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn checked_leaf(
    any: Box<dyn std::any::Any>,
    role: LeafRole,
    expected: &IdentitySigner,
    token: Option<&InviteToken>,
) {
    let certs = any
        .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .unwrap();
    assert_eq!(certs.len(), 1);
    let parsed = parse_unsigned_leaf(&certs[0], &[], role).unwrap();
    assert_eq!(&parsed.identity, expected.identity());
    parsed.identity.check_pin(&expected.fingerprint()).unwrap();
    assert_eq!(parsed.enrollment_token.as_ref(), token);
}

use noq::{
    ClientConfig, Endpoint, ServerConfig, TransportConfig,
    crypto::rustls::{QuicClientConfig, QuicServerConfig},
};
fn endpoints(c: &PqClientTls, s: &PqServerTls) -> (Endpoint, Endpoint) {
    policy(c, s);
    let mut t = TransportConfig::default();
    t.max_concurrent_multipath_paths(if std::env::args().any(|a| a == "spare") {
        4
    } else {
        3
    })
    .initial_mtu(1200)
    .min_mtu(1200)
    .mtu_discovery_config(None)
    .enable_segmentation_offload(false)
    .initial_rtt(ms(60));
    let t = Arc::new(t);
    let mut cc = ClientConfig::new(Arc::new(
        QuicClientConfig::with_initial(c.config.clone(), initial()).unwrap(),
    ));
    cc.transport_config(t.clone());
    let mut sc = ServerConfig::with_crypto(Arc::new(
        QuicServerConfig::with_initial(s.config.clone(), initial()).unwrap(),
    ));
    sc.transport_config(t);
    #[allow(unused_mut)]
    let mut cli = Endpoint::client(LOCAL.parse().unwrap()).unwrap();
    cli.set_default_client_config(cc);
    (cli, Endpoint::server(sc, LOCAL.parse().unwrap()).unwrap())
}
mod byte;
mod routes;
mod stall;
use bytes::{Buf, Bytes};
use futures_util::StreamExt;
use http::{Request, Response};
use noq::{
    Connection, PathId,
    PathStatus::{Available, Backup},
};
use routes::*;
use shaman_protocol::PROTOCOL_VERSION;
use tokio::sync::Mutex;
fn health() -> Bytes {
    format!(r#"{{"protocol_version":{PROTOCOL_VERSION}}}"#).into()
}
fn verify_health(b: &[u8]) {
    assert_eq!(
        serde_json::from_slice::<shaman_pairing::PairingHealth>(b)
            .unwrap()
            .protocol_version,
        PROTOCOL_VERSION
    );
}
fn request(path: &str) -> Request<()> {
    Request::builder()
        .uri(format!("https://test.invalid/{path}"))
        .method(if path == "action" { "POST" } else { "GET" })
        .body(())
        .unwrap()
}
type Sender = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;
type Reader = h3::client::RequestStream<h3_quinn::BidiStream<Bytes>, Bytes>;
async fn get(s: &mut Sender, name: &str) -> Reader {
    let mut r = s.send_request(request(name)).await.unwrap();
    r.finish().await.unwrap();
    assert_eq!(r.recv_response().await.unwrap().status(), 200);
    r
}
async fn check(s: &mut Sender) {
    let mut h = get(s, "health").await;
    let mut b = vec![];
    while let Some(mut r) = h.recv_data().await.unwrap() {
        b.extend(r.copy_to_bytes(r.remaining()))
    }
    verify_health(&b)
}
#[derive(Default)]
struct View {
    revision: AtomicUsize,
    owner: AtomicUsize,
    actions: Arc<AtomicUsize>,
    stopped: AtomicUsize,
}
async fn server(b: Connection, v: Arc<View>) {
    let mut server = h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(b))
        .await
        .unwrap();
    while let Ok(Some(resolver)) = server.accept().await {
        let (req, mut s) = resolver.resolve_request().await.unwrap();
        if req.uri().path() == "/action" {
            v.actions.fetch_add(1, SeqCst);
            // Work took effect. Hold the response until the route disappears.
            tokio::spawn(async move {
                sleep(ms(250)).await;
                let _ = s.send_response(Response::new(())).await;
            });
            continue;
        }
        s.send_response(Response::new(())).await.unwrap();
        match req.uri().path() {
            "/health" => {
                s.send_data(health()).await.unwrap();
                s.finish().await.unwrap();
            }
            "/session" => {
                println!("server subscription stream={}", s.send_id().into_inner());
                let v = v.clone();
                tokio::spawn(async move {
                    loop {
                        let rev = v.revision.fetch_add(1, SeqCst) + 1;
                        if let Err(e) = s.send_data(format!("{rev}\n").into()).await {
                            println!("publisher exit {e:?}");
                            v.stopped.fetch_add(1, SeqCst);
                            break;
                        }
                        sleep(ms(12)).await;
                    }
                });
            }
            "/silent" => {
                tokio::spawn(async move {
                    sleep(ms(50)).await;
                    println!(
                        "silent write after pending-read cancel {:?}",
                        s.send_data(Bytes::from_static(b"probe")).await
                    );
                });
            }
            _ => panic!("unexpected request"),
        }
    }
}
fn exporter(c: &Connection) -> [u8; 32] {
    let mut out = [0; 32];
    c.export_keying_material(&mut out, b"EXPORTER-prototype", b"")
        .unwrap();
    out
}
struct Live {
    a: Connection,
    b: Connection,
    s: Sender,
    marker: [u8; 32],
    net: Net,
    v: Arc<View>,
    sub: Reader,
    seq: usize,
    buf: Vec<u8>,
    last: Instant,
    worst: u128,
}
impl Live {
    async fn start(a: Connection, b: Connection, net: Net) -> Self {
        let marker = exporter(&a);
        assert_eq!(exporter(&b), marker);
        let v = Arc::new(View {
            actions: net.lock().await.request_count.clone(),
            ..Default::default()
        });
        tokio::spawn(server(b.clone(), v.clone()));
        let (mut driver, mut s) = h3::client::new(h3_quinn::Connection::new(a.clone()))
            .await
            .unwrap();
        tokio::spawn(async move {
            driver.wait_idle().await;
        });
        check(&mut s).await;
        let sub = get(&mut s, "session").await;
        assert_eq!(v.owner.swap(1, SeqCst), 0);
        Self {
            a,
            b,
            s,
            net,
            v,
            marker,
            sub,
            seq: 0,
            buf: vec![],
            last: Instant::now(),
            worst: 0,
        }
    }
    fn probes(&self) -> [u8; 32] {
        let nonce = leg::random::<32>();
        let derive = |c: &Connection| {
            let mut out = [0; 32];
            c.export_keying_material(&mut out, b"EXPORTER-lab-probes", &nonce)
                .unwrap();
            out
        };
        let key = derive(&self.a);
        assert_eq!(key, derive(&self.b));
        key
    }
    async fn step(&mut self, name: &str) {
        let start = Instant::now();
        let target = self.v.revision.load(SeqCst) + 3;
        let mut peak = 0;
        while self.seq < target {
            let mut part = timeout(ms(2800), self.sub.recv_data())
                .await
                .expect("stream stalled")
                .unwrap()
                .unwrap();
            self.buf.extend(part.copy_to_bytes(part.remaining()));
            while let Some(n) = self.buf.iter().position(|&b| b == b'\n') {
                let next = std::str::from_utf8(&self.buf[..n])
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                self.buf.drain(..=n);
                assert_eq!(self.v.owner.load(SeqCst), 1);
                assert_eq!(next, self.seq + 1);
                self.seq = next;
                peak = peak.max(self.last.elapsed().as_micros());
                self.last = Instant::now();
            }
        }
        self.worst = self.worst.max(peak);
        assert_eq!(self.marker, exporter(&self.a));
        assert_eq!(self.marker, exporter(&self.b));
        let n = self.net.lock().await;
        let frames = (0u32..4)
            .map(|i| self.b.path_stats(i.into()).map_or(0, |p| p.frame_tx.stream))
            .collect::<Vec<_>>();
        println!(
            "step {name} conn=A stream={} seq={} gap_us={peak} catch_us={} legs={}/{} packets={:?} server_stream_frames={frames:?}",
            self.sub.id().into_inner(),
            self.seq,
            start.elapsed().as_micros(),
            n.legs[0].mode(),
            n.legs[1].mode(),
            n.traffic.map(|a| a[0])
        );
    }
    async fn open(&self, addr: SocketAddr) -> PathId {
        let mut events = self.b.path_events();
        let start = Instant::now();
        let path = timeout(ms(1500), self.a.open_path(addr, Backup))
            .await
            .unwrap()
            .unwrap();
        let id = path.id();
        timeout(ms(1500), async {
            while let Some(e) = events.next().await {
                if matches!(e.unwrap(),noq::PathEvent::Established{id:p,..} if p==id) {
                    return;
                }
            }
            panic!("gone")
        })
        .await
        .expect("server path validation");
        self.b.path(id).unwrap().set_status(Backup).unwrap();
        println!(
            "both validated path={id} us={}",
            start.elapsed().as_micros()
        );
        id
    }
    fn switch(&self, old: PathId, new: PathId) {
        for c in [&self.a, &self.b] {
            c.path(new).unwrap().set_status(Available).unwrap();
            c.path(old).unwrap().set_status(Backup).unwrap();
        }
        println!("promote {old} -> {new}");
    }
    fn abandon(&self, id: PathId) {
        for c in [&self.a, &self.b] {
            if let Some(p) = c.path(id) {
                let _ = p.close();
            }
        }
    }
    async fn cancel(&mut self) {
        let code = h3::error::Code::H3_REQUEST_CANCELLED;
        let mut silent = get(&mut self.s, "silent").await;
        assert!(timeout(ms(5), silent.recv_data()).await.is_err());
        silent.stop_sending(code);
        drop(silent);
        self.step("sibling").await;
        self.sub.stop_sending(code);
        self.v.owner.store(0, SeqCst);
        timeout(ms(500), async {
            while self.v.stopped.load(SeqCst) == 0 {
                sleep(ms(2)).await
            }
        })
        .await
        .unwrap();
        sleep(ms(35)).await;
        check(&mut self.s).await;
        println!(
            "subscription cancelled, health still works, worst gap_us={}",
            self.worst
        );
    }
}
async fn run(case: &str) {
    println!("BEGIN {case}");
    let ids = [
        deterministic_signer(HybridMlDsa65EcdsaP256Sha512, [1; 32]),
        deterministic_signer(SoftwareMlDsa87, [2; 32]),
    ];
    let [c, s] = &ids;
    let (ct, st) = pair(c, s, b"h3");
    let (client, server) = endpoints(&ct, &st);
    let n = Network::new(&ids, case).await;
    let cold = n.cold;
    let net = Arc::new(Mutex::new(n));
    let routes = Routes::start(
        net.clone(),
        [client.local_addr().unwrap(), server.local_addr().unwrap()],
    )
    .await;
    let addr = routes.addr;
    let pool = ServingHandshakeAdmission::new(Default::default());
    let start = Instant::now();
    let dial = client
        .connect(addr[if cold { JOIN } else { LAN }], "test.invalid")
        .unwrap();
    let (a, b) = tokio::join!(dial, async {
        let mut inc = server.accept().await.unwrap();
        assert!(!inc.remote_address_validated());
        if case == "retry" {
            inc.retry().unwrap();
            inc = server.accept().await.unwrap();
            let mut ignored = 0;
            while !inc.remote_address_validated() {
                inc.ignore();
                ignored += 1;
                assert!(ignored <= 3);
                inc = server.accept().await.unwrap();
            }
            println!("Retry address verified, unvalidated arrivals ignored={ignored}");
        }
        let slot = pool.try_acquire_slot(ArrivalKind::Quic, None).unwrap();
        let conn = timeout(slot.remaining(), inc.accept().unwrap())
            .await
            .unwrap()
            .unwrap();
        let _est = slot.into_established();
        conn
    });
    let a = a.unwrap();
    a.handshake_confirmed().await.unwrap();
    assert!(a.is_multipath_enabled() && b.is_multipath_enabled());
    assert_eq!(ct.verifier.sig_verified_count(), 1);
    assert_eq!(st.verifier.signature_verifications(), 1);
    checked_leaf(a.peer_identity().unwrap(), LeafRole::Server, s, None);
    checked_leaf(b.peer_identity().unwrap(), LeafRole::Client, c, None);
    let mut live = Live::start(a, b, net.clone()).await;
    live.step(if cold { "relay" } else { "direct" }).await;
    println!(
        "opening through first checkpoint us={} slots_free={}",
        start.elapsed().as_micros(),
        pool.available_slots()
    );
    let zero = PathId::ZERO;
    if !cold {
        let backup = live.open(addr[JOIN]).await;
        live.step("standby").await;
        if case == "stall" {
            stall::hold(&mut live, &client, &server, &ids, &pool).await;
        }
        if case == "revoke" {
            let mut n = net.lock().await;
            n.punch(live.probes()).await;
            drop(n);
            let path = live.open(addr[PUNCH]).await;
            live.switch(zero, path);
            net.lock().await.cut_login();
            live.abandon(backup);
            live.step("punch-after-login-loss").await;
            let mut n = net.lock().await;
            assert!(!n.forward(JOIN, 0, b"stale").await);
            assert!(!n.reserve());
            n.listener = false;
            n.allow[PUNCH] = false;
            n.allow[LAN] = false;
            assert!(!n.forward(PUNCH, 0, b"stale").await);
            live.v.owner.store(0, SeqCst);
            live.b.close(1u32.into(), b"peer removed");
            assert!(live.b.open_bi().await.is_err());
            live.a.close(1u32.into(), b"no path");
            drop(n);
            timeout(ms(500), async {
                while live.v.stopped.load(SeqCst) == 0 {
                    sleep(ms(1)).await;
                }
            })
            .await
            .unwrap();
            println!("peer cut, no path, local producer stopped, no recovery");
            net.lock().await.report();
            println!("END {case}");
            return;
        }
        if matches!(
            case,
            "recover" | "expire" | "boundary" | "pressure" | "spare"
        ) {
            let mut extra = None;
            if matches!(case, "pressure" | "spare") {
                let mut n = net.lock().await;
                n.punch(live.probes()).await;
                drop(n);
                extra = Some(live.open(addr[PUNCH]).await);
            }
            let mut pending = live.s.send_request(request("action")).await.unwrap();
            pending.finish().await.unwrap();
            while live.v.actions.load(SeqCst) == 0 {
                sleep(ms(1)).await;
            }
            let at = Instant::now();
            let token = net.lock().await.lose();
            println!("LAN and standby lost, action applied without receipt");
            assert!(timeout(ms(25), pending.recv_response()).await.is_err());
            let mut n = net.lock().await;
            assert!(!n.recover(c, c, leg::random(), 1).await);
            assert!(!n.recover(s, c, token, 2).await);
            let elapsed = match case {
                "expire" => 15001,
                "boundary" => 15000,
                _ => 14999,
            };
            let ok = n.recover(c, c, token, elapsed).await;
            assert!(!n.recover(c, c, token, elapsed).await);
            assert!(!n.forward(JOIN, 0, b"old alias").await);
            println!(
                "recovery elapsed_ms={elapsed} fresh={ok} bad-token/wrong-id/reuse/late=denied"
            );
            drop(n);
            if !ok || case == "pressure" {
                if extra.is_some() {
                    let attempt = live.a.open_path(addr[NEW], Backup);
                    println!("pressure id allocated={}", attempt.path_id().is_some());
                    let end = timeout(ms(250), attempt).await;
                    match end {
                        Ok(Err(e)) => println!("pressure opening rejected {e:?}"),
                        Err(_) => println!("pressure validation deadline"),
                        Ok(Ok(_)) => panic!("unexpected fourth path"),
                    }
                    net.lock().await.release();
                }
                live.v.owner.store(0, SeqCst);
                live.b.close(1u32.into(), b"fence");
                live.a.close(1u32.into(), b"fence");
                timeout(ms(500), async {
                    while live.v.stopped.load(SeqCst) == 0 {
                        sleep(ms(1)).await;
                    }
                })
                .await
                .unwrap();
                println!(
                    "no validated survivor, fence A last={} observed_pause_us={}",
                    live.seq,
                    at.elapsed().as_micros()
                );
                byte::fallback(&ids, live.v.clone(), &pool, net.clone()).await;
                net.lock().await.report();
                println!("END {case}");
                return;
            }
            let path = live.open(addr[NEW]).await;
            live.switch(zero, path);
            live.abandon(backup);
            live.abandon(zero);
            if let Some(id) = extra {
                live.abandon(id);
            }
            live.step("recovered").await;
            assert_eq!(live.v.actions.load(SeqCst), 1);
        }
        if case == "live" {
            net.lock().await.allow[LAN] = false;
            live.switch(zero, backup);
            live.step("relay").await;
            for (name, i, a, b, mtu) in [
                ("withdraw-client", 0, 0, 1, [1232; 2]),
                ("replace-left", 0, 2, 2, [1232; 2]),
                ("withdraw-relay", 1, 1, 0, [1232; 2]),
                ("disjoint", 0, 1, 2, [1232; 2]),
                ("unknown", 1, 9, 9, [1232; 2]),
                ("udp-right", 1, 1, 1, [1232; 2]),
                ("small-up", 0, 1, 1, [1231, 1232]),
                ("udp-left", 0, 1, 1, [1232; 2]),
                ("small-down", 1, 1, 1, [1232, 1231]),
                ("block-up", 1, 1, 1, [0, 1232]),
                ("restore-right", 1, 1, 1, [1232; 2]),
                ("block-down", 0, 1, 1, [1232, 0]),
                ("restore-left", 0, 1, 1, [1232; 2]),
            ] {
                let mut n = net.lock().await;
                let other = n.legs[1 - i].mode();
                n.set(i, a, b, mtu).await;
                assert_eq!(n.legs[1 - i].mode(), other);
                assert_eq!(
                    n.legs[i].mode(),
                    if a == b && (1..=2).contains(&a) && mtu == [1232; 2] {
                        a
                    } else {
                        0
                    }
                );
                drop(n);
                live.step(name).await;
            }
            let key = live.probes();
            net.lock().await.punch(key).await;
            let punch = live.open(addr[PUNCH]).await;
            live.switch(backup, punch);
            live.step("punched").await;
            live.switch(punch, backup);
            {
                let mut n = net.lock().await;
                n.listener = false;
                n.allow[PUNCH] = false;
            }
            live.abandon(punch);
            live.step("listener-off").await;
            {
                let mut n = net.lock().await;
                n.listener = true;
                n.allow[LAN] = true;
            }
            live.switch(backup, zero);
            live.step("return-LAN").await;
            net.lock().await.cut_login();
            live.abandon(backup);
            live.step("login-lost").await;
        }
    }
    live.cancel().await;
    live.b.close(1u32.into(), b"removed");
    assert!(matches!(
        live.a.closed().await,
        noq::ConnectionError::ApplicationClosed(_)
    ));
    assert!(live.s.send_request(request("session")).await.is_err());
    assert!(!routes.full.load(SeqCst));
    let mut n = net.lock().await;
    n.allow = [false; 4];
    n.cut_login();
    n.report();
    println!("END {case}");
}
#[tokio::main(worker_threads = 4)]
async fn main() {
    let case = std::env::args().nth(1).unwrap();
    timeout(ms(10000), run(&case)).await.unwrap();
}
