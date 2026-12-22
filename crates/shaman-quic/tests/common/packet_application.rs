//! Real, isolated two-WebSocket relay and the ordinary pairing application.
use super::*;
use shaman_pairing::RelayStandby;
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn packet_pairing_enrolment_health_and_stream_handoff() {
    timeout(
        Duration::from_secs(20),
        packet_application(PacketCase::Handoff, None),
    )
    .await
    .unwrap();
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_start_retries_on_network_change_then_obeys_viewing_and_serving_shutdown() {
    shaman_pairing::traversal::enable_history();
    timeout(
        Duration::from_secs(12),
        packet_application(PacketCase::Retry, None),
    )
    .await
    .unwrap();
    let trace = shaman_thin_client::traversal_diagnostics();
    for event in [
        "client probe offer ipv4=Some(127.0.0.1:",
        "server accepted probes",
        "client probe summary",
        "server probe summary",
        "return_verified=true",
        "client QUIC promoted",
        "server QUIC promoted",
    ] {
        assert!(trace.contains(event), "missing {event}: {trace}");
    }
}

#[cfg(feature = "test-support")]
use super::nat_lab;

#[cfg(all(feature = "test-support", any(target_os = "linux", windows)))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires unprivileged Linux user namespaces, nftables and netem (WSL on Windows)"]
async fn linux_nat_stream_handoffs() {
    shaman_pairing::traversal::enable_history();
    for (case, expected) in [
        ("independent", true),
        ("filter", true),
        ("mapping", false),
        ("mapping-filter", false),
        ("mapping-filter+off", false),
        ("mapping-filter+inbound", false),
        ("mapping-filter+stable", true),
        ("one-way+stable", false),
        ("hairpin-on", true),
        ("hairpin-off", false),
        ("expiry", true),
        ("rebind", false),
        ("one-way", false),
        ("mtu", false),
        ("netem", true),
    ] {
        eprintln!("network {case}");
        timeout(
            Duration::from_secs(30),
            packet_application(PacketCase::Handoff, Some((case, expected))),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "NAT case {case} timed out\n{}",
                shaman_pairing::traversal::history()
            )
        });
    }
    eprintln!("network relay-mtu");
    timeout(Duration::from_secs(30), super::packet_udp::exercise(true))
        .await
        .unwrap();
}

#[derive(Clone, Copy, PartialEq)]
enum PacketCase {
    Handoff,
    #[cfg(feature = "test-support")]
    Retry,
    Denied,
    Exchange,
    #[cfg(feature = "test-support")]
    Superseded,
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_traversal_stops_when_client_policy_denies_the_answer() {
    timeout(TEST_TIMEOUT, packet_application(PacketCase::Denied, None))
        .await
        .unwrap();
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_traversal_retries_transient_http_failures_with_fresh_offers() {
    timeout(TEST_TIMEOUT, packet_application(PacketCase::Exchange, None))
        .await
        .unwrap();
}

#[cfg(feature = "test-support")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_traversal_reassesses_supersession_immediately_only_once() {
    timeout(
        TEST_TIMEOUT,
        packet_application(PacketCase::Superseded, None),
    )
    .await
    .unwrap();
}

// Inject HTTP failures only after enrolment and the initial authenticated health.
struct ProbeFaults {
    seam: ServingTransportSeam,
    step: Arc<AtomicUsize>,
}

impl H3PairingBinder for ProbeFaults {
    type Service = MapRequestBody<axum::Router, fn(H3RequestBody) -> AxumBody>;
    type ResBody = AxumBody;

    fn bind_peer(&self, facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
        use axum::response::IntoResponse;
        let verified = VerifiedPeerFacts::new(
            facts.peer_identity().clone(),
            facts.enrollment_token().cloned(),
            false,
        );
        let (router, cut, activity) = self.seam.bind_connection(verified).into_parts();
        let step = self.step.clone();
        let offers = Arc::new(Mutex::new(std::collections::HashSet::new()));
        let layer = axum::middleware::from_fn(
            move |req: Request<AxumBody>, next: axum::middleware::Next| {
                let step = step.clone();
                let offers = offers.clone();
                async move {
                    if req.uri().path() == "/health"
                        && step
                            .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                    {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    if req.uri().path() == shaman_pairing::probes::PATH {
                        let body = axum::body::to_bytes(
                            req.into_body(),
                            shaman_pairing::probes::MAX_BYTES,
                        )
                        .await
                        .unwrap();
                        let offer: shaman_pairing::probes::ProbeOffer =
                            serde_json::from_slice(&body).unwrap();
                        assert!(offers.lock().unwrap().insert(offer.attempt));
                        return match step.fetch_add(1, Ordering::SeqCst) {
                            2 => StatusCode::BAD_REQUEST,
                            3 => StatusCode::SERVICE_UNAVAILABLE,
                            _ => StatusCode::FORBIDDEN,
                        }
                        .into_response();
                    }
                    next.run(req).await
                }
            },
        );
        H3BoundPeerService::new(
            MapRequestBody::new(router.layer(layer), AxumBody::new),
            Box::pin(async move { cut.revoked().await }),
            Box::new(activity),
        )
    }
}

async fn packet_application(case: PacketCase, _network: Option<(&str, bool)>) {
    use super::packet_fixture::PacketFixture;
    use shaman_pairing::relay::{PacketDialer, v2::PqDialer};
    use shaman_quic::{MultipathConfig, packet::shared::SharedSockets};
    let harness = RealPairingHarness::start("h3-packets").await;
    let signer = harness.seam.identity_signer().await.unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [73; 32]);
    let PacketFixture {
        _dir,
        saved,
        address,
        relay,
        listener,
        ..
    } = PacketFixture::start(signer.identity(), peer.identity()).await;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &address, TEST_TIMEOUT);
    let mut wait = super::packet_fixture::wait_at(&relay, &packets, &signer).await;
    let tls = QuicTlsServerConfig::new(
        &signer,
        harness.seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let mp = MultipathConfig::default().with_timings(
        shaman_quic::MultipathTimings::default()
            .with_suspect_silence_timeout(Duration::from_millis(160))
            .with_probe_interval(Duration::from_millis(35))
            .with_poll_tick(Duration::from_millis(15)),
    );
    let mut servers = SharedSockets::default();
    let mut clients = SharedSockets::default();
    let (server, serving, mut server_port) = servers
        .open_with_config(
            std::net::UdpSocket::bind(loopback_v4()).unwrap(),
            None,
            Some(tls.clone().into_noq_server_config()),
            |_, addr| addr.ip().is_loopback(),
            mp.clone(),
        )
        .unwrap();
    server_port.set_direct(true);
    let (binder, cut_listener) = harness.seam.multipath_h3_binder();
    let admission = harness.seam.handshake_admission();
    let step = Arc::new(AtomicUsize::new(0));
    let config = H3PairingServerConfig::default().with_packet_routes(serving.clone());
    let handle = if case == PacketCase::Exchange {
        let faults = ProbeFaults {
            seam: harness.seam.clone(),
            step: step.clone(),
        };
        H3PairingServer::start(server, tls, admission.clone(), Arc::new(faults), config)
    } else {
        H3PairingServer::start(server, tls, admission.clone(), Arc::new(binder), config)
    }
    .unwrap();
    let (client, calling, _client_port) = clients
        .open_with_config(
            std::net::UdpSocket::bind(loopback_v4()).unwrap(),
            None,
            None,
            move |kind, addr| {
                addr.ip().is_loopback()
                    && (case != PacketCase::Denied
                        || kind != shaman_quic::packet::shared::Kind::Quic)
            },
            mp,
        )
        .unwrap();
    let config = H3PairingClientConfig::default()
        .with_limits(H3Limits::default().with_stream_receive_window(1024))
        .with_packet_routes(calling.clone());
    let target = H3PairingDialTarget::new(
        &client,
        harness.server_pin,
        &peer,
        handle.local_addr().unwrap(),
    )
    .with_config(config);
    let mut join = async || {
        let (left, right) = tokio::try_join!(packets.join(&peer, harness.server_pin), async {
            packets.accept(&signer, wait.reach().await.unwrap()).await
        })
        .unwrap();
        let incoming = serving.install(right).unwrap();
        (incoming, left)
    };
    // Saturate the same budget as direct arrivals. The packet Initial must
    // be shed as a relay arrival before any TLS or application work starts.
    let (incoming, leg) = join().await;
    let outgoing = calling.install(leg).unwrap();
    let mut busy = target.clone();
    busy.addr = outgoing.route().tuple.remote();
    let before = admission.metrics_snapshot();
    let slots: Vec<_> = (0..before.max_handshakes)
        .map(|_| {
            admission
                .try_acquire_slot(shaman_pairing::pq::admission::ArrivalKind::Direct, None)
                .unwrap()
        })
        .collect();
    assert!(H3PairingClient::connect_authenticated(&busy).await.is_err());
    let shed = admission.metrics_snapshot();
    assert!(shed.relay.shed_capacity > before.relay.shed_capacity);
    assert_eq!(shed.quic.shed_capacity, before.quic.shed_capacity);
    assert_eq!(handle.snapshot().total_accepted, 0);
    drop((slots, incoming, outgoing));
    let (incoming, wrong_role) = join().await;
    assert!(serving.install(wrong_role).is_err());
    drop(incoming);
    let (incoming, leg) = join().await;
    let outgoing = calling.install(leg).unwrap();
    let mut wrong = target.clone();
    wrong.addr = outgoing.route().tuple.remote();
    wrong.server_pin = peer.fingerprint();
    assert!(matches!(
        H3PairingClient::connect_authenticated(&wrong).await,
        Err(H3PairingConnectError::AttemptFailed {
            kind: AttemptFailure::WrongPin { .. },
            ..
        })
    ));
    drop((incoming, outgoing));
    let (_, token) = harness.issue_invite(PeerGrantPreset::Full.grant()).await;
    let request = EnrollmentRequest {
        hostname: Some("fixture".into()),
        protocol_version: PROTOCOL_VERSION,
        offer: None,
        phase: EnrollmentPhase::Prepare,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    let (a, leg) = join().await;
    let b = calling.install(leg).unwrap();
    let old = b.route();
    let mut relayed = target.clone();
    relayed.addr = b.route().tuple.remote();
    assert!(matches!(
        H3PairingClient::prepare_enrolment(&relayed, token.clone(), &request)
            .await
            .unwrap(),
        H3PrepareOutcome::Prepared { .. }
    ));
    assert!(harness.list_peers().await.is_empty());
    drop((a, b));
    let (a, leg) = join().await;
    let b = calling.install(leg).unwrap();
    assert_ne!(old.owner, b.route().owner);
    assert_ne!(old.tuple, b.route().tuple);
    relayed.addr = b.route().tuple.remote();
    assert!(matches!(
        H3PairingClient::commit_enrolment(
            &relayed,
            token,
            &EnrollmentRequest {
                phase: EnrollmentPhase::Commit,
                ..request
            }
        )
        .await
        .unwrap(),
        H3CommitOutcome::Committed { .. }
    ));
    assert_eq!(handle.snapshot().total_accepted, 2);
    assert_eq!(
        admission.metrics_snapshot().relay.established,
        before.relay.established + 2
    );
    drop((a, b));
    let (a, leg) = join().await;
    let b = calling.install(leg).unwrap();
    relayed.addr = b.route().tuple.remote();
    let (conn, health) = H3PairingClient::connect_authenticated(&relayed)
        .await
        .unwrap();
    assert_eq!(health.protocol_version, PROTOCOL_VERSION);
    #[cfg(feature = "test-support")]
    if case != PacketCase::Handoff {
        use shaman_pairing::{CustomCarrier, PacketDemand, TransportFeature, TransportSupport};
        use shaman_quic::packet::shared::probes::ProbeTimings;
        let carrier = shaman_quic::DirectH3Carrier::with_test_packet(conn.clone(), b);
        let server = a.server().unwrap();
        let joins = test_joins(&peer);
        let mut demand = PacketDemand {
            relay: Some(address.clone()),
            ways: joins.clone(),
            server: harness.server_pin,
            standby: RelayStandby::RetainExisting,
            upgrades: true,
            foreground: true,
            network: 1,
            observations: Default::default(),
            changes: Arc::new(tokio::sync::watch::Sender::new(0)),
        };
        carrier.set_packet_demand(demand.clone());
        let mut status = demand.changes.subscribe();
        let timing = ProbeTimings {
            window: Duration::from_millis(400),
            readiness_retry: Duration::from_millis(100),
            punch_retry: [200, 2000, 4000, 6000].map(Duration::from_millis),
            pace: Duration::from_millis(20),
            ..Default::default()
        };
        let make_server = || {
            servers
                .probes(peer.fingerprint(), harness.server_pin, || true)
                .with_timings(timing)
                .unwrap()
        };
        let old = Arc::new(Mutex::new(make_server()));
        server.attach_probes(&old).unwrap();
        let owner = Arc::new(Mutex::new(make_server()));
        server
            .attach_probes(&owner)
            .expect("network owner can be replaced");
        let now = std::time::Instant::now();
        assert!(!old.lock().unwrap().stage_test_loopback(&server_port, now));
        assert!(owner.lock().unwrap().stage_test_loopback(&server_port, now));
        let mut tasks = tokio::task::JoinSet::new();
        let (to_server, server_rx) = tokio::sync::mpsc::channel(16);
        let scheduler = server.clone();
        let responder = owner.clone();
        tasks.spawn(async move {
            scheduler.respond(responder, server_rx).await;
        });
        let prepare = || {
            let mut probes = clients
                .probes(peer.fingerprint(), harness.server_pin, || true)
                .with_timings(timing)
                .unwrap();
            assert!(probes.stage_test_loopback(&_client_port, std::time::Instant::now()));
            probes
        };
        if case != PacketCase::Retry {
            harness
                .seam
                .set_staged_transport_support(TransportSupport::from_features([
                    TransportFeature::DirectProbes,
                ]));
            step.store(1, Ordering::SeqCst);
            let (tx, mut attempts) = tokio::sync::mpsc::unbounded_channel();
            assert!(carrier.start_traversal(
                ProbeTimings {
                    exchange_retry: Duration::from_millis(80),
                    readiness_retry: Duration::from_millis(600),
                    ..timing
                },
                move |_| {
                    let (send, receive) = tokio::sync::oneshot::channel();
                    tx.send(send).unwrap();
                    async move { receive.await.ok() }
                }
            ));
            if case == PacketCase::Exchange {
                for expected in 1..=4 {
                    let send = timeout(Duration::from_millis(500), attempts.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(step.load(Ordering::SeqCst), expected);
                    let (client, inbox) = tokio::sync::mpsc::channel(1);
                    assert!(send.send((prepare(), inbox)).is_ok());
                    client.closed().await;
                    if expected < 4 {
                        assert!(
                            timeout(Duration::from_millis(25), attempts.recv())
                                .await
                                .is_err()
                        );
                    }
                }
                assert!(
                    timeout(Duration::from_millis(300), attempts.recv())
                        .await
                        .unwrap()
                        .is_none()
                );
                assert_eq!(step.load(Ordering::SeqCst), 5);
            } else if case == PacketCase::Denied {
                let send = attempts.recv().await.unwrap();
                let (client, inbox) = tokio::sync::mpsc::channel(1);
                assert!(send.send((prepare(), inbox)).is_ok());
                // The responder sent a probe, but local policy rules out direct QUIC.
                let mut port = _client_port;
                timeout(Duration::from_secs(1), port.recv())
                    .await
                    .unwrap()
                    .unwrap();
                client.closed().await;
                assert!(
                    timeout(Duration::from_millis(300), attempts.recv())
                        .await
                        .unwrap()
                        .is_none()
                );
            } else {
                let handle = &conn.paths().unwrap().handle;
                let mut events = handle.subscribe_events();
                let mut port = _client_port;
                let local = client.local_addr().unwrap();
                let remote = target.addr;
                for _ in 0..2 {
                    let send = timeout(Duration::from_millis(300), attempts.recv())
                        .await
                        .expect("first supersession retries immediately")
                        .unwrap();
                    // Relay only probe packets across a fresh loopback mapping.
                    // Hold QUIC validation open for a deterministic cancellation.
                    let proxy = tokio::net::UdpSocket::bind(loopback_v4()).await.unwrap();
                    let alias = proxy.local_addr().unwrap();
                    tasks.spawn(async move {
                        let mut buf = [0; 1500];
                        while let Ok((len, from)) = proxy.recv_from(&mut buf).await {
                            if len == 52 && buf[0] == 0x20 {
                                let to = if from == local { remote } else { local };
                                proxy.send_to(&buf[..len], to).await.unwrap();
                            }
                        }
                    });
                    let mut caller = clients
                        .probes(peer.fingerprint(), harness.server_pin, || true)
                        .with_timings(timing)
                        .unwrap();
                    let now = std::time::Instant::now();
                    assert!(caller.stage_test_alias(&port, alias, now));
                    {
                        let mut responder = owner.lock().unwrap();
                        responder.cancel();
                        assert!(responder.stage_test_alias(&server_port, alias, now));
                    }
                    let (to_client, inbox) = tokio::sync::mpsc::channel(16);
                    assert!(send.send((caller, inbox)).is_ok());
                    loop {
                        tokio::select! {
                            Some(packet) = port.recv() => { let _ = to_client.try_send(packet); }
                            Some(packet) = server_port.recv() => { let _ = to_server.try_send(packet); }
                            event = events.recv() => {
                                if let shaman_quic::MultipathEvent::PathOpened { route_id, owner, .. } = event.unwrap() && owner.is_punched_direct() {
                                    handle.cancel_validation(route_id).await.unwrap();
                                    break;
                                }
                            }
                        }
                    }
                    // The responder spaces starts even across cancellation.
                    sleep(timing.pace).await;
                }
                assert!(
                    timeout(Duration::from_millis(150), attempts.recv())
                        .await
                        .is_err()
                );
                assert!(
                    timeout(Duration::from_millis(800), attempts.recv())
                        .await
                        .unwrap()
                        .is_some()
                );
                demand.upgrades = false;
                demand.standby = RelayStandby::Disabled;
                carrier.set_packet_demand(demand);
            }
            assert!(matches!(
                conn.check_health().await.unwrap(),
                H3HealthCheckOutcome::Compatible(_)
            ));
            drop((carrier, tasks, wait));
            handle.shutdown_abrupt().await;
            listener.abort();
            relay.shutdown().await.unwrap();
            harness.shutdown().await;
            return;
        }
        let (unready, pending) = tokio::sync::mpsc::channel(1);
        let (early, before_ready) = tokio::sync::oneshot::channel();
        assert!(early.send((prepare(), pending)).is_ok());
        let (second_loss, dropped) = tokio::sync::mpsc::channel(1);
        let (again, retry) = tokio::sync::oneshot::channel();
        let (blocked, lost) = tokio::sync::mpsc::channel(16);
        let (to_client, inbox) = tokio::sync::mpsc::channel(16);
        let (first, initial) = tokio::sync::oneshot::channel();
        let (next, fresh) = tokio::sync::oneshot::channel();
        let mut prepared = [before_ready, initial, retry, fresh].into_iter();
        let attempts = Arc::new(AtomicUsize::new(0));
        let count = attempts.clone();
        assert!(carrier.start_traversal(timing, move |network| {
            assert_eq!([1, 1, 1, 2][count.fetch_add(1, Ordering::Relaxed)], network);
            let entry = prepared.next();
            async move { entry?.await.ok() }
        }));
        // The first health response lacks readiness. Recover on this network.
        unready.closed().await;
        harness
            .seam
            .set_staged_transport_support(TransportSupport::from_features([
                TransportFeature::DirectProbes,
            ]));
        assert!(first.send((prepare(), lost)).is_ok());
        assert!(
            timeout(Duration::from_millis(20), server_port.recv())
                .await
                .is_err()
        );
        // A real offer succeeded. Drop the probe traffic until both windows
        // expire. The server must accept fresh reflection on the same pairing.
        let first = timeout(Duration::from_secs(1), server_port.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.kind, shaman_quic::packet::shared::Kind::Probe);
        blocked.closed().await;
        sleep(Duration::from_millis(50)).await;
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3Relay);
        assert!(matches!(
            conn.check_health().await.unwrap(),
            H3HealthCheckOutcome::Compatible(_)
        ));
        // Keep the network fixed for a second lost punch. Each attempt
        // needs fresh reflection on both sides, including the responder.
        let restage = || async {
            timeout(Duration::from_secs(1), async {
                while !owner
                    .lock()
                    .unwrap()
                    .stage_test_loopback(&server_port, std::time::Instant::now())
                {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("responder accepts fresh reflection after expiry");
        };
        restage().await;
        assert!(again.send((prepare(), dropped)).is_ok());
        timeout(Duration::from_secs(1), second_loss.closed())
            .await
            .unwrap();
        assert_eq!(attempts.load(Ordering::Relaxed), 3);
        restage().await;
        demand.network += 1;
        carrier.set_packet_demand(demand.clone());
        assert!(next.send((prepare(), inbox)).is_ok());
        for (mut port, tx) in [(server_port, to_server), (_client_port, to_client)] {
            tasks.spawn(async move {
                while let Some(packet) = port.recv().await {
                    let _ = tx.try_send(packet);
                }
            });
        }
        timeout(Duration::from_secs(2), async {
            while !carrier.has_validated_backup() || !server.primary().borrow().is_punched_direct()
            {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("second network punches through the original relay pairing");
        timeout(Duration::from_secs(1), status.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3DirectQuic);
        assert_eq!(attempts.load(Ordering::Relaxed), 4);
        assert_eq!(joins.attempts.load(Ordering::Relaxed), 0);
        // Traversal above used the existing primary without standby rights.
        // Now exercise a phone preparing new backups after each release.
        demand.standby = RelayStandby::Proactive;
        let mut lease = a;
        // Foreground idle and Low Data Mode both withdraw viewing demand.
        for (foreground, viewing, login) in [
            (true, false, true),
            (false, false, true),
            (true, true, false),
        ] {
            carrier.set_packet_demand(PacketDemand {
                foreground,
                standby: if viewing {
                    RelayStandby::Proactive
                } else {
                    RelayStandby::Disabled
                },
                relay: login.then(|| address.clone()),
                ..demand.clone()
            });
            while carrier.has_validated_backup() {
                sleep(Duration::from_millis(5)).await;
            }
            assert!(matches!(
                conn.check_health().await.unwrap(),
                H3HealthCheckOutcome::Compatible(_)
            ));
            drop(lease);
            carrier.set_packet_demand(demand.clone());
            lease = serving
                .accept_demand(&packets, &signer, wait.reach().await.unwrap())
                .await
                .unwrap();
            while !carrier.has_validated_backup() {
                sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(attempts.load(Ordering::Relaxed), 4);
        assert!(server.primary().borrow().is_punched_direct());
        harness
            .mutate_setting(SettingMutation::ServingEnabled { value: Some(false) })
            .await;
        timeout(Duration::from_secs(2), conn.quic_connection().closed())
            .await
            .expect("serving shutdown ends the punched pairing");
        drop((lease, carrier, tasks, wait));
        handle.shutdown_abrupt().await;
        listener.abort();
        relay.shutdown().await.unwrap();
        harness.shutdown().await;
        return;
    }
    // Keep a second, independently authenticated connection for the
    // revocation check. Both share the same pair of noq endpoints.
    let probe = conn;
    let probe_leases = (a, b);
    let (incoming, left) = join().await;
    // Drop the caller socket first on standby, then as primary. Hold the
    // second reproof open until the last viewer leaves.
    let proxy = tokio::net::TcpListener::bind(loopback_v4()).await.unwrap();
    let proxy_dialer = PqDialer::new().with_proxy(
        reqwest::Proxy::http(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
    );
    let (disconnect, cut) = tokio::sync::oneshot::channel();
    let (drop_primary, second_cut) = tokio::sync::oneshot::channel();
    let (recovering, blocked) = tokio::sync::oneshot::channel();
    let (resume, resumed) = tokio::sync::oneshot::channel();
    let destination = saved.local_addr().unwrap();
    let tunnel = tokio::spawn(async move {
        let (mut phone, _) = proxy.accept().await.unwrap();
        let mut upstream = TcpStream::connect(destination).await.unwrap();
        tokio::select! {
            _ = cut => {},
            _ = tokio::io::copy_bidirectional(&mut phone, &mut upstream) => panic!("caller ended early"),
        }
        drop(upstream);
        drop(phone);
        let (mut phone, _) = proxy.accept().await.unwrap();
        let mut upstream = TcpStream::connect(destination).await.unwrap();
        tokio::select! {
            _ = second_cut => {},
            _ = tokio::io::copy_bidirectional(&mut phone, &mut upstream) => panic!("primary ended early"),
        }
        drop(upstream);
        drop(phone);
        let (mut phone, _) = proxy.accept().await.unwrap();
        recovering.send(()).unwrap();
        resumed.await.unwrap();
        let mut upstream = TcpStream::connect(destination).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut phone, &mut upstream).await;
    });
    let joins = Arc::new(TestJoins {
        proxy: Mutex::new(Some(proxy_dialer)),
        peer: peer.clone(),
        packets: Mutex::new(Some(left)),
        attempts: AtomicUsize::new(0),
        login_checked: Default::default(),
    });
    let tcp = fresh_dial(
        &harness,
        &client,
        &target.config,
        &address,
        joins.clone(),
        true,
    )
    .await;
    assert_eq!(tcp.kind(), shaman_pairing::CarrierKind::Http2Tcp);
    assert_eq!(joins.attempts.load(Ordering::Relaxed), 0);
    tcp.give_up();
    let relay_h3 = fresh_dial(
        &harness,
        &client,
        &target.config,
        &address,
        joins.clone(),
        false,
    )
    .await;
    assert_eq!(relay_h3.kind(), shaman_pairing::CarrierKind::Http3Relay);
    drop(incoming);
    relay_h3.give_up();
    drop(relay_h3);
    // Interrupt direct UDP silently after opening two real subscriptions.
    let udp = tokio::net::UdpSocket::bind(loopback_v4()).await.unwrap();
    let mut direct = target.clone();
    direct.addr = udp.local_addr().unwrap();
    let c = client.local_addr().unwrap();
    let s = target.addr;
    let (forwarding, enabled) = tokio::sync::watch::channel(true);
    let (hold, mut held) = tokio::sync::watch::channel(false);
    let forward = tokio::spawn(async move {
        let mut buf = [0; 1500];
        loop {
            let (n, addr) = udp.recv_from(&mut buf).await.unwrap();
            if !*enabled.borrow() {
                continue;
            }
            held.wait_for(|blocked| !blocked).await.unwrap();
            udp.send_to(&buf[..n], if addr == c { s } else { c })
                .await
                .unwrap();
        }
    });
    let (conn, _) = H3PairingClient::connect_authenticated(&direct)
        .await
        .unwrap();
    let id = conn.stable_id();
    let mut updates = match conn.open_updates().await.unwrap() {
        H3UpdatesOpenOutcome::Stream(stream) => stream,
        _ => panic!("missing grant feed"),
    };
    updates.next().await.unwrap();
    let payload = harness.create_session_body(ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::Default,
    });
    let (status, _, body) = h3_send_decoded(
        &conn,
        Method::POST,
        "/v1/pairing/proxy/v1/sessions",
        Bytes::from(serde_json::to_vec(&payload).unwrap()),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let session: SessionSnapshot = serde_json::from_slice(&body).unwrap();
    let event_path = format!(
        "/v1/pairing/proxy/v1/sessions/{}/events",
        session.session.id
    );
    let mut events = conn
        .send_pairing_request(
            Request::get(event_path.as_str())
                .header(header::ACCEPT_ENCODING, "identity")
                .body(Full::new(Bytes::new()))
                .unwrap(),
        )
        .await
        .unwrap()
        .into_body();
    let stream = events.stream_id();
    wait_for_sse_substring(&mut events, &session.session.id.to_string()).await;
    let title_path = format!("/v1/pairing/proxy/v1/sessions/{}/title", session.session.id);
    // Prove useful output and a working control on each primary before
    // disturbing it again. Health on a new request alone misses a stalled SSE.
    let mut checkpoint = async |marker: &str, since: std::time::Instant| {
        let (status, _, _) = h3_send_decoded(
            &conn,
            Method::POST,
            &title_path,
            Bytes::from(format!(r#"{{"title":"{marker}"}}"#)),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let control = since.elapsed().as_micros();
        wait_for_sse_substring(&mut events, marker).await;
        assert_eq!(events.stream_id(), stream);
        assert_eq!(conn.stable_id(), id);
        eprintln!(
            "{marker} control_us={control} output_us={}",
            since.elapsed().as_micros()
        );
    };
    use shaman_pairing::{CustomCarrier, PacketDemand};
    let carrier = shaman_quic::DirectH3Carrier::new(conn.clone());
    let paths = conn.paths().unwrap();
    let mut demand = PacketDemand {
        relay: Some(address.clone()),
        ways: joins.clone(),
        server: harness.server_pin,
        upgrades: true,
        standby: RelayStandby::Proactive,
        foreground: true,
        network: 1,
        observations: Default::default(),
        changes: Arc::new(tokio::sync::watch::Sender::new(0)),
    };
    check_traversal_demand(&probe, &demand, &_client_port).await;
    let before = joins.attempts.load(Ordering::Relaxed);
    // No relay login or default gateway signal. The local path can still
    // carry output after a same-address network change.
    let local_only = PacketDemand {
        relay: None,
        standby: RelayStandby::Disabled,
        upgrades: false,
        ..demand.clone()
    };
    carrier.set_packet_demand(PacketDemand {
        network: 0,
        ..local_only.clone()
    });
    let direct_replies = || {
        conn.quic_connection()
            .path_progress(noq::PathId::ZERO)
            .unwrap()
            .on_path_responses
    };
    let earlier = direct_replies();
    carrier.set_packet_demand(local_only);
    timeout(
        Duration::from_millis(500),
        wait_until(|| direct_replies() > earlier, "local path revalidated"),
    )
    .await
    .expect("a local route is sufficient");
    checkpoint("local-only", std::time::Instant::now()).await;
    assert_eq!(joins.attempts.load(Ordering::Relaxed), before);
    carrier.set_packet_demand(demand.clone());
    carrier.set_packet_demand(demand.clone());
    assert!(!carrier.has_validated_backup());
    let a = serving
        .accept_demand(&packets, &signer, wait.reach().await.unwrap())
        .await
        .unwrap();
    while !carrier.has_validated_backup() {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(joins.attempts.load(Ordering::Relaxed), before + 1);
    disconnect.send(()).unwrap();
    let path =
        loop {
            let snapshot = paths.handle.snapshot().await.unwrap();
            if let Some(r) = snapshot.routes.iter().find(|r| {
                r.owner.relay_generation() == Some(2) && r.is_validated_permitted_survivor()
            }) && carrier.has_validated_backup()
            {
                break r.path_id;
            }
            sleep(Duration::from_millis(5)).await;
        };
    assert_eq!(joins.attempts.load(Ordering::Relaxed), before + 1);
    let validated = paths
        .handle
        .snapshot()
        .await
        .unwrap()
        .routes
        .into_iter()
        .find(|r| r.owner.is_relay() && r.is_validated_permitted_survivor())
        .unwrap()
        .path_id;
    assert_eq!(validated, path);
    assert_ne!(path, noq::PathId::ZERO);
    assert!(paths.validate(&a).await.is_err());
    let server = a.server().unwrap();
    assert_eq!(
        server.snapshot().await.unwrap().active_primary,
        Some(noq::PathId::ZERO)
    );
    let serving_task = tokio::spawn(a.serve(TEST_TIMEOUT));
    let lost_direct = std::time::Instant::now();
    forwarding.send_replace(false);
    timeout(TEST_TIMEOUT, async {
        loop {
            if paths.handle.snapshot().await.unwrap().active_primary == Some(path)
                && server.snapshot().await.unwrap().active_primary == Some(path)
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3Relay);
    checkpoint("first-relay", lost_direct).await;
    assert!(!carrier.has_validated_backup());
    // The serving view moves one connection, leaving the independent
    // packet probe in place. No endpoint infers the other leg's carrier.
    loop {
        let peers = harness.list_peers().await;
        if let Some(active) = peers[0].active_paths.iter().find(|path| {
            path.kind == shaman_protocol::ServingPathKind::RelayQuic && path.connections == 2
        }) {
            assert_eq!(
                active.this_device_carrier,
                Some(shaman_protocol::RelayLegCarrier::WebSocket)
            );
            assert_eq!(active.remote_carrier, None);
            break;
        }
        sleep(Duration::from_millis(5)).await;
    }
    // A promoted primary survives the last reader leaving mid-recovery.
    let lost_primary = std::time::Instant::now();
    drop_primary.send(()).unwrap();
    blocked.await.unwrap();
    let direct_challenges = || {
        conn.quic_connection()
            .path_stats(noq::PathId::ZERO)
            .unwrap()
            .frame_tx
            .path_challenge
    };
    let prior = direct_challenges();
    demand.network += 1;
    carrier.set_packet_demand(PacketDemand {
        standby: RelayStandby::Disabled,
        ..demand.clone()
    });
    timeout(
        Duration::from_millis(500),
        wait_until(
            || direct_challenges() > prior,
            "direct challenge while reproving",
        ),
    )
    .await
    .expect("a blocked relay proof must not block a network change");
    resume.send(()).unwrap();
    timeout(TEST_TIMEOUT, async {
        loop {
            let snapshot = paths.handle.snapshot().await.unwrap();
            if snapshot.routes.iter().any(|r| {
                r.owner.relay_generation() == Some(3)
                    && r.is_validated_permitted_survivor()
                    && Some(r.path_id) == snapshot.active_primary
            }) {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("promoted primary must complete fresh proof");
    checkpoint("recovered-relay", lost_primary).await;
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
    carrier.set_packet_demand(demand.clone());
    // Wait for the coordinator to own the switch, with direct proof still
    // unavailable. Withdrawing upgrade permission must cancel that work.
    let revalidating = async || {
        paths
            .handle
            .snapshot()
            .await
            .unwrap()
            .routes
            .iter()
            .any(|route| {
                route.owner.is_direct() && route.role == shaman_quic::PathRole::Revalidating
            })
    };
    demand.network += 1;
    carrier.set_packet_demand(demand.clone());
    while !revalidating().await {
        sleep(Duration::from_millis(2)).await;
    }
    carrier.set_packet_demand(PacketDemand {
        upgrades: false,
        standby: RelayStandby::Disabled,
        ..demand.clone()
    });
    timeout(Duration::from_millis(120), async {
        while revalidating().await {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("cancel switch-back before the validation timeout");
    assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3Relay);

    // On the next network, hold the proof until the reader has left
    // and returned. Navigation must not discard this network's switch.
    let available = std::time::Instant::now();
    hold.send_replace(true);
    forwarding.send_replace(true);
    demand.network += 1;
    carrier.set_packet_demand(demand.clone());
    while !revalidating().await {
        sleep(Duration::from_millis(2)).await;
    }
    carrier.set_packet_demand(PacketDemand {
        standby: RelayStandby::Disabled,
        ..demand.clone()
    });
    sleep(Duration::from_millis(45)).await;
    assert!(revalidating().await, "listing still wants the direct path");
    carrier.set_packet_demand(demand.clone());
    hold.send_replace(false);
    while server.snapshot().await.unwrap().active_primary != Some(noq::PathId::ZERO)
        || !carrier.has_validated_backup()
    {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3DirectQuic);
    checkpoint("returned-direct", available).await;

    #[cfg(feature = "test-support")]
    let (_dispatch, probe_owner, reflection) = {
        use shaman_pairing::{TransportFeature, TransportSupport};
        use shaman_quic::packet::shared::{Port, probes::ProbeTimings};
        let mut tasks = tokio::task::JoinSet::new();
        let ([caller_addr, server_addr], lab) = if let Some((case, _)) = _network {
            nat_lab::start(case, [c, s], &mut tasks).await
        } else {
            ([c, s], Arc::default())
        };
        let mut dispatch = |mut port: Port| {
            let (tx, rx) = tokio::sync::mpsc::channel(16);
            let observer = tx.clone();
            tasks.spawn(async move {
                while let Some(packet) = port.recv().await {
                    let _ = tx.try_send(packet);
                }
            });
            (rx, observer)
        };
        let timing = if matches!(_network, Some((_, false))) {
            ProbeTimings {
                window: Duration::from_millis(400),
                pace: Duration::from_millis(25),
                ..Default::default()
            }
        } else {
            ProbeTimings::default()
        };
        let now = std::time::Instant::now();
        let mut responder = servers
            .probes(peer.fingerprint(), harness.server_pin, || true)
            .with_timings(timing)
            .unwrap();
        assert!(responder.stage_test_alias(&server_port, server_addr, now));
        let owner = Arc::new(Mutex::new(responder));
        server.attach_probes(&owner).unwrap();
        let reflection = server_port
            .test_reflection("192.0.2.5:4001".parse().unwrap(), now)
            .unwrap();
        let (input, _) = dispatch(server_port);
        let mut caller = clients
            .probes(peer.fingerprint(), harness.server_pin, || true)
            .with_timings(timing)
            .unwrap();
        assert!(caller.stage_test_alias(&_client_port, caller_addr, now));
        let (inbox, attempt) = dispatch(_client_port);
        let mut prepared = Some((caller, inbox));
        let scheduler = server.clone();
        let responder = owner.clone();
        tasks.spawn(async move {
            scheduler.respond(responder, input).await;
        });
        harness
            .seam
            .set_staged_transport_support(TransportSupport::from_features([
                TransportFeature::DirectProbes,
            ]));
        assert!(
            updates
                .next()
                .await
                .unwrap()
                .transport_support
                .contains(TransportFeature::DirectProbes)
        );
        forwarding.send_replace(false);
        while !matches!(carrier.kind(), shaman_pairing::CarrierKind::Http3Relay) {
            sleep(Duration::from_millis(5)).await;
        }
        checkpoint("relay-before-punch", now).await;
        let started = std::time::Instant::now();
        demand.observations.network_changed(demand.network);
        let direct = || demand.observations.snapshot(harness.server_pin).ipv4.direct;
        use shaman_protocol::connectivity::DirectProbe;
        assert!(carrier.start_traversal(timing, move |_| std::future::ready(prepared.take())));
        if matches!(_network, Some((_, false))) {
            timeout(Duration::from_secs(2), async {
                while lab.sent.load(Ordering::Relaxed) == 0 {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            checkpoint("nat-during-attempt", started).await;
            timeout(TEST_TIMEOUT, attempt.closed())
                .await
                .expect("probe consumer exits at expiry");
            assert!(tasks.try_join_next().is_none(), "network lab exited");
            let expected = if matches!(_network, Some(("mtu", _))) {
                DirectProbe::Answered
            } else {
                DirectProbe::NoReply
            };
            assert_eq!(direct(), Some(expected), "{_network:?}");
            if matches!(_network, Some(("mtu", _))) {
                assert_eq!(
                    lab.dropped_size.load(Ordering::Relaxed),
                    1200,
                    "no direct QUIC MTU drop"
                );
            }
            assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3Relay);
            assert!(!server.primary().borrow().is_punched_direct());
            checkpoint("nat-fallback", std::time::Instant::now()).await;
            drop((events, updates, carrier, conn, tasks, wait));
            serving_task.abort();
            forward.abort();
            tunnel.abort();
            listener.abort();
            handle.shutdown_abrupt().await;
            relay.shutdown().await.unwrap();
            harness.shutdown().await;
            return;
        }
        loop {
            let snapshot = paths.handle.snapshot().await.unwrap();
            let serving = server.snapshot().await.unwrap();
            let punched = |snapshot: &shaman_quic::MultipathSnapshot| {
                snapshot.routes.iter().any(|r| {
                    Some(r.path_id) == snapshot.active_primary
                        && r.owner.is_punched_direct()
                        && r.is_validated_permitted_survivor()
                })
            };
            if punched(&snapshot) && punched(&serving) && carrier.has_validated_backup() {
                assert_eq!(snapshot.active_primary, serving.active_primary);
                assert!(snapshot.capacity.unwrap().usable_replacement_paths >= 1);
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3DirectQuic);
        assert_eq!(direct(), Some(DirectProbe::Validated));
        checkpoint("punched-direct", started).await;
        let descriptor = harness.server.descriptor();
        let response = harness
            .http
            .post(format!("{}/v1/settings", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&SettingMutation::ServingDiscovery { value: Some(false) })
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        checkpoint("advertising-off", std::time::Instant::now()).await;
        assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http3DirectQuic);
        assert!(carrier.has_validated_backup());
        (tasks, owner, reflection)
    };
    carrier.set_packet_demand(PacketDemand {
        standby: RelayStandby::Disabled,
        ..demand.clone()
    });
    while carrier.has_validated_backup() {
        sleep(Duration::from_millis(5)).await;
    }
    serving_task.await.unwrap();
    tunnel.await.unwrap();
    carrier.set_packet_demand(demand.clone());
    let temporary = serving
        .accept_demand(&packets, &signer, wait.reach().await.unwrap())
        .await
        .unwrap();
    while !carrier.has_validated_backup() {
        sleep(Duration::from_millis(5)).await;
    }
    // Login withdrawal cuts only the relay lease.
    carrier.set_packet_demand(PacketDemand {
        relay: None,
        ..demand.clone()
    });
    while carrier.has_validated_backup() {
        sleep(Duration::from_millis(5)).await;
    }
    drop(temporary);
    checkpoint("login-withdrawn", std::time::Instant::now()).await;
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
    carrier.set_packet_demand(demand);
    let a = serving
        .accept_demand(&packets, &signer, wait.reach().await.unwrap())
        .await
        .unwrap();
    while !carrier.has_validated_backup() {
        sleep(Duration::from_millis(5)).await;
    }
    let route = paths
        .handle
        .snapshot()
        .await
        .unwrap()
        .routes
        .into_iter()
        .find(|r| r.owner.is_relay() && r.is_validated_permitted_survivor())
        .unwrap();
    let path = route.path_id;
    #[cfg(feature = "test-support")]
    {
        assert!(server.primary().borrow().is_punched_direct());
        assert!(
            probe_owner
                .lock()
                .unwrap()
                .stage(reflection, std::time::Instant::now())
        );
    }
    // Exercise the actual serving binder, including its continuing peer cut
    // after the direct listener has gone away.
    let mut changes = server.subscribe_events();
    cut_listener();
    loop {
        if let shaman_quic::MultipathEvent::PolicyCutApplied {
            cut: shaman_quic::PolicyCut::DisableDirect,
            surviving_paths,
            ..
        } = changes.recv().await.unwrap()
        {
            assert_eq!(surviving_paths, vec![path]);
            break;
        }
    }
    assert_eq!(server.snapshot().await.unwrap().active_primary, Some(path));
    #[cfg(feature = "test-support")]
    {
        assert!(server.probe_owner().is_none());
        let request = shaman_pairing::probes::ProbeOffer {
            attempt: [3; 16],
            ready: true,
            lifetime_ms: shaman_pairing::probes::LIFETIME_MS,
            ipv4: Some("127.0.0.1:4002".parse().unwrap()),
            ipv6: None,
        };
        assert!(
            probe_owner
                .lock()
                .unwrap()
                .accept(request, std::time::Instant::now(), || true)
                .is_none()
        );
        let fresh = Arc::new(Mutex::new(servers.probes(
            peer.fingerprint(),
            harness.server_pin,
            || true,
        )));
        assert!(server.attach_probes(&fresh).is_none());
    }
    timeout(Duration::from_secs(2), async {
        while paths.handle.snapshot().await.unwrap().active_primary != Some(path) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the client follows the listener cut onto the surviving relay");
    forward.abort();
    let cut = paths.handle.snapshot().await.unwrap();
    assert_eq!(cut.active_primary, Some(path));
    assert!(cut.fresh_recovery.is_none());
    // Leave the event body unread while other streams use the backup.
    for i in 0..8 {
        let (status, _, _) = h3_send_decoded(
            &conn,
            Method::POST,
            &title_path,
            Bytes::from(format!(r#"{{"title":"handoff-{i}"}}"#)),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    wait_for_sse_substring(&mut events, "handoff-7").await;
    assert_eq!(events.stream_id(), stream);
    assert_eq!(conn.stable_id(), id);
    assert_eq!(handle.snapshot().total_accepted, 5);
    harness
        .update_peer(
            peer.fingerprint(),
            UpdatePeerRequest::holding([PeerCapability::SessionsRead]),
        )
        .await;
    assert_eq!(
        updates.next().await.unwrap().grant.capabilities,
        Some(vec![PeerCapability::SessionsRead])
    );
    // Fence the original subscription before restoring its snapshot by
    // byte join. Only new TCP connections see the byte-only listener.
    drop(events);
    let loss = paths
        .handle
        .apply_policy_cut(shaman_quic::PolicyCut::DisableRelay)
        .await
        .unwrap();
    assert!(loss.fresh_recovery.is_some());
    assert!(updates.next().await.is_err());
    drop((a, carrier));
    listener.abort();
    let _ = listener.await;
    byte_recovery(
        &event_path,
        saved,
        relay.address(),
        &target,
        &harness,
        joins,
    )
    .await;
    assert!(matches!(
        probe.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
    harness.remove_peer(peer.fingerprint()).await;
    probe.quic_connection().closed().await;
    drop(probe_leases);
    handle.shutdown_abrupt().await;
    drop(wait);
    relay.shutdown().await.unwrap();
    harness.shutdown().await;
}

// A second connection starts on the relay. No reflected candidates are
// available. Failed preparation must leave the authenticated pairing useful.
async fn check_traversal_demand(
    conn: &H3PairingConnection,
    demand: &shaman_pairing::PacketDemand,
    _port: &shaman_quic::packet::shared::Port,
) {
    use shaman_pairing::CustomCarrier;
    use shaman_quic::packet::shared::probes::ProbeTimings;
    use shaman_thin_client::{AppSceneState, DeviceVisibility};
    let carrier = shaman_quic::DirectH3Carrier::new(conn.clone());
    let device = DeviceVisibility::new();
    let report = |network| {
        carrier.set_packet_demand(shaman_pairing::PacketDemand {
            upgrades: !device.is_low_data_mode(),
            standby: if device.wants_backup("desk", true) {
                RelayStandby::Proactive
            } else {
                RelayStandby::Disabled
            },
            foreground: !device.is_backgrounded(),
            network,
            ..demand.clone()
        })
    };
    device.report_scene_state("scene", AppSceneState::ForegroundActive);
    device.bind_window_scene(1, "scene".into());
    report(1);
    let (tx, mut attempts) = tokio::sync::mpsc::channel(4);
    let cooldown = Duration::from_millis(200);
    #[cfg(feature = "test-support")]
    let reflect = || {
        let evidence = _port
            .test_reflection("192.0.2.5:4001".parse().unwrap(), std::time::Instant::now())
            .unwrap();
        conn.paths()
            .unwrap()
            .record_test_reflection(evidence)
            .unwrap();
    };
    #[cfg(feature = "test-support")]
    reflect();
    assert_eq!(
        ProbeTimings::default().punch_retry,
        [10, 30, 60, 300].map(Duration::from_secs)
    );
    assert!(carrier.start_traversal(
        ProbeTimings {
            readiness_retry: cooldown,
            ..Default::default()
        },
        move |network| {
            tx.try_send(network).unwrap();
            std::future::ready(None)
        }
    ));
    let quiet = Duration::from_millis(15);
    assert_eq!(timeout(cooldown, attempts.recv()).await.unwrap(), Some(1));
    device.set_low_data_mode(true);
    device.set_window_visible_session(1, Some("desk/1".into()));
    report(1);
    assert!(timeout(quiet, attempts.recv()).await.is_err());
    device.set_low_data_mode(false);
    report(1);
    assert_eq!(attempts.recv().await, Some(1));
    device.report_scene_state("scene", AppSceneState::Background);
    report(1);
    assert!(timeout(cooldown + quiet, attempts.recv()).await.is_err());
    device.report_scene_state("scene", AppSceneState::ForegroundActive);
    report(1);
    assert!(timeout(quiet, attempts.recv()).await.is_err());
    assert_eq!(
        timeout(cooldown * 3, attempts.recv()).await.unwrap(),
        Some(1)
    );
    #[cfg(feature = "test-support")]
    {
        // A stale ready flag must not skip the delay, even on resubscription.
        assert!(timeout(quiet, attempts.recv()).await.is_err());
        device.set_low_data_mode(true);
        report(1);
        assert!(timeout(quiet, attempts.recv()).await.is_err());
        reflect();
        assert!(timeout(quiet, attempts.recv()).await.is_err());
        device.set_low_data_mode(false);
        report(1);
        assert_eq!(
            timeout(cooldown / 2, attempts.recv()).await.unwrap(),
            Some(1)
        );
        assert!(timeout(quiet, attempts.recv()).await.is_err());
    }
    // Two network changes in the background should result in one revalidation
    // when a route returns, even when the generation then stays unchanged.
    let quic = conn.quic_connection();
    let responses = || {
        quic.path_progress(noq::PathId::ZERO)
            .unwrap()
            .on_path_responses
    };
    let before = responses();
    device.report_scene_state("scene", AppSceneState::Background);
    report(2);
    report(3);
    assert!(timeout(quiet, attempts.recv()).await.is_err());
    assert_eq!(responses(), before);
    device.report_scene_state("scene", AppSceneState::ForegroundActive);
    report(3);
    assert_eq!(timeout(cooldown, attempts.recv()).await.unwrap(), Some(3));
    timeout(
        cooldown * 2,
        wait_until(|| responses() > before, "resumed relay probe"),
    )
    .await
    .expect("revalidate the existing path on resume");
    assert_eq!(quic.path_ids(), [noq::PathId::ZERO]);
    report(4);
    assert_eq!(timeout(cooldown, attempts.recv()).await.unwrap(), Some(4));
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
}

pub(super) fn test_joins(peer: &IdentitySigner) -> Arc<TestJoins> {
    Arc::new(TestJoins {
        proxy: Mutex::new(None),
        packets: Mutex::new(None),
        peer: peer.clone(),
        attempts: AtomicUsize::new(0),
        login_checked: Default::default(),
    })
}

pub(super) struct TestJoins {
    proxy: Mutex<Option<shaman_pairing::relay::v2::PqDialer>>,
    packets: Mutex<Option<shaman_pairing::relay::PacketLeg>>,
    peer: IdentitySigner,
    attempts: AtomicUsize,
    login_checked: tokio::sync::Notify,
}
impl shaman_pairing::RelayWays for TestJoins {
    fn packet_login(&self, relay: &str) -> bool {
        self.login_checked.notify_one();
        self.chosen(relay)
    }

    fn served_through(&self, _: &str) -> Option<String> {
        None
    }
    fn chosen(&self, _: &str) -> bool {
        true
    }
    fn join_packet(
        &self,
        address: String,
        server: Fingerprint,
        _: shaman_pairing::Wanted,
    ) -> shaman_pairing::PacketJoin {
        self.attempts.fetch_add(1, Ordering::Relaxed);
        let leg = self.packets.lock().unwrap().take();
        let peer = self.peer.clone();
        let proxy = if leg.is_none() {
            self.proxy.lock().unwrap().take()
        } else {
            None
        };
        Box::pin(async move {
            if leg.is_some() {
                return leg;
            }
            let dialer = proxy.unwrap_or_default();
            shaman_pairing::relay::PacketDialer::new(&dialer, &address, TEST_TIMEOUT)
                .join(&peer, server)
                .await
                .ok()
        })
    }
    fn join(
        &self,
        relay: String,
        server: Fingerprint,
        _: shaman_pairing::Wanted,
    ) -> shaman_pairing::RelayJoin {
        let peer = self.peer.clone();
        Box::pin(async move {
            let stream = shaman_pairing::relay::v2::PqDialer::new()
                .join(&relay, &peer, server, TEST_TIMEOUT, Default::default())
                .await
                .map_err(|_| io::Error::other("byte join failed"))?;
            Ok(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
        })
    }
}

async fn fresh_dial(
    harness: &RealPairingHarness,
    client: &Endpoint,
    config: &H3PairingClientConfig,
    address: &str,
    joins: Arc<TestJoins>,
    direct: bool,
) -> shaman_pairing::Carrier {
    use shaman_pairing::{
        ConnectionHealthResult, DirectAddressPolicy, DirectIpEndpoint, DirectProxies,
        DirectQuicConfig, GivenRelays, IdentityMaterial, IpProvenance, Keepalive, OsHostResolver,
        PinnedTls, StagedDialInput, StagedDirectWay, UnsupportedWslTransport, Wanted, WayDialer,
        dial_staged_input, verify_connection_health,
    };
    let relays = GivenRelays::default();
    let tls = PinnedTls::new(
        harness.server_pin,
        &IdentityMaterial::new(joins.peer.clone()),
        None,
    )
    .unwrap();
    assert!(relays.set(joins).is_ok());
    let dialer = WayDialer {
        proxies: DirectProxies::given("", ""),
        relays,
        wsl: Arc::new(UnsupportedWslTransport),
        server: harness.server_pin,
        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
        handshake_timeout: TEST_TIMEOUT,
        direct_head_start: Duration::from_millis(500),
        direct_retry_interval: TEST_TIMEOUT,
        keepalive: Keepalive {
            interval: TEST_TIMEOUT,
            timeout: TEST_TIMEOUT,
        },
        keepalive_pause: None,
        direct_quic: DirectQuicConfig::with_dialer(Arc::new(
            shaman_quic::DirectH3Dialer::with_endpoint(client.clone(), config.clone()),
        )),
    };
    let mut input = StagedDialInput {
        relays: vec![address.to_string()],
        ..Default::default()
    };
    if direct {
        input.recent_direct.push(StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                harness.h2_addr,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap(),
        ));
    }
    let (_interest, wanted) = tokio::sync::watch::channel(());
    let carrier = dial_staged_input(
        input,
        tls,
        dialer,
        Arc::new(OsHostResolver::default()),
        Default::default(),
        Wanted(wanted),
    )
    .await
    .expect("fresh dial")
    .carrier;
    assert!(matches!(
        verify_connection_health(&carrier, PairingProtocol::CURRENT, TEST_TIMEOUT).await,
        ConnectionHealthResult::Compatible(_)
    ));
    carrier
}

async fn byte_recovery(
    event_path: &str,
    listener: std::net::TcpListener,
    live: SocketAddr,
    target: &H3PairingDialTarget<'_>,
    harness: &RealPairingHarness,
    joins: Arc<TestJoins>,
) {
    use shaman_relay_protocol::v2::{RelayMessage, ServerMessage};
    let address = format!("http://{}", listener.local_addr().unwrap());
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let proxy = tokio::spawn(async move {
        let mut tunnels = tokio::task::JoinSet::new();
        loop {
            let (mut inbound, _) = listener.accept().await.unwrap();
            tunnels.spawn(async move {
                let mut outbound = TcpStream::connect(live).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
            });
        }
    });
    let signer = harness.seam.identity_signer().await.unwrap();
    let dialer = shaman_pairing::relay::v2::PqDialer::new();
    let (mut wait, _) = dialer.open(&address, &signer, TEST_TIMEOUT).await.unwrap();
    wait.say(&ServerMessage::Wait).await.unwrap();
    assert!(matches!(wait.hear().await, Some(RelayMessage::Waiting)));
    let tcp = harness.h2_addr;
    let relay = address.clone();
    let serving = tokio::spawn(async move {
        let Some(RelayMessage::Reach { join }) = wait.hear().await else {
            panic!("missing byte reach")
        };
        let mut joined = dialer
            .accept(&relay, &signer, join.0, TEST_TIMEOUT, Default::default())
            .await
            .unwrap();
        let mut service = TcpStream::connect(tcp).await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut joined, &mut service).await;
    });
    let carrier = fresh_dial(
        harness,
        target.endpoint,
        &target.config,
        &address,
        joins,
        false,
    )
    .await;
    assert_eq!(carrier.kind(), shaman_pairing::CarrierKind::Http2Relay);
    let mut req = Request::get(event_path)
        .body(Full::new(Bytes::new()))
        .unwrap();
    req.headers_mut().extend(PairingProtocol::CURRENT.stated());
    let response = carrier.clone().send(req).await.ok().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    wait_for_sse_substring(&mut decoded(response).into_body(), "handoff-7").await;
    carrier.give_up();
    serving.abort();
    proxy.abort();
}

#[path = "packet_viewing.rs"]
mod viewing;
