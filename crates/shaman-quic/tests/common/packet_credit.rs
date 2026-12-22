//! Run actual QUIC Initials through the live relay before charging the
//! server's pre-validation budget. Only the simulated link drops by size.
use super::*;
use packet_fixture::PacketFixture;
use shaman_pairing::relay::{PacketDialer, PacketPort, v2::PqDialer};
use shaman_quic::packet::shared::{RelayPort, SharedSockets};

#[derive(Default)]
struct Counts {
    outbound: AtomicUsize,
    inbound: AtomicUsize,
    outer_data: AtomicUsize,
    reduced: AtomicBool,
    blocked: AtomicBool,
    rechecking: tokio::sync::Notify,
}

struct Link {
    port: RelayPort,
    mtu: [usize; 2],
    counts: Arc<Counts>,
}

impl PacketPort for Link {
    fn suspend_reflection(&self) {
        self.counts.rechecking.notify_one();
    }

    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        self.port.bind_route(route)
    }

    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        if wire.len() == 1232 {
            self.counts.outbound.fetch_add(1, Ordering::Relaxed);
        }
        if wire[0] == 0x10 {
            self.counts
                .outer_data
                .fetch_add(wire.len(), Ordering::Relaxed);
        }
        // A silent drop gives no synchronous failure to the sender.
        wire.len() > self.mtu[0] || self.port.send(to, wire)
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        loop {
            let Some((source, wire)) = std::task::ready!(self.port.poll_recv(cx)) else {
                return Poll::Ready(None);
            };
            if wire.len() == 1232 {
                self.counts.inbound.fetch_add(1, Ordering::Relaxed);
            }
            if wire.len() == 1232 && self.counts.reduced.load(Ordering::Acquire) {
                self.counts.blocked.store(true, Ordering::Release);
                continue;
            }
            if wire.len() <= self.mtu[1] {
                return Poll::Ready(Some((source, wire)));
            }
        }
    }
}

#[tokio::test]
async fn live_packet_credit_excludes_echo_and_envelopes_and_falls_back_at_1231() {
    for mtu in [
        None,
        Some([1232, 1232]),
        Some([1231, 1232]),
        Some([1232, 1231]),
        Some([1231, 1231]),
    ] {
        tokio::time::timeout(Duration::from_secs(5), flight(mtu))
            .await
            .expect("opening flight timed out");
    }
}

async fn flight(mtu: Option<[usize; 2]>) {
    let (client, server) = make_pq_identities(28);
    let (fixture, dialer) = if mtu.is_some() {
        PacketFixture::secure(server.identity(), client.identity()).await
    } else {
        (
            PacketFixture::start(server.identity(), client.identity()).await,
            PqDialer::new(),
        )
    };
    let packets = PacketDialer::new(&dialer, &fixture.address, Duration::from_secs(3));
    let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &server).await;
    let usable = mtu == Some([1232, 1232]);
    let caller = PacketDialer::new(&dialer, &fixture.address, Duration::from_secs(3))
        .with_udp_check_interval(Duration::from_millis(if usable { 200 } else { 40 }))
        .with_udp_size_recheck(Duration::from_millis(50));
    let (left, mut right) = tokio::try_join!(caller.join(&client, server.fingerprint()), async {
        packets.accept(&server, wait.reach().await.unwrap()).await
    })
    .unwrap();
    let counts = Arc::new(Counts::default());
    let mut bindings = Vec::new();
    if let Some(mtu) = mtu {
        let addr = fixture.udp.unwrap();
        let mut open = || {
            let mut sockets = SharedSockets::default();
            let (endpoint, routes, port) = sockets
                .open(
                    std::net::UdpSocket::bind(loopback_v4()).unwrap(),
                    None,
                    None,
                    move |_, to| to == addr,
                )
                .unwrap();
            let leg = port.relay_port().unwrap();
            bindings.push((sockets, endpoint, routes, port));
            leg
        };
        let link = Link {
            port: open(),
            mtu,
            counts: counts.clone(),
        };
        assert_eq!(left.carrier().replace(Some(Box::new(link))).await, usable);
        assert!(counts.outbound.load(Ordering::Relaxed) > 0);
        assert_eq!(counts.inbound.load(Ordering::Relaxed) > 0, mtu[0] == 1232);
        assert!(right.carrier().replace(Some(Box::new(open()))).await);
    }
    let status = async || -> serde_json::Value {
        let output = shaman_relay::status(&fixture._dir.path().join("relay.db"), true)
            .await
            .unwrap();
        serde_json::from_str(&output).unwrap()
    };
    let before = status().await;
    assert_eq!(before["traffic"]["joining_bytes"], 0);
    assert_eq!(before["traffic"]["serving_bytes"], 0);
    let mut sim = ProtoSim::new(
        &client,
        &server,
        QuicOpeningFlightPadding::TargetThreeDatagrams,
        false,
        false,
    );
    let opening = sim.drain_client_transmits();
    assert_eq!(opening.len(), 3);
    for (i, initial) in opening.into_iter().enumerate() {
        assert_eq!(initial.len(), 1200);
        assert!(left.try_send(&initial));
        let delivered = right.recv().await.unwrap();
        assert_eq!(delivered.as_ref(), initial);
        assert!(
            sim.deliver_to_server(CLIENT_ADDR, delivered.to_vec())
                .is_none()
        );
        let budget = sim.server_budget();
        assert!(!budget.validated);
        let eligible = 1200 * (i as u64 + 1);
        assert_eq!(budget.eligible_recvd, eligible);
        assert_eq!(budget.remaining, Some(eligible * 3));
    }
    let after = status().await;
    assert_eq!(after["traffic"]["joining_bytes"], 3600);
    assert_eq!(after["traffic"]["serving_bytes"], 0);
    assert_eq!(
        after["udp"]["last_data_from"]["joining"],
        usize::from(usable)
    );
    assert_eq!(
        counts.outer_data.load(Ordering::Relaxed),
        if usable { 3 * 1232 } else { 0 }
    );
    if usable {
        // Reduce just the return MTU after a successful full-sized flight.
        // Small echoes would still work, so require a new full check.
        counts.reduced.store(true, Ordering::Release);
        counts.rechecking.notified().await;
        assert!(counts.blocked.load(Ordering::Acquire));
        assert!(left.try_send(&[9; 1200]));
        assert_eq!(right.recv().await.unwrap().as_ref(), &[9; 1200]);
        let fallback = status().await;
        assert_eq!(fallback["traffic"]["joining_bytes"], 4800);
        assert_eq!(fallback["udp"]["last_data_from"]["joining"], 0);
    }
    drop((left, right, wait, bindings, fixture.saved, fixture.ended));
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
}
