use super::*;

#[tokio::test]
async fn only_a_fresh_authenticated_answer_returns_a_candidate() {
    let mut a = Fixture::new("127.0.0.1:0");
    let mut b = Fixture::new("127.0.0.1:0");
    let start = Instant::now();
    let offer = a.session.begin(start).unwrap();
    assert!(a.session.tick(start).is_none());
    let ready = b.session.accept(offer.clone(), start, || true).unwrap();
    assert!(b.session.accept(offer, start, || true).is_none());
    assert!(a.session.finish(ready, start));
    a.session.tick(start).unwrap();
    let challenge = b.recv().await;
    // Direction reflection and forged replies cannot finish an attempt.
    assert!(a.session.receive(&challenge, start).is_none());
    assert!(b.session.receive(&challenge, start).is_none());
    assert!(b.session.receive(&challenge, start).is_none());
    let mut reply = a.recv().await;
    reply.bytes[3] ^= 1;
    assert!(a.session.receive(&reply, start).is_none());
    reply.bytes[3] ^= 1;
    assert_eq!(a.session.receive(&reply, start), Some(b.addr));
    assert!(a.session.receive(&reply, start).is_none());
    assert!(a.session.tick(start).is_none());
}

struct Fixture {
    sockets: SharedSockets,
    session: Probes,
    port: Port,
    addr: SocketAddr,
    active: Arc<AtomicBool>,
    allowed: Arc<AtomicBool>,
    _endpoint: Endpoint,
    _routes: PacketRoutes,
}

impl Fixture {
    fn new(bind: &str) -> Self {
        let mut sockets = SharedSockets::default();
        let active = Arc::new(AtomicBool::new(true));
        let allowed = Arc::new(AtomicBool::new(true));
        let live = active.clone();
        let route = allowed.clone();
        let mut session = sockets.probes(
            Fingerprint::from_bytes([1; 32]),
            Fingerprint::from_bytes([2; 32]),
            move || live.load(Ordering::Acquire),
        );
        session.loopback = true;
        let udp = UdpSocket::bind(bind).unwrap();
        let addr = udp.local_addr().unwrap();
        let (endpoint, routes, port) = sockets
            .open(udp, None, None, move |_, _| route.load(Ordering::Acquire))
            .unwrap();
        assert!(session.stage(port.reflected(addr).unwrap(), Instant::now()));
        Self {
            sockets,
            session,
            port,
            addr,
            active,
            allowed,
            _endpoint: endpoint,
            _routes: routes,
        }
    }

    async fn recv(&mut self) -> Received {
        tokio::time::timeout(Duration::from_secs(2), self.port.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn expired_or_invalidated_sockets_cannot_start_from_a_late_reply() {
    for change in 0..5 {
        let mut a = Fixture::new("[::1]:0");
        let mut b = Fixture::new("[::1]:0");
        let mut now = Instant::now();
        let request = a.session.begin(now).unwrap();
        let reply = b.session.accept(request, now, || true).unwrap();
        match change {
            0 => now += WINDOW,
            1 => a.sockets.invalidate(),
            2 => {
                a.port.set_direct(false);
                a.port.set_direct(true);
            }
            3 => a.active.store(false, Ordering::Release),
            _ => a.allowed.store(false, Ordering::Release),
        }
        assert!(!a.session.finish(reply, now));
        assert!(a.session.tick(now).is_none());
    }
}

#[tokio::test]
async fn simultaneous_hairpin_attempts_are_paced_and_stop_on_a_cut() {
    for bind in ["127.0.0.1:0", "[::1]:0"] {
        let mut a = Fixture::new(bind);
        let mut b = Fixture::new(bind);
        let now = Instant::now();
        let request = a.session.begin(now).unwrap();
        let reply = b.session.accept(request, now, || true).unwrap();
        assert!(a.session.finish(reply, now));
        for round in 0..12 {
            let instant = now + PACE * round;
            for side in [&mut a, &mut b] {
                assert_eq!(side.session.tick(instant), Some(instant + PACE));
                assert_eq!(
                    side.session.tick(instant + Duration::from_millis(1)),
                    Some(instant + PACE)
                );
            }
            assert_eq!(a.recv().await.source, b.addr);
            assert_eq!(b.recv().await.source, a.addr);
        }
        assert!(
            b.session
                .tick(now + WINDOW - Duration::from_nanos(1))
                .is_some()
        );
        assert!(b.session.tick(now + WINDOW).is_none());
        a.allowed.store(false, Ordering::Release);
        assert!(
            a.session
                .tick(now + WINDOW - Duration::from_millis(1))
                .is_none()
        );
        a.allowed.store(true, Ordering::Release);
        assert!(a.session.tick(now + WINDOW).is_none());
        assert!(
            !a.session
                .stage(a.port.reflected(a.addr).unwrap(), now + WINDOW)
        );
    }
}

#[tokio::test]
async fn never_probe_disallowed_addresses_or_mix_networks() {
    let mut a = Fixture::new("127.0.0.1:0");
    let mut b = Fixture::new("[::1]:0");
    let now = Instant::now();
    assert!(!a.session.stage(b.port.reflected(b.addr).unwrap(), now));
    assert!(!a.session.stage(a.port.reflected(a.addr).unwrap(), now));
    a.session.loopback = false;
    for addr in [
        "127.0.0.1:1",
        "0.0.0.0:1",
        "169.254.0.1:1",
        "255.255.255.255:1",
        "224.0.0.1:1",
        "192.0.2.1:0",
    ] {
        let offer = ProbeOffer {
            attempt: [1; 16],
            ready: true,
            lifetime_ms: LIFETIME_MS,
            ipv4: Some(addr.parse().unwrap()),
            ..Default::default()
        };
        assert!(a.session.accept(offer, now, || true).is_none());
    }
    b.port.set_direct(false);
    assert!(b.port.reflected(b.addr).is_none());
    assert!(b.session.begin(now).is_none());
}

#[tokio::test]
async fn both_families_share_one_attempt_and_an_answer_stops_both() {
    let mut a = Fixture::new("127.0.0.1:0");
    let mut b = Fixture::new("127.0.0.1:0");
    let add_v6 = |side: &mut Fixture| {
        let udp = UdpSocket::bind("[::1]:0").unwrap();
        let addr = udp.local_addr().unwrap();
        let (endpoint, routes, port) = side.sockets.open(udp, None, None, |_, _| true).unwrap();
        assert!(
            side.session
                .stage(port.reflected(addr).unwrap(), Instant::now())
        );
        (endpoint, routes, port, addr)
    };
    let (_ae, _ar, mut a6, addr_a6) = add_v6(&mut a);
    let (_be, _br, mut b6, addr_b6) = add_v6(&mut b);
    let now = Instant::now();
    let offer = a.session.begin(now).unwrap();
    let answer = b.session.accept(offer, now, || true).unwrap();
    assert!(a.session.finish(answer, now));
    a.session.tick(now).unwrap();
    b.session.tick(now).unwrap();
    // Drop the first round on IPv4. Both IPv6 directions still succeed.
    assert_eq!(a.recv().await.source, b.addr);
    assert_eq!(b.recv().await.source, a.addr);
    tokio::time::timeout(Duration::from_secs(2), async {
        assert!(a.session.receive(&a6.recv().await.unwrap(), now).is_none());
        assert!(b.session.receive(&b6.recv().await.unwrap(), now).is_none());
        assert_eq!(
            a.session.receive(&a6.recv().await.unwrap(), now),
            Some(addr_b6)
        );
        assert_eq!(
            b.session.receive(&b6.recv().await.unwrap(), now),
            Some(addr_a6)
        );
    })
    .await
    .unwrap();
    assert!(a.session.tick(now + PACE).is_none());
    assert!(b.session.tick(now + PACE).is_none());
}
