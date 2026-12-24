//! One live HTTP/3 subscription across independently negotiated legs.
use super::*;
use shaman_pairing::RelayStandby;
use shaman_pairing::relay::{PacketDialer, PacketLeg, PacketPort};
use shaman_quic::packet::shared::{Port, RelayPort, SharedSockets};
use shaman_relay_protocol::v3::{FULL_UDP_LEN, UDP_DATA};

#[path = "packet_loss.rs"]
mod loss;

#[derive(Default)]
struct Traffic {
    checks: Mutex<loss::Checks>,
    timeline: Mutex<loss::Timeline>,
    sent: AtomicUsize,
    received: AtomicUsize,
    full: AtomicUsize,
    drop_first: AtomicBool,
    miss_echo: AtomicBool,
    missed: tokio::sync::Notify,
    rechecking: tokio::sync::Notify,
    framed: tokio::sync::Notify,
    reflected: tokio::sync::Notify,
    blackhole: AtomicBool,
    drop_data: AtomicBool,
    lost_check: tokio::sync::Notify,
    lost_checks: AtomicUsize,
    unanswered: AtomicUsize,
    rotate: AtomicBool,
    bad_source: AtomicBool,
    fail_first_family: AtomicBool,
    alternate: tokio::sync::Notify,
    rebound: tokio::sync::Notify,
    short_return: AtomicBool,
    blocked: tokio::sync::Notify,
    frame_once: AtomicBool,
    standby: AtomicBool,
    retired: tokio::sync::Notify,
}

impl Traffic {
    async fn wait_for_return_loss(&self) {
        self.blocked.notified().await;
        timeout(Duration::from_millis(900), self.framed.notified())
            .await
            .expect("relay confirms the framed return path");
    }

    async fn wait_for_losses(&self, count: usize) {
        while self.lost_checks.load(Ordering::Relaxed) < count {
            tokio::select! {
                _ = self.retired.notified() => panic!("retired a verified port during loss"),
                _ = self.lost_check.notified() => {}
            }
        }
    }
}

struct Observed(RelayPort, Arc<Traffic>);
impl Drop for Observed {
    fn drop(&mut self) {
        self.1.retired.notify_one();
    }
}
impl PacketPort for Observed {
    fn application_active(&self) -> bool {
        !self.1.standby.load(Ordering::Relaxed)
    }
    fn poll_before_expiry(&self, _: u64) -> bool {
        self.1.rotate.swap(false, Ordering::Relaxed)
    }
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        if self.1.blackhole.load(Ordering::Relaxed) {
            self.1.lost_checks.store(0, Ordering::Relaxed);
            self.1.rebound.notify_one();
        }
        self.0.bind_route(route)
    }
    fn retry_source(&mut self) {
        if self.1.bad_source.swap(false, Ordering::Relaxed) {
            self.1.alternate.notify_one();
        }
    }
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        let packet = self.0.poll_recv(cx);
        if let Poll::Ready(Some((_, wire))) = &packet {
            let data = wire[0] == UDP_DATA;
            if !data {
                self.1.checks.lock().unwrap().received_bytes += wire.len();
            }
            if self.1.short_return.load(Ordering::Acquire) && wire.len() >= FULL_UDP_LEN {
                if data {
                    self.1.timeline.lock().unwrap().lost_data();
                } else {
                    self.1.timeline.lock().unwrap().lost();
                    self.1.blocked.notify_one();
                }
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if data {
                self.1.received.fetch_add(1, Ordering::Relaxed);
            }
        }
        packet
    }
    fn suspend_reflection(&self) {
        self.1.timeline.lock().unwrap().detected();
        self.1.rechecking.notify_one();
    }
    fn framed_send_selected(&self) {
        self.1.timeline.lock().unwrap().switched();
    }
    fn framed_return_requested(&self) {
        self.1.timeline.lock().unwrap().requested();
    }
    fn framed_return_confirmed(&self) {
        self.1.timeline.lock().unwrap().confirmed();
        self.1.framed.notify_one();
    }
    fn checked_echo(&self, _: SocketAddr, _: SocketAddr, full_size: bool) {
        let mut checks = self.1.checks.lock().unwrap();
        checks.echoes += 1;
        checks.full_echoes += usize::from(full_size);
        self.1.reflected.notify_one();
    }
    fn unanswered(&self, _: SocketAddr) {
        self.1.unanswered.fetch_add(1, Ordering::Relaxed);
    }
    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        if wire[0] != UDP_DATA {
            let mut checks = self.1.checks.lock().unwrap();
            checks.sent += 1;
            checks.sent_bytes += wire.len();
            checks.full += usize::from(wire.len() == FULL_UDP_LEN);
        }
        if wire[0] != UDP_DATA && self.1.miss_echo.swap(false, Ordering::Relaxed) {
            self.1.missed.notify_one();
            return true;
        }
        if wire[0] == UDP_DATA {
            if self.1.frame_once.swap(false, Ordering::Relaxed) {
                return false;
            }
            self.1.sent.fetch_add(1, Ordering::Relaxed);
            if self.1.drop_data.load(Ordering::Acquire) {
                self.1.blocked.notify_one();
                return true;
            }
            if wire.len() == FULL_UDP_LEN {
                self.1.full.fetch_add(1, Ordering::Relaxed);
            }
            if self.1.drop_first.swap(false, Ordering::Relaxed) {
                return true;
            }
        }
        if self.1.bad_source.load(Ordering::Relaxed) {
            return true;
        }
        if self.1.blackhole.load(Ordering::Acquire) {
            if wire[0] != UDP_DATA {
                self.1.timeline.lock().unwrap().lost();
            }
            if wire.len() == FULL_UDP_LEN && wire[0] != UDP_DATA {
                self.1.lost_checks.fetch_add(1, Ordering::Relaxed);
                self.1.lost_check.notify_one();
            }
            return true;
        }
        self.0.send(to, wire)
    }
}

fn observe(port: &Port, counts: &Arc<Traffic>) -> Box<dyn PacketPort> {
    Box::new(Observed(port.relay_port().unwrap(), counts.clone()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_and_framed_legs_keep_one_subscription_through_retry_loss_and_replacement() {
    timeout(Duration::from_secs(20), exercise(false))
        .await
        .unwrap();
}

// Both localhost families lead to the same real relay through this simulated NAT.
struct DualStack {
    observed: Observed,
    actual: SocketAddr,
    selected: SocketAddr,
    first: Option<SocketAddr>,
}

impl PacketPort for DualStack {
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        self.observed.bind_route(route)
    }
    fn bind_relay(&mut self, relay: SocketAddr, route: [u8; 11]) -> bool {
        self.first.get_or_insert(relay);
        self.selected = relay;
        self.bind_route(route)
    }
    fn checked_echo(&self, relay: SocketAddr, addr: SocketAddr, full_size: bool) {
        self.observed.checked_echo(relay, addr, full_size);
    }
    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        assert_eq!(to, self.selected);
        (self.first == Some(to) && self.observed.1.fail_first_family.load(Ordering::Relaxed))
            || self.observed.send(self.actual, wire)
    }
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        self.observed
            .poll_recv(cx)
            .map(|p| p.map(|(_, bytes)| (self.selected, bytes)))
    }
}

#[tokio::test]
async fn sustained_loss_moves_a_verified_leg_to_the_other_granted_family() {
    let addresses: Vec<_> = tokio::net::lookup_host(("localhost", 0))
        .await
        .unwrap()
        .collect();
    if !addresses.iter().any(SocketAddr::is_ipv4) || !addresses.iter().any(SocketAddr::is_ipv6) {
        return;
    }
    verified_leg(true, 150, async |left, right, counts| {
        counts.fail_first_family.store(true, Ordering::Relaxed);
        timeout(Duration::from_secs(4), counts.reflected.notified())
            .await
            .expect("alternate family");
        assert!(left.try_send(b"alternate"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"alternate");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 1);

        // Lose both families for an entire round, including the alternative.
        // A viewer keeps recovery eligible without sending more work.
        let _viewer = left.carrier().watch_udp();
        counts.blackhole.store(true, Ordering::Relaxed);
        counts.rebound.notified().await;
        counts.rebound.notified().await;
        counts.blackhole.store(false, Ordering::Relaxed);
        counts.reflected.notified().await;
        assert!(left.try_send(b"after outage"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"after outage");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 2);
    })
    .await;
}

async fn verified_leg(
    dual: bool,
    interval_ms: u64,
    check: impl AsyncFnOnce(&mut PacketLeg, &mut PacketLeg, &Traffic),
) {
    verified_leg_with_size_check(
        dual,
        Duration::from_millis(interval_ms),
        Duration::ZERO,
        check,
    )
    .await;
}

async fn verified_leg_with_size_check(
    dual: bool,
    interval: Duration,
    size_recheck: Duration,
    check: impl AsyncFnOnce(&mut PacketLeg, &mut PacketLeg, &Traffic),
) {
    let server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [52; 32]);
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [53; 32]);
    let (fixture, dialer) = super::packet_fixture::PacketFixture::secure_udp(
        server.identity(),
        peer.identity(),
        dual.then(loopback_v4),
    )
    .await;
    let addr = fixture.udp.unwrap();
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT)
        .with_udp_check_interval(interval)
        .with_udp_size_recheck(size_recheck);
    let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &server).await;
    let (mut left, mut right) =
        tokio::try_join!(packets.join(&peer, server.fingerprint()), async {
            packets.accept(&server, wait.reach().await.unwrap()).await
        })
        .unwrap();
    let mut sockets = SharedSockets::default();
    let (_endpoint, _routes, port) = sockets
        .open(
            std::net::UdpSocket::bind(loopback_v4()).unwrap(),
            None,
            None,
            move |_, to| to == addr,
        )
        .unwrap();
    let counts = Arc::new(Traffic::default());
    timeout(TEST_TIMEOUT, async {
        let observed = Observed(port.relay_port().unwrap(), counts.clone());
        let link: Box<dyn PacketPort> = if dual {
            Box::new(DualStack {
                observed,
                actual: addr,
                selected: addr,
                first: None,
            })
        } else {
            Box::new(observed)
        };
        assert!(left.carrier().replace(Some(link)).await);
        counts.reflected.notified().await;
        check(&mut left, &mut right, &counts).await;
    })
    .await
    .unwrap();
    drop((left, right, wait));
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
}

#[tokio::test]
async fn verified_socket_recovers_then_withdraws_during_a_later_retry() {
    verified_leg(false, 300, async |left, right, counts| {
        counts.miss_echo.store(true, Ordering::Relaxed);
        counts.missed.notified().await;
        tokio::select! {
            _ = counts.retired.notified() => panic!("one lost echo retired the validated port"),
            _ = counts.reflected.notified() => {}
        }
        counts.rechecking.notified().await;
        assert!(left.try_send(b"recovered"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"recovered");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 1);

        // A new grant may rebind the same destination on a silently broken source.
        counts.bad_source.store(true, Ordering::Relaxed);
        counts.rotate.store(true, Ordering::Relaxed);
        timeout(Duration::from_secs(2), counts.alternate.notified())
            .await
            .expect("try another assigned source under the new grant");
        counts.reflected.notified().await;
        assert!(left.try_send(b"rotated"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"rotated");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 2);

        // Lose both the maintenance check and its retry. Work must already
        // be framed while the driver waits for that second response.
        for _ in 0..2 {
            counts.miss_echo.store(true, Ordering::Relaxed);
            counts.missed.notified().await;
        }
        assert!(left.try_send(b"framed"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"framed");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 2);
        assert!(left.carrier().replace(None).await);
        counts.retired.notified().await;
        assert!(left.try_send(b"withdrawn"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"withdrawn");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 2);
    })
    .await;
}

#[tokio::test]
async fn a_framed_fallback_expires_on_udp_recovery_rotation_or_withdrawal() {
    verified_leg(false, 80, async |left, _, counts| {
        let (send, mut signals) = tokio::sync::mpsc::channel(2);
        left.on_framed_fallback(move |event| assert!(send.try_send(event).is_ok()));

        counts.blackhole.store(true, Ordering::Release);
        let recovered = signals.recv().await.unwrap();
        assert!(recovered.is_current());
        counts.blackhole.store(false, Ordering::Release);
        counts.reflected.notified().await;
        assert!(!recovered.is_current());

        counts.blackhole.store(true, Ordering::Release);
        let rotated = signals.recv().await.unwrap();
        assert!(rotated.is_current());
        counts.rotate.store(true, Ordering::Release);
        counts.rebound.notified().await;
        assert!(!rotated.is_current());
        counts.blackhole.store(false, Ordering::Release);
        counts.reflected.notified().await;

        counts.blackhole.store(true, Ordering::Release);
        let withdrawn = signals.recv().await.unwrap();
        assert!(withdrawn.is_current());
        assert!(left.carrier().replace(None).await);
        assert!(!withdrawn.is_current());
        assert!(signals.try_recv().is_err());
    })
    .await;
}

#[tokio::test]
async fn idle_loss_stops_checks_and_new_work_wakes_the_same_leg() {
    verified_leg(false, 100, async |left, right, counts| {
        counts.blackhole.store(true, Ordering::Relaxed);
        counts.wait_for_losses(4).await;
        // The last attempt starts six ticks into the round. Even the old
        // maximum backoff would have sent again during this quiet window.
        assert!(
            timeout(Duration::from_millis(1300), counts.wait_for_losses(5))
                .await
                .is_err()
        );
        assert_eq!(counts.unanswered.load(Ordering::Relaxed), 1);
        counts.blackhole.store(false, Ordering::Relaxed);
        assert!(right.try_send(b"wake"));
        assert_eq!(left.recv().await.unwrap().as_ref(), b"wake");
        counts.reflected.notified().await;
        assert!(left.try_send(b"resumed"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"resumed");
        assert_eq!(counts.sent.load(Ordering::Relaxed), 1);
    })
    .await;
}

#[tokio::test]
async fn quiet_receiver_switches_return_path_and_late_frames_do_not_undo_recovery() {
    verified_leg(false, 300, async |left, right, counts| {
        counts.short_return.store(true, Ordering::Relaxed);
        counts.wait_for_return_loss().await;
        assert!(right.try_send(b"quiet"));
        assert_eq!(left.recv().await.unwrap().as_ref(), b"quiet");
        assert_eq!(counts.received.load(Ordering::Relaxed), 0);
        counts.short_return.store(false, Ordering::Relaxed);
        counts.reflected.notified().await;
        assert!(left.try_send(b"udp"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"udp");
        counts.frame_once.store(true, Ordering::Relaxed);
        assert!(left.try_send(b"framed once"));
        assert_eq!(right.recv().await.unwrap().as_ref(), b"framed once");
        assert!(right.try_send(b"restored"));
        assert_eq!(left.recv().await.unwrap().as_ref(), b"restored");
        assert_eq!(counts.received.load(Ordering::Relaxed), 1);
    })
    .await;
}

#[tokio::test]
async fn hostname_udp_resolves_both_families_with_a_proxied_websocket() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    let server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [52; 32]);
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [53; 32]);
    let localhost: Vec<_> = tokio::net::lookup_host(("localhost", 0))
        .await
        .unwrap()
        .collect();
    for bind in [loopback_v4(), "[::1]:0".parse().unwrap()] {
        if bind.is_ipv6()
            && (!localhost.contains(&bind) || std::net::UdpSocket::bind(bind).is_err())
        {
            continue;
        }
        timeout(TEST_TIMEOUT, async {
            let (fixture, dialer) = super::packet_fixture::PacketFixture::secure_udp(
                server.identity(),
                peer.identity(),
                Some(bind),
            )
            .await;
            let proxy = TcpListener::bind(loopback_v4()).await.unwrap();
            let dest = fixture.saved.local_addr().unwrap();
            let proxied = dialer.clone().with_proxy(
                reqwest::Proxy::https(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
            );
            let tunnel = tokio::spawn(async move {
                let (mut caller, _) = proxy.accept().await.unwrap();
                let mut header = Vec::new();
                while !header.ends_with(b"\r\n\r\n") {
                    assert!(header.len() < 4096);
                    header.push(caller.read_u8().await.unwrap());
                }
                assert!(header.starts_with(format!("CONNECT {dest} ").as_bytes()));
                let mut relay = TcpStream::connect(dest).await.unwrap();
                caller.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut caller, &mut relay).await;
            });
            let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT);
            let caller = PacketDialer::new(&proxied, &fixture.address, TEST_TIMEOUT)
                .with_udp_check_interval(Duration::from_millis(150));
            let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &server).await;
            let (left, mut right) =
                tokio::try_join!(caller.join(&peer, server.fingerprint()), async {
                    packets.accept(&server, wait.reach().await.unwrap()).await
                })
                .unwrap();
            let mut sockets = SharedSockets::default();
            let addr = fixture.udp.unwrap();
            let (_endpoint, _routes, port) = sockets
                .open(
                    std::net::UdpSocket::bind(bind).unwrap(),
                    None,
                    None,
                    move |_, to| to == addr,
                )
                .unwrap();
            let counts = Arc::new(Traffic::default());
            assert!(left.carrier().replace(Some(observe(&port, &counts))).await);
            assert!(left.try_send(b"synthetic packet"));
            assert_eq!(right.recv().await.unwrap().as_ref(), b"synthetic packet");
            assert_eq!(counts.sent.load(Ordering::Relaxed), 1);
            assert!(left.carrier().replace(None).await);
            assert!(left.try_send(b"framed"));
            assert_eq!(right.recv().await.unwrap().as_ref(), b"framed");
            assert_eq!(counts.sent.load(Ordering::Relaxed), 1);
            drop((left, right, wait));
            tunnel.abort();
            fixture.listener.abort();
            fixture.relay.shutdown().await.unwrap();
        })
        .await
        .unwrap();
    }
}

struct LiveLeg {
    carrier: shaman_pairing::relay::PacketCarrier,
    port: Port,
    traffic: Arc<Traffic>,
}

struct RelayJoins<'a> {
    packets: PacketDialer<'a>,
    wait: shaman_pairing::relay::PacketWait,
    server: &'a IdentitySigner,
    peer: &'a IdentitySigner,
}

impl RelayJoins<'_> {
    async fn open(&mut self) -> (PacketLeg, PacketLeg) {
        tokio::try_join!(
            self.packets.join(self.peer, self.server.fingerprint()),
            async {
                self.packets
                    .accept(self.server, self.wait.reach().await.unwrap())
                    .await
            }
        )
        .unwrap()
    }
}

struct Subscription<'a> {
    joins: RelayJoins<'a>,
    serving: &'a shaman_quic::packet::PacketRoutes,
    harness: &'a RealPairingHarness,
    fixture: &'a super::packet_fixture::PacketFixture,
    peer: Fingerprint,
    conn: &'a H3PairingConnection,
    updates: Box<
        shaman_pairing::PairingUpdateStream<
            shaman_pairing::compression::Gunzipped<shaman_quic::H3PairingAnswerBody>,
        >,
    >,
    viewer: Arc<shaman_quic::DirectH3Carrier>,
    demand: shaman_pairing::PacketDemand,
    caller: LiveLeg,
    server: LiveLeg,
}

impl Subscription<'_> {
    async fn usage_update(&mut self) {
        self.harness
            .update_peer(
                self.peer,
                UpdatePeerRequest::holding([PeerCapability::UsageRead]),
            )
            .await;
        assert_eq!(
            self.updates.next().await.unwrap().grant.capabilities,
            Some(vec![PeerCapability::UsageRead])
        );
    }
}

async fn health(conn: &H3PairingConnection) {
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
}

async fn with_subscription(
    check_interval: Duration,
    size_recheck: Duration,
    run: impl AsyncFnOnce(Subscription<'_>),
) {
    let harness = RealPairingHarness::start("packet-udp").await;
    let signer = harness.seam.identity_signer().await.unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [42; 32]);
    harness
        .enroll_peer_over_h3(
            &Endpoint::client(loopback_v4()).unwrap(),
            &peer,
            PeerGrantPreset::Full.grant(),
            "fixture",
        )
        .await;
    let (fixture, dialer) =
        super::packet_fixture::PacketFixture::secure(signer.identity(), peer.identity()).await;
    let addr = fixture.udp.unwrap();
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT);
    let packets = packets
        .with_udp_check_interval(check_interval)
        .with_udp_size_recheck(size_recheck);
    let mut joins = RelayJoins {
        wait: super::packet_fixture::wait_at(&fixture.relay, &packets, &signer).await,
        packets,
        server: &signer,
        peer: &peer,
    };
    let (left, right) = joins.open().await;
    let tls = QuicTlsServerConfig::new(
        &signer,
        harness.seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let bind = |ports: &mut SharedSockets, config| {
        ports
            .open(
                std::net::UdpSocket::bind(loopback_v4()).unwrap(),
                None,
                config,
                move |_, to| to == addr,
            )
            .unwrap()
    };
    let mut a = SharedSockets::default();
    let mut b = SharedSockets::default();
    let (client, calling, caller) = bind(&mut a, None);
    let (server, serving, served) = bind(&mut b, Some(tls.clone().into_noq_server_config()));
    let handle = H3PairingServer::start(
        server,
        tls,
        harness.admission.clone(),
        Arc::new(RealServingBinder {
            seam: harness.seam.clone(),
        }),
        H3PairingServerConfig::default()
            .with_address_validation(QuicAddressValidationPolicy::RequireValidatedOrRetry)
            .with_packet_routes(serving.clone()),
    )
    .unwrap();
    let call = left.carrier();
    let serve = right.carrier();
    let c = Arc::new(Traffic::default());
    let s = Arc::new(Traffic::default());
    assert!(call.replace(Some(observe(&caller, &c))).await);
    assert!(serve.replace(Some(observe(&served, &s))).await);
    c.drop_first.store(true, Ordering::Relaxed);
    let _incoming = serving.install(right).unwrap();
    let outgoing = calling.install(left).unwrap();
    let target = H3PairingDialTarget::new(
        &client,
        harness.server_pin,
        &peer,
        outgoing.route().tuple.remote(),
    )
    .with_config(H3PairingClientConfig::default().with_packet_routes(calling.clone()));
    let (conn, _) = H3PairingClient::connect_authenticated(&target)
        .await
        .unwrap();
    assert!(handle.snapshot().total_retry_sent > 0);
    assert!(c.full.load(Ordering::Relaxed) >= 3);
    let id = conn.stable_id();
    let H3UpdatesOpenOutcome::Stream(mut updates) = conn.open_updates().await.unwrap() else {
        panic!()
    };
    updates.next().await.unwrap();
    let viewer = shaman_quic::DirectH3Carrier::new(conn.clone());
    let demand = shaman_pairing::PacketDemand {
        relay: Some(fixture.address.clone()),
        ways: super::packet_application::test_joins(&peer),
        server: harness.server_pin,
        upgrades: false,
        standby: RelayStandby::Disabled,
        foreground: true,
        network: 1,
        observations: Default::default(),
        changes: Arc::new(tokio::sync::watch::Sender::new(0)),
    };
    viewer.set_packet_demand(demand.clone());
    // This fixture owns its ports. Don't start actual direct traversal.
    assert!(viewer.start_traversal(Default::default(), |_| std::future::pending()));
    run(Subscription {
        joins,
        serving: &serving,
        harness: &harness,
        fixture: &fixture,
        peer: peer.fingerprint(),
        conn: &conn,
        updates,
        viewer,
        demand,
        caller: LiveLeg {
            carrier: call,
            port: caller,
            traffic: c,
        },
        server: LiveLeg {
            carrier: serve,
            port: served,
            traffic: s,
        },
    })
    .await;
    assert_eq!(id, conn.stable_id());
    assert_eq!(fixture.relay.workload_metrics().unwrap().active_joins, 1);
    drop((conn, outgoing, _incoming));
    handle.shutdown_abrupt().await;
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
    harness.shutdown().await;
}

pub(super) async fn exercise(linux_mtu: bool) {
    with_subscription(
        Duration::from_millis(260),
        Duration::from_millis(220),
        async |sub| transitions(sub, linux_mtu).await,
    )
    .await;
}

async fn transitions(mut sub: Subscription<'_>, _linux_mtu: bool) {
    let conn = sub.conn;
    let id = conn.stable_id();
    let (call, serve) = (&sub.caller.carrier, &sub.server.carrier);
    let (c, s) = (&sub.caller.traffic, &sub.server.traffic);
    for (i, (left, right)) in [
        (true, true),
        (false, true),
        (false, false),
        (true, false),
        (true, true),
        (true, true),
        (true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let start = std::time::Instant::now();
        match i {
            0 => (),
            1 => {
                c.blackhole.store(true, Ordering::Relaxed);
                c.wait_for_losses(3).await;
                // Establish framed ingress before measuring replies.
                conn.check_health().await.unwrap();
            }
            2 => assert!(serve.replace(None).await),
            3 => {
                // Rotate while suspect. New keys still need their own full proof.
                c.standby.store(true, Ordering::Relaxed);
                c.rotate.store(true, Ordering::Relaxed);
                c.rebound.notified().await;
                c.wait_for_losses(6).await;
                // No further check once the round closes on an inactive leg.
                assert!(
                    timeout(Duration::from_millis(850), c.wait_for_losses(7))
                        .await
                        .is_err()
                );
                c.standby.store(false, Ordering::Relaxed);
                sub.demand.upgrades = true;
                sub.viewer.set_packet_demand(sub.demand.clone());
                timeout(Duration::from_secs(2), c.rebound.notified())
                    .await
                    .expect("app demand wakes idle recovery");
                // Drain the last successful observation before restoring the link.
                c.reflected.notified().await;
                c.blackhole.store(false, Ordering::Relaxed);
                c.reflected.notified().await;
            }
            4 => assert!(serve.replace(Some(observe(&sub.server.port, s))).await),
            6 => {
                // A reduced MTU on just the return path still passes small echoes.
                // A replacement has dropped the original observer already.
                s.retired.notified().await;
                if _linux_mtu {
                    #[cfg(feature = "test-support")]
                    super::nat_lab::reject_oversized_return(serve, sub.fixture.udp.unwrap()).await;
                } else {
                    s.short_return.store(true, Ordering::Relaxed);
                    s.wait_for_return_loss().await;
                }
            }
            _ => {
                assert!(serve.replace(Some(observe(&sub.server.port, s))).await);
                assert!(call.replace(Some(observe(&sub.caller.port, c))).await);
            }
        }
        let counts = || {
            [c, s].map(|leg| {
                [
                    leg.sent.load(Ordering::Relaxed),
                    leg.received.load(Ordering::Relaxed),
                ]
            })
        };
        let before = counts();
        let cap = if i % 2 == 0 {
            PeerCapability::SessionsRead
        } else {
            PeerCapability::UsageRead
        };
        sub.harness
            .update_peer(sub.peer, UpdatePeerRequest::holding([cap]))
            .await;
        let load = async {
            for result in futures_util::future::join_all((0..8).map(|_| conn.check_health())).await
            {
                assert!(matches!(
                    result.unwrap(),
                    H3HealthCheckOutcome::Compatible(_)
                ));
            }
        };
        let (update, control) = tokio::join!(
            async {
                let update = sub.updates.next().await;
                (update, start.elapsed().as_micros())
            },
            async {
                load.await;
                start.elapsed().as_micros()
            }
        );
        let (update, output) = update;
        eprintln!("transition-{i} control_us={control} output_us={output}");
        assert_eq!(update.unwrap().grant.capabilities, Some(vec![cap]));
        for ((old, new), enabled) in before.into_iter().zip(counts()).zip([left, right]) {
            for (a, b) in old.into_iter().zip(new) {
                assert_eq!(b > a, enabled, "transition {i}, counts {old:?} -> {new:?}");
            }
        }
        assert_eq!(id, conn.stable_id());
        assert_eq!(
            sub.fixture.relay.workload_metrics().unwrap().active_joins,
            1
        );
    }
    // Interrupt the remaining UDP leg while issuing real work.
    c.blackhole.store(true, Ordering::Relaxed);
    let interrupted = std::time::Instant::now();
    let (output, control) = tokio::join!(
        async {
            sub.usage_update().await;
            interrupted.elapsed().as_micros()
        },
        async {
            health(conn).await;
            interrupted.elapsed().as_micros()
        }
    );
    eprintln!("active-loss control_us={control} output_us={output}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automatic_udp_withdrawal_and_listener_loss_preserve_authenticated_health() {
    automatic_udp(None, check_withdrawal).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_open_after_udp_retirement_requests_fresh_reflection_on_the_same_relay() {
    automatic_udp(None, check_resume).await;
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ipv6_punch_keeps_the_reflected_tuple_and_wildcard_listener() {
    if std::net::UdpSocket::bind("[::1]:0").is_ok()
        && tokio::net::lookup_host(("localhost", 0))
            .await
            .unwrap()
            .any(|a| a.is_ipv6())
    {
        shaman_pairing::traversal::enable_history();
        automatic_udp(Some("[::1]:0".parse().unwrap()), check_ipv6).await;
    }
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ipv4_punch_over_websocket_started_client_promotes_to_punched_direct() {
    shaman_pairing::traversal::enable_history();
    automatic_udp_with_mode(AutomaticMode::Ipv4Detached, check_ipv4_detached).await;
}

use shaman_pairing::CustomCarrier;
use shaman_quic::packet::{PacketPath, PacketRoutes};

struct AutomaticPair<'a> {
    harness: &'a RealPairingHarness,
    fixture: &'a super::packet_fixture::PacketFixture,
    peer: &'a IdentitySigner,
    conn: H3PairingConnection,
    incoming: PacketPath,
    outgoing: PacketPath,
    serving: PacketRoutes,
    udp: shaman_pairing::relay::PacketCarrier,
    #[cfg(feature = "test-support")]
    endpoints: Option<(SocketAddr, SocketAddr)>,
}

#[cfg(feature = "test-support")]
fn attach_v6(routes: &PacketRoutes) -> SocketAddr {
    let socket = std::net::UdpSocket::bind("[::]:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    routes.attach_listener(socket).unwrap();
    routes.set_test_sources(
        "2001:db8::1".parse().unwrap(),
        vec![std::net::Ipv6Addr::LOCALHOST],
    );
    (std::net::Ipv6Addr::LOCALHOST, port).into()
}

#[cfg(feature = "test-support")]
fn attach_v4_client(routes: &PacketRoutes) -> SocketAddr {
    let socket = std::net::UdpSocket::bind(loopback_v4()).unwrap();
    let addr = socket.local_addr().unwrap();
    routes.attach_listener(socket).unwrap();
    // Enable loopback reflection acceptance in tests; IPv6 test sources are
    // never applied to IPv4 sockets.
    routes.set_test_sources("2001:db8::1".parse().unwrap(), vec![]);
    addr
}

#[cfg(feature = "test-support")]
fn attach_dual_stack_or_v4_server(routes: &PacketRoutes) -> SocketAddr {
    let socket = std::net::UdpSocket::bind("[::]:0")
        .ok()
        .and_then(|s| {
            let sock_ref = socket2::SockRef::from(&s);
            let _ = sock_ref.set_only_v6(false);
            sock_ref.only_v6().ok().filter(|v6| !*v6).map(|_| s)
        })
        .unwrap_or_else(|| std::net::UdpSocket::bind(loopback_v4()).unwrap());
    let port = socket.local_addr().unwrap().port();
    routes.attach_listener(socket).unwrap();
    routes.set_test_sources("2001:db8::1".parse().unwrap(), vec![]);
    (std::net::Ipv4Addr::LOCALHOST, port).into()
}

#[derive(Clone, Copy)]
enum AutomaticMode {
    Default,
    #[cfg(feature = "test-support")]
    Ipv6(SocketAddr),
    #[cfg(feature = "test-support")]
    Ipv4Detached,
}

async fn automatic_udp(relay: Option<SocketAddr>, check: impl AsyncFnOnce(AutomaticPair<'_>)) {
    let mode = match relay {
        None => AutomaticMode::Default,
        #[cfg(feature = "test-support")]
        Some(addr) => AutomaticMode::Ipv6(addr),
        #[cfg(not(feature = "test-support"))]
        Some(_) => AutomaticMode::Default,
    };
    automatic_udp_with_mode(mode, check).await;
}

async fn automatic_udp_with_mode(mode: AutomaticMode, check: impl AsyncFnOnce(AutomaticPair<'_>)) {
    let relay = match mode {
        AutomaticMode::Default => None,
        #[cfg(feature = "test-support")]
        AutomaticMode::Ipv6(addr) => Some(addr),
        #[cfg(feature = "test-support")]
        AutomaticMode::Ipv4Detached => None,
    };
    timeout(TEST_TIMEOUT, async {
        let harness = RealPairingHarness::start("packet-udp").await;
        let signer = harness.seam.identity_signer().await.unwrap();
        let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [42; 32]);
        harness
            .enroll_peer_over_h3(
                &Endpoint::client(loopback_v4()).unwrap(),
                &peer,
                PeerGrantPreset::Full.grant(),
                "fixture",
            )
            .await;
        let (fixture, dialer) = super::packet_fixture::PacketFixture::secure_udp(
            signer.identity(),
            peer.identity(),
            relay,
        )
        .await;
        let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT)
            // The relay allows eight echo inputs per second, two per round
            // trip. Include the initial validation even on a busy runner.
            .with_udp_check_interval(Duration::from_millis(350));
        let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &signer).await;
        let (left, right) = tokio::try_join!(packets.join(&peer, harness.server_pin), async {
            packets.accept(&signer, wait.reach().await.unwrap()).await
        })
        .unwrap();
        let tls = QuicTlsServerConfig::new(
            &signer,
            harness.seam.client_eligibility(),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();

        let (client, calling) = PacketRoutes::websocket(None).unwrap();
        let (server, serving) =
            PacketRoutes::websocket(Some(tls.clone().into_noq_server_config())).unwrap();

        if matches!(mode, AutomaticMode::Default) {
            serving
                .attach_listener(std::net::UdpSocket::bind(loopback_v4()).unwrap())
                .unwrap();
        }
        #[cfg(feature = "test-support")]
        let endpoints = match mode {
            AutomaticMode::Default => None,
            AutomaticMode::Ipv6(_) => Some((attach_v6(&calling), attach_v6(&serving))),
            AutomaticMode::Ipv4Detached => Some((
                attach_v4_client(&calling),
                attach_dual_stack_or_v4_server(&serving),
            )),
        };
        let (binder, _cut) = harness.seam.multipath_h3_binder();
        let handle = H3PairingServer::start(
            server,
            tls,
            harness.admission.clone(),
            Arc::new(binder),
            H3PairingServerConfig::default().with_packet_routes(serving.clone()),
        )
        .unwrap();
        let incoming = serving.install(right).unwrap();
        let udp = left.carrier();
        let outgoing = calling.install(left).unwrap();
        let target = H3PairingDialTarget::new(
            &client,
            harness.server_pin,
            &peer,
            outgoing.route().tuple.remote(),
        )
        .with_config(H3PairingClientConfig::default().with_packet_routes(calling));
        let (conn, health) = H3PairingClient::connect_authenticated(&target)
            .await
            .unwrap();

        if matches!(mode, AutomaticMode::Default) {
            assert!(
                !health
                    .transport_support
                    .contains(shaman_pairing::TransportFeature::DirectProbes),
                "loopback reflection is ineligible"
            );
        }
        check(AutomaticPair {
            harness: &harness,
            fixture: &fixture,
            peer: &peer,
            conn,
            incoming,
            outgoing,
            serving,
            udp,
            #[cfg(feature = "test-support")]
            endpoints,
        })
        .await;
        drop(wait);
        handle.shutdown_abrupt().await;
        fixture.listener.abort();
        fixture.relay.shutdown().await.unwrap();
        harness.shutdown().await;
    })
    .await
    .unwrap_or_else(|_| panic!("{}", shaman_pairing::traversal::history()));
}

#[cfg(feature = "test-support")]
async fn check_ipv6(pair: AutomaticPair<'_>) {
    let AutomaticPair {
        harness,
        fixture,
        peer,
        conn,
        incoming,
        outgoing,
        serving,
        endpoints,
        ..
    } = pair;
    let (local, server_addr) = endpoints.unwrap();
    let server = incoming.server().unwrap();
    while !server.can_respond() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Simulate address withdrawal on a checked serving leg. Keep the
    // wildcard listener, and require a fresh echo before punching.
    serving.set_test_sources(std::net::Ipv6Addr::LOCALHOST, vec![]);
    server.fail_test_source_sends().unwrap();
    timeout(Duration::from_secs(2), server.probe_readiness_changed(true))
        .await
        .expect("withdraw the stale observation");
    timeout(
        Duration::from_secs(2),
        server.probe_readiness_changed(false),
    )
    .await
    .expect("revalidate on the same grant and socket");
    let carrier = shaman_quic::DirectH3Carrier::with_test_packet(conn.clone(), outgoing);
    let observations = shaman_pairing::network_report::NetworkObservations::default();
    observations.network_changed(1);
    carrier.set_packet_demand(shaman_pairing::PacketDemand {
        relay: Some(fixture.address.clone()),
        ways: super::packet_application::test_joins(peer),
        server: harness.server_pin,
        upgrades: true,
        standby: RelayStandby::Proactive,
        foreground: true,
        network: 1,
        observations: observations.clone(),
        changes: Arc::new(tokio::sync::watch::Sender::new(0)),
    });
    while !carrier.has_validated_backup() || !server.primary().borrow().is_punched_direct() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let report = || observations.snapshot(harness.server_pin);
    timeout(Duration::from_millis(1200), async {
        while !report().ipv6.full_size {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a full-size authenticated echo reaches local details");
    assert!(report().ipv6.reflected);
    assert_eq!(report().ipv6.mapping_varies, None);
    assert_eq!(report().ipv4, Default::default());
    assert_eq!(
        report().ipv6.direct,
        Some(shaman_protocol::connectivity::DirectProbe::Validated)
    );
    let other = Endpoint::client("[::1]:0".parse().unwrap()).unwrap();
    let direct = H3PairingDialTarget::new(&other, harness.server_pin, peer, server_addr);
    let (independent, _) = H3PairingClient::connect_authenticated(&direct)
        .await
        .unwrap();
    for connection in [&conn, &independent, &conn] {
        assert!(matches!(
            connection.check_health().await.unwrap(),
            H3HealthCheckOutcome::Compatible(_)
        ));
    }
    let snapshot = server.snapshot().await.unwrap();
    let path = snapshot.active_primary.unwrap();
    let remote = snapshot.routes.iter().find(|r| r.path_id == path).unwrap();
    assert!(remote.owner.is_punched_direct());
    assert_eq!(
        remote.tuple,
        noq::FourTuple::new(local, Some(server_addr.ip()))
    );
    let opened = conn.paths().unwrap().handle.snapshot().await.unwrap();
    let selected = opened.routes.iter().find(|r| r.path_id == path).unwrap();
    assert_eq!(
        selected.tuple,
        noq::FourTuple::new(server_addr, Some(local.ip())),
        "pin the source before QUIC sends the first challenge"
    );
    let tuple = conn
        .quic_connection()
        .path(path)
        .unwrap()
        .network_path()
        .unwrap();
    assert_eq!(tuple, noq::FourTuple::new(server_addr, Some(local.ip())));
}

#[cfg(feature = "test-support")]
async fn check_ipv4_detached(pair: AutomaticPair<'_>) {
    let AutomaticPair {
        harness,
        fixture,
        peer,
        conn,
        incoming,
        outgoing,
        ..
    } = pair;
    let server = incoming.server().unwrap();
    while !server.can_respond() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let carrier = shaman_quic::DirectH3Carrier::with_test_packet(conn.clone(), outgoing);
    let observations = shaman_pairing::network_report::NetworkObservations::default();
    observations.network_changed(1);
    carrier.set_packet_demand(shaman_pairing::PacketDemand {
        relay: Some(fixture.address.clone()),
        ways: super::packet_application::test_joins(peer),
        server: harness.server_pin,
        upgrades: true,
        standby: RelayStandby::Proactive,
        foreground: true,
        network: 1,
        observations: observations.clone(),
        changes: Arc::new(tokio::sync::watch::Sender::new(0)),
    });
    while !carrier.has_validated_backup() || !server.primary().borrow().is_punched_direct() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
    let snapshot = server.snapshot().await.unwrap();
    let path = snapshot.active_primary.unwrap();
    let remote = snapshot.routes.iter().find(|r| r.path_id == path).unwrap();
    assert!(remote.owner.is_punched_direct());
}

async fn check_resume(pair: AutomaticPair<'_>) {
    let AutomaticPair {
        harness,
        fixture,
        peer,
        conn,
        udp,
        ..
    } = pair;
    let carrier = shaman_quic::DirectH3Carrier::new(conn.clone());
    let observations = shaman_pairing::network_report::NetworkObservations::default();
    observations.network_changed(1);
    let mut demand = shaman_pairing::PacketDemand {
        relay: Some(fixture.address.clone()),
        ways: super::packet_application::test_joins(peer),
        server: harness.server_pin,
        upgrades: false,
        standby: RelayStandby::Disabled,
        foreground: true,
        network: 1,
        observations: observations.clone(),
        changes: Arc::new(tokio::sync::watch::Sender::new(0)),
    };
    carrier.set_packet_demand(demand.clone());
    let verified = async || {
        while carrier.local_relay_udp() != Some(true) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(2), verified())
        .await
        .expect("initial UDP verification");
    // Withdraw the port before the app opens. The QUIC connection survives on
    // WebSocket and the same network becomes eligible for traversal.
    assert!(udp.replace(None).await);
    assert_eq!(carrier.local_relay_udp(), Some(false));
    demand.upgrades = true;
    carrier.set_packet_demand(demand);
    timeout(Duration::from_secs(2), verified())
        .await
        .expect("app demand must restart retired UDP");
    assert!(observations.snapshot(harness.server_pin).ipv4.full_size);
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
}

async fn check_withdrawal(pair: AutomaticPair<'_>) {
    let AutomaticPair {
        harness,
        fixture,
        peer,
        conn,
        incoming,
        serving,
        ..
    } = pair;
    let carrier = shaman_quic::DirectH3Carrier::new(conn.clone());
    let check = async |joining: usize, serving: usize| {
        loop {
            assert!(matches!(
                conn.check_health().await.unwrap(),
                H3HealthCheckOutcome::Compatible(_)
            ));
            let status: serde_json::Value = serde_json::from_str(
                &shaman_relay::status(&fixture._dir.path().join("relay.db"), true)
                    .await
                    .unwrap(),
            )
            .unwrap();
            if status["udp"]["last_data_from"]
                == serde_json::json!({"joining":joining,"serving":serving})
                && carrier.local_relay_udp() == Some(joining == 1)
            {
                let expected = if serving == 1 {
                    shaman_protocol::RelayLegCarrier::Udp
                } else {
                    shaman_protocol::RelayLegCarrier::WebSocket
                };
                if harness.list_peers().await[0]
                    .active_paths
                    .iter()
                    .any(|path| {
                        path.kind == shaman_protocol::ServingPathKind::RelayQuic
                            && path.this_device_carrier == Some(expected)
                            && path.remote_carrier.is_none()
                    })
                {
                    return status;
                }
            }
            // Leave the packet pump a chance to take the shard between
            // status reads and health requests.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    check(1, 1).await;
    let server_paths = incoming.server().unwrap();
    let serving_udp = server_paths.relay_udp(incoming.route().owner).unwrap();
    assert!(*serving_udp.borrow());
    #[cfg(feature = "test-support")]
    let mut updates = {
        use shaman_pairing::{TransportFeature::DirectProbes, probes::PATH};
        let H3UpdatesOpenOutcome::Stream(mut updates) = conn.open_updates().await.unwrap() else {
            panic!()
        };
        let initial = updates.next().await.unwrap();
        assert!(!initial.transport_support.contains(DirectProbes));
        server_paths
            .stage_test_reflection("192.0.2.5:4001".parse().unwrap())
            .unwrap();
        let ready = timeout(Duration::from_secs(2), updates.next())
            .await
            .expect("announce a staged reflection")
            .unwrap();
        assert!(ready.transport_support.contains(DirectProbes));
        assert_eq!(initial.grant, ready.grant);
        let H3HealthCheckOutcome::Compatible(health) = conn.check_health().await.unwrap() else {
            panic!()
        };
        assert!(health.transport_support.contains(DirectProbes));

        let ask = async |body: &'static [u8]| {
            let request = Request::post(PATH)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from_static(body)))
                .unwrap();
            conn.send_pairing_request(request).await.unwrap().status()
        };
        assert_eq!(ask(b"{").await, StatusCode::BAD_REQUEST);
        assert_eq!(ask(b"{}").await, StatusCode::NOT_FOUND);
        assert!(
            server_paths.can_respond(),
            "invalid requests must not consume the staged reflection"
        );
        assert!(server_paths.probe_owner().is_none());

        // Invalid input must not replace a responder already owned by this connection.
        let sockets = SharedSockets::default();
        let owner = Arc::new(Mutex::new(sockets.probes(
            peer.fingerprint(),
            harness.server_pin,
            || true,
        )));
        server_paths.attach_probes(&owner).unwrap();
        assert_eq!(ask(b"{").await, StatusCode::BAD_REQUEST);
        assert!(Arc::ptr_eq(&owner, &server_paths.probe_owner().unwrap()));
        assert!(server_paths.can_respond());
        updates
    };
    serving.detach_listener();
    assert!(
        !*serving_udp.borrow(),
        "detach synchronously retires the shared leg"
    );
    #[cfg(feature = "test-support")]
    assert!(
        !timeout(Duration::from_secs(2), updates.next())
            .await
            .expect("withdraw probe support after detach")
            .unwrap()
            .transport_support
            .contains(shaman_pairing::TransportFeature::DirectProbes)
    );
    timeout(Duration::from_secs(4), check(1, 0))
        .await
        .expect("one shared leg withdrawn");
    fixture.listener.abort();
    let report = check(0, 0).await;
    assert_eq!(report["udp"]["validation"], "degraded");
    assert_eq!(report["packet_associations"], 1);
}
