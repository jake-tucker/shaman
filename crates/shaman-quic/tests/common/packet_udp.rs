//! One live HTTP/3 subscription across independently negotiated legs.
use super::*;
use shaman_pairing::relay::{PacketDialer, PacketPort};
use shaman_quic::packet::shared::{Port, RelayPort, SharedSockets};

#[derive(Default)]
struct Traffic {
    sent: AtomicUsize,
    received: AtomicUsize,
    full: AtomicUsize,
    drop_first: AtomicBool,
    blackhole: AtomicBool,
    retired: tokio::sync::Notify,
}

struct Observed(RelayPort, Arc<Traffic>);
impl Drop for Observed {
    fn drop(&mut self) {
        self.1.retired.notify_one();
    }
}
impl PacketPort for Observed {
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        self.0.bind_route(route)
    }
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        let packet = self.0.poll_recv(cx);
        if let Poll::Ready(Some((_, wire))) = &packet
            && wire[0] == 0x10
        {
            self.1.received.fetch_add(1, Ordering::Relaxed);
        }
        packet
    }
    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        if wire[0] == 0x10 {
            self.1.sent.fetch_add(1, Ordering::Relaxed);
            if wire.len() == 1232 {
                self.1.full.fetch_add(1, Ordering::Relaxed);
            }
            if self.1.drop_first.swap(false, Ordering::Relaxed) {
                return true;
            }
        }
        self.1.blackhole.load(Ordering::Relaxed) || self.0.send(to, wire)
    }
}

fn observe(port: &Port, counts: &Arc<Traffic>) -> Box<dyn PacketPort> {
    Box::new(Observed(port.relay_port().unwrap(), counts.clone()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn udp_and_framed_legs_keep_one_subscription_through_retry_loss_and_replacement() {
    timeout(Duration::from_secs(20), exercise()).await.unwrap();
}

async fn exercise() {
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
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT)
        .with_udp_check_interval(Duration::from_millis(300));
    let mut wait = packets.wait(&signer).await.unwrap();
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
    for (i, (left, right)) in [
        (true, true),
        (false, true),
        (false, false),
        (true, false),
        (true, true),
        (true, true),
    ]
    .into_iter()
    .enumerate()
    {
        match i {
            0 => (),
            1 => {
                c.blackhole.store(true, Ordering::Relaxed);
                c.retired.notified().await;
                c.blackhole.store(false, Ordering::Relaxed);
            }
            2 => assert!(serve.replace(None).await),
            3 => assert!(call.replace(Some(observe(&caller, &c))).await),
            4 => assert!(serve.replace(Some(observe(&served, &s))).await),
            _ => {
                assert!(serve.replace(Some(observe(&served, &s))).await);
                assert!(call.replace(Some(observe(&caller, &c))).await);
            }
        }
        let counts = || {
            [&c, &s].map(|leg| {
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
        harness
            .update_peer(peer.fingerprint(), UpdatePeerRequest::holding([cap]))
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
        let (update, ()) = tokio::join!(updates.next(), load);
        assert_eq!(update.unwrap().grant.capabilities, Some(vec![cap]));
        for ((old, new), enabled) in before.into_iter().zip(counts()).zip([left, right]) {
            for (a, b) in old.into_iter().zip(new) {
                assert_eq!(b > a, enabled);
            }
        }
        assert_eq!(id, conn.stable_id());
        assert_eq!(fixture.relay.workload_metrics().unwrap().active_joins, 1);
    }
    drop((updates, conn, outgoing, _incoming, wait));
    handle.shutdown_abrupt().await;
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
    harness.shutdown().await;
}
