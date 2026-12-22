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
    assert!(a.session.finish(ready, start).is_ok());
    a.session.tick(start).unwrap();
    let challenge = b.recv().await;
    // Direction reflection and forged replies cannot finish an attempt.
    assert!(a.session.receive(&challenge, start).is_none());
    assert!(b.session.receive(&challenge, start).is_none());
    let mut reply = a.recv().await;
    // Replay after the rate limit opens, so only the replay check can stop it.
    assert!(b.session.receive(&challenge, start + PACE).is_none());
    assert!(
        tokio::time::timeout(Duration::from_millis(10), a.port.recv())
            .await
            .is_err()
    );
    reply.bytes[3] ^= 1;
    assert!(a.session.receive(&reply, start).is_none());
    let path = &a.session.running.as_ref().unwrap().paths[0];
    assert_eq!(
        (path.received, path.auth_failed, path.authenticated),
        (1, 1, 0)
    );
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
        Self::with_timings(bind, ProbeTimings::default(), Instant::now())
    }

    fn with_timings(bind: &str, timings: ProbeTimings, now: Instant) -> Self {
        let mut sockets = SharedSockets::default();
        let active = Arc::new(AtomicBool::new(true));
        let allowed = Arc::new(AtomicBool::new(true));
        let live = active.clone();
        let route = allowed.clone();
        let mut session = sockets
            .probes(
                Fingerprint::from_bytes([1; 32]),
                Fingerprint::from_bytes([2; 32]),
                move || live.load(Ordering::Acquire),
            )
            .with_timings(timings)
            .unwrap();
        session.loopback = true;
        let udp = UdpSocket::bind(bind).unwrap();
        let addr = udp.local_addr().unwrap();
        let (endpoint, routes, port) = sockets
            .open(udp, None, None, move |_, _| route.load(Ordering::Acquire))
            .unwrap();
        assert!(session.stage(port.reflected(addr, now).unwrap(), now));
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
        assert!(a.session.finish(reply, now).is_err());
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
        assert!(a.session.finish(reply, now).is_ok());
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
        assert!(a.session.begin(now + WINDOW).is_none());
        assert!(a.session.stage(
            a.port.reflected(a.addr, now + WINDOW).unwrap(),
            now + WINDOW
        ));
    }
}

#[tokio::test]
async fn never_probe_disallowed_addresses_or_mix_networks() {
    let mut a = Fixture::new("127.0.0.1:0");
    let mut b = Fixture::new("[::1]:0");
    let now = Instant::now();
    assert!(!a.session.stage(b.port.reflected(b.addr, now).unwrap(), now));
    assert!(!a.session.stage(a.port.reflected(a.addr, now).unwrap(), now));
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
    assert!(b.port.reflected(b.addr, now).is_none());
    assert!(b.session.begin(now).is_none());
}

#[tokio::test]
async fn both_families_share_one_attempt_and_an_answer_stops_both() {
    let mut a = Fixture::new("127.0.0.1:0");
    let mut b = Fixture::new("127.0.0.1:0");
    let now = Instant::now();
    let add_v6 = |side: &mut Fixture| {
        let udp = UdpSocket::bind("[::1]:0").unwrap();
        let addr = udp.local_addr().unwrap();
        let (endpoint, routes, port) = side.sockets.open(udp, None, None, |_, _| true).unwrap();
        assert!(side.session.stage(port.reflected(addr, now).unwrap(), now));
        (endpoint, routes, port, addr)
    };
    let (_ae, _ar, mut a6, addr_a6) = add_v6(&mut a);
    let (_be, _br, mut b6, addr_b6) = add_v6(&mut b);
    let offer = a.session.begin(now).unwrap();
    let answer = b.session.accept(offer, now, || true).unwrap();
    assert!(a.session.finish(answer, now).is_ok());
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

#[tokio::test]
async fn shorter_offer_limits_the_responder_and_invalid_lifetimes_are_rejected() {
    let mut a = Fixture::new("127.0.0.1:0");
    let mut b = Fixture::new("127.0.0.1:0");
    let now = Instant::now();
    let mut request = a.session.begin(now).unwrap();
    for invalid in [0, LIFETIME_MS + 1] {
        request.lifetime_ms = invalid;
        assert!(b.session.accept(request.clone(), now, || true).is_none());
    }
    request.lifetime_ms = 1;
    assert!(b.session.accept(request, now, || true).is_some());
    let end = now + Duration::from_millis(1);
    assert_eq!(b.session.tick(now), Some(end));
    assert!(b.session.tick(end).is_none());
}

fn short_timings() -> ProbeTimings {
    ProbeTimings {
        window: Duration::from_millis(36),
        pace: Duration::from_millis(3),
        rounds: 2,
        reflection_ttl: Duration::from_millis(50),
        ..Default::default()
    }
}

#[tokio::test]
async fn unequal_lifetimes_authenticate_and_a_late_answer_cannot_restart_the_clock() {
    let start = Instant::now() + Duration::from_secs(600);
    let timings = short_timings();
    let shorter = ProbeTimings {
        window: Duration::from_millis(17),
        ..timings
    };
    let end = start + shorter.window;
    for late in [false, true] {
        let mut a = Fixture::with_timings("127.0.0.1:0", timings, start);
        let mut b = Fixture::with_timings("127.0.0.1:0", shorter, start);
        let request = a.session.begin(start).unwrap();
        assert_eq!(request.lifetime_ms, 36);
        let answer = b.session.accept(request, start, || true).unwrap();
        assert_eq!(answer.offer.lifetime_ms, 17);
        if late {
            assert!(a.session.finish(answer, end).is_err());
            assert!(a.session.tick(end).is_none());
            continue;
        }

        let received = start + Duration::from_millis(2);
        assert!(a.session.finish(answer, received).is_ok());
        assert_eq!(a.session.tick(received), Some(received + timings.pace));
        let challenge = b.recv().await;
        b.session.receive(&challenge, received);
        let response = a.recv().await;
        let second = received + timings.pace;
        assert_eq!(a.session.tick(second), Some(end));
        assert_eq!(a.session.receive(&response, second), Some(b.addr));
        assert!(b.session.tick(end).is_none());
    }
}

#[tokio::test]
async fn no_shared_family_preserves_reflections_and_only_a_live_attempt_arms_retry() {
    let start = Instant::now() + Duration::from_secs(600);
    let timings = short_timings();
    let mut v6 = Fixture::with_timings("[::1]:0", timings, start);
    let mut v4 = Fixture::with_timings("127.0.0.1:0", timings, start);
    let mut b = Fixture::with_timings("127.0.0.1:0", timings, start);
    assert!(
        b.session
            .accept(v6.session.begin(start).unwrap(), start, || true)
            .is_none()
    );
    let answer = b
        .session
        .accept(v4.session.begin(start).unwrap(), start, || true)
        .unwrap();
    assert!(v4.session.finish(answer, start).is_ok());
    v4.session.cancel();
    let retry = start + timings.pace;
    let early = retry - Duration::from_nanos(1);
    assert!(
        !v4.session
            .stage(v4.port.reflected(v4.addr, early).unwrap(), early)
    );
    assert!(
        v4.session
            .stage(v4.port.reflected(v4.addr, retry).unwrap(), retry)
    );
    assert!(v4.session.begin(retry + timings.reflection_ttl).is_none());
}

#[tokio::test]
async fn changing_either_exchanged_lifetime_breaks_authentication() {
    for change_request in [true, false] {
        let mut a = Fixture::new("127.0.0.1:0");
        let mut b = Fixture::new("127.0.0.1:0");
        let now = Instant::now();
        let mut offer = a.session.begin(now).unwrap();
        if change_request {
            offer.lifetime_ms -= 1;
        }
        let mut answer = b.session.accept(offer, now, || true).unwrap();
        if !change_request {
            answer.offer.lifetime_ms -= 1;
        }
        assert!(a.session.finish(answer, now).is_ok());
        a.session.tick(now).unwrap();
        let challenge = b.recv().await;
        b.session.receive(&challenge, now);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), a.port.recv())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn responder_requires_its_own_authenticated_return_before_releasing_the_client() {
    let mut client = Fixture::new("127.0.0.1:0");
    let mut server = Fixture::new("127.0.0.1:0");
    let now = Instant::now();
    server.session.bind_responder(&server._routes).unwrap();
    let offer = client.session.begin(now).unwrap();
    let answer = server.session.accept(offer, now, || true).unwrap();
    assert!(client.session.finish(answer, now).is_ok());
    client.session.tick(now).unwrap();
    let challenge = server.recv().await;
    server.session.receive(&challenge, now);
    assert_eq!(
        server.session.claim(client.addr.into(), now),
        Some(RouteOwner::Direct)
    );
    server.session.tick(now).unwrap();
    let challenge = client.recv().await;
    assert!(client.session.receive(&challenge, now).is_none());
    let response = server.recv().await;
    server.session.receive(&response, now);
    let response = client.recv().await;
    assert_eq!(client.session.receive(&response, now), Some(server.addr));
    assert_eq!(
        server.session.claim(client.addr.into(), now),
        Some(RouteOwner::PunchedDirect)
    );
    assert_eq!(
        server.session.claim(client.addr.into(), now),
        Some(RouteOwner::Direct)
    );
    assert!(server.session.tick(now).is_none());
}

#[tokio::test]
async fn authenticated_hint_cannot_cross_a_socket_or_outlive_admission() {
    let mut client = Fixture::new("127.0.0.1:0");
    let mut server = Fixture::new("127.0.0.1:0");
    let now = Instant::now();
    let offer = client.session.begin(now).unwrap();
    let answer = server.session.accept(offer, now, || true).unwrap();
    assert!(client.session.finish(answer, now).is_ok());
    client.session.tick(now).unwrap();
    let challenge = server.recv().await;
    server.session.receive(&challenge, now);
    let reply = client.recv().await;
    assert!(
        client
            .session
            .candidate(&server._routes, &reply, now)
            .is_none()
    );
    let (remote, permitted) = client
        .session
        .candidate(&client._routes, &reply, now)
        .unwrap();
    assert_eq!(remote.remote(), server.addr);
    assert!(permitted());
    client.port.set_direct(false);
    client.port.set_direct(true);
    assert!(!permitted());
    assert!(
        client
            .session
            .candidate(&client._routes, &reply, now)
            .is_none()
    );
}

#[tokio::test]
async fn responder_paces_fresh_offers_without_imposing_the_callers_retry_interval() {
    let now = Instant::now();
    let timings = short_timings();
    let mut server = Fixture::with_timings("127.0.0.1:0", timings, now);
    server.session.bind_responder(&server._routes).unwrap();
    let mut first = Fixture::with_timings("127.0.0.1:0", timings, now);
    let mut second = Fixture::with_timings("127.0.0.1:0", timings, now);
    server
        .session
        .accept(first.session.begin(now).unwrap(), now, || true)
        .unwrap();
    server.session.cancel();
    let fresh = second.session.begin(now).unwrap();
    assert!(
        server
            .session
            .stage(server.port.reflected(server.addr, now).unwrap(), now)
    );
    assert!(server.session.accept(fresh.clone(), now, || true).is_none());
    assert!(
        server
            .session
            .accept(fresh, now + timings.pace, || true)
            .is_some()
    );
}

#[path = "../../../../tests/common/mod.rs"]
mod common;
#[allow(dead_code)]
#[path = "../../../../tests/common/packet_fixture.rs"]
mod packet_fixture;

// A small authenticated hint does not establish that a full QUIC datagram
// fits. Model DF in each direction, then check delivery on the real ports.
async fn sized_probe(from: &Fixture, to: &mut Fixture, mtu: usize, marker: &[u8; 1200]) -> bool {
    let overhead = if from.addr.is_ipv4() { 28 } else { 48 };
    if marker.len() + overhead > mtu {
        return false;
    }
    assert_eq!(from.port.send(to.addr, marker).unwrap(), marker.len());
    let packet = to.recv().await;
    assert_eq!(packet.source, from.addr);
    assert_eq!(packet.bytes, marker);
    true
}

// Keep the sockets and production probe state machines real. Only the NAT's
// delivery decisions and the clock are synthetic. The seed is the replay key,
// never the source of cryptographic randomness.
#[tokio::test]
async fn seeded_nat_delivery_requires_a_timely_authenticated_round_trip() {
    use shaman_identity::{IdentityKind, testing::deterministic_signer};
    use shaman_pairing::relay::{PacketDialer, v2::PqDialer};

    let server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [2; 32]);
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [1; 32]);
    let fixture = packet_fixture::PacketFixture::start(server.identity(), peer.identity()).await;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &fixture.address, Duration::from_secs(2));
    let mut wait = packet_fixture::wait_at(&fixture.relay, &packets, &server).await;
    let (mut caller, mut serving) =
        tokio::try_join!(packets.join(&peer, server.fingerprint()), async {
            packets.accept(&server, wait.reach().await?).await
        })
        .unwrap();
    let association = caller.association();
    let mut successes = 0;
    let mut expired = 0;
    let mut asymmetric = [0; 2];
    let mut fallbacks = 0;
    for bind in ["127.0.0.1:0", "[::1]:0"] {
        let mut a = Fixture::new(bind);
        let mut b = Fixture::new(bind);
        let mut now = Instant::now();
        for seed in 0u64..5000 {
            now += Duration::from_secs(301);
            for side in [&mut a, &mut b] {
                side.session.cancel();
                assert!(
                    side.session
                        .stage(side.port.reflected(side.addr, now).unwrap(), now)
                );
            }
            let offer = a.session.begin(now).unwrap();
            let answer = b.session.accept(offer, now, || true).unwrap();
            assert!(a.session.finish(answer, now).is_ok());
            let mut state = seed;
            let mut draw = || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                state >> 32
            };
            // Both mappings start at the reflector. A restricted filter
            // admits inbound traffic only after sending to that destination.
            let hairpin_blocked = seed & 3 == 1;
            let dependent_mapping = seed & 4 != 0;
            let restricted = seed & 8 != 0;
            let one_way_loss = seed & 16 != 0;
            // Outbound probes refresh the NAT binding independently of
            // the authenticated probe window. The idle limit exceeds PACE.
            let idle = if seed & 32 == 0 {
                WINDOW
            } else {
                Duration::from_millis(300 + seed % 300)
            };
            let mut binding_end = now;
            let mut replies = Vec::new();
            for round in 0..3 {
                let sent = now + PACE * round;
                binding_end = sent + idle;
                a.session.tick(sent).unwrap();
                let mut challenge = b.recv().await;
                if hairpin_blocked || (restricted && round == 0) || draw() % 5 == 0 {
                    continue;
                }
                if dependent_mapping {
                    challenge.source.set_port(a.addr.port() ^ 1);
                }
                assert!(b.session.receive(&challenge, sent).is_none(), "seed {seed}");
                if dependent_mapping {
                    continue;
                }
                let mut reply = a.recv().await;
                if one_way_loss || draw() % 5 == 0 {
                    continue;
                }
                let rebind = draw() % 4 == 0;
                if rebind {
                    reply.source.set_port(b.addr.port() ^ 1);
                }
                let delay = match draw() % 6 {
                    0 => WINDOW - Duration::from_nanos(1),
                    1 => WINDOW,
                    2 => WINDOW + Duration::from_nanos(1),
                    _ => sent - now + Duration::from_millis(draw() % 900),
                };
                replies.push((now + delay, reply, rebind));
            }
            replies.sort_by_key(|r| r.0);
            let mut accepted = false;
            let mut lost_to_expiry = false;
            for (at, reply, rebind) in replies {
                if at >= binding_end {
                    lost_to_expiry |= !rebind && at < now + WINDOW;
                    continue;
                }
                let expect = !accepted && !rebind && at < now + WINDOW;
                assert_eq!(
                    a.session.receive(&reply, at),
                    expect.then_some(b.addr),
                    "seed {seed}"
                );
                assert!(
                    a.session.receive(&reply, at).is_none(),
                    "duplicate, seed {seed}"
                );
                accepted |= expect;
            }
            assert!(a.session.tick(now + WINDOW).is_none());
            successes += usize::from(accepted);
            expired += usize::from(!accepted && lost_to_expiry);
            let mut marker = [0x20; 1200];
            marker[1..9].copy_from_slice(&seed.to_be_bytes());
            marker[9] = u8::from(a.addr.is_ipv6());
            if accepted {
                let fit = if a.addr.is_ipv4() { 1228 } else { 1248 };
                let (outbound, inbound) = match (seed >> 6) & 3 {
                    1 => (fit - 1, fit),
                    2 => (fit, fit - 1),
                    _ => (fit, fit),
                };
                let ab = sized_probe(&a, &mut b, outbound, &marker).await;
                let ba = sized_probe(&b, &mut a, inbound, &marker).await;
                assert_eq!((ab, ba), (outbound >= fit, inbound >= fit));
                if ab && ba {
                    continue;
                }
                asymmetric[usize::from(ab)] += 1;
            }

            // No new join or credentials after a failed schedule. Exercise
            // both directions of the original framed association.
            tokio::time::timeout(Duration::from_secs(2), async {
                assert!(caller.try_send(&marker));
                assert_eq!(serving.recv().await.as_deref(), Some(marker.as_slice()));
                marker[10] = 1;
                assert!(serving.try_send(&marker));
                assert_eq!(caller.recv().await.as_deref(), Some(marker.as_slice()));
            })
            .await
            .expect("fallback stalled");
            fallbacks += 1;
        }
    }
    assert!(caller.association() == association);
    assert!(expired > 0 && asymmetric.iter().all(|count| *count > 0));
    assert_eq!(
        fallbacks,
        10000 - successes + asymmetric.iter().sum::<usize>()
    );
    assert!((1..10000).contains(&successes));
    eprintln!(
        "authenticated hints {successes}/10000, expired {expired}, MTU {asymmetric:?}, fallback {fallbacks}"
    );
    caller.release().await.unwrap();
    serving.closed().await;
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
}
