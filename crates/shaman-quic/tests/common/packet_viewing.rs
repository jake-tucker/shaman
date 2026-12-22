//! Phone viewing through the real redeemer, QUIC scheduler and two WebSockets.
use super::{packet_fixture::PacketFixture, *};
use shaman_pairing::{
    Carrier, ConnectionCheckOrReplaceOutcome, CustomCarrier, DirectAddressPolicy, GivenIdentity,
    IdentityMaterial, Redeemer, RedeemerTimings, StoredRemote,
    pq::AuthenticatedServerConnection,
    relay::{PacketDialer, v2::PqDialer},
};
use shaman_protocol::{Remote, RemoteStatus, ServingPathKind};
use shaman_quic::{DirectH3Carrier, MultipathConfig, MultipathTimings, packet::PacketRoutes};
use shaman_thin_client::{AppSceneState, DeviceVisibility, follow_packet_viewing};
use tokio::sync::watch;

const SILENCE: Duration = Duration::from_millis(210);
const INTERVAL: Duration = Duration::from_millis(160);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phone_viewing_batches_idle_traffic_and_pauses_across_background_offline_and_wake() {
    timeout(TEST_TIMEOUT, phone(Scenario::Viewing))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn losing_both_wifi_routes_promotes_one_healthy_replacement_on_time() {
    timeout(TEST_TIMEOUT, phone(Scenario::LoseBoth))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn surviving_standby_preserves_in_flight_action_and_publisher_over_fresh_dial() {
    timeout(TEST_TIMEOUT, phone(Scenario::LoseDirect))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_speculative_standby_waits_for_capacity_before_joining_or_reproving() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::Standby))
        .await
        .unwrap();
}

#[derive(PartialEq)]
enum Scenario {
    Viewing,
    LoseDirect,
    LoseBoth,
}

async fn session_count(harness: &RealPairingHarness) -> usize {
    harness
        .http
        .get(format!(
            "{}/v1/sessions",
            harness.server.descriptor().base_url
        ))
        .bearer_auth(&harness.server.descriptor().token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Vec<Value>>()
        .await
        .unwrap()
        .len()
}

struct Phone<'a> {
    harness: &'a RealPairingHarness,
    fixture: &'a PacketFixture,
    packets: PacketDialer<'a>,
    wait: shaman_pairing::relay::PacketWait,
    signer: IdentitySigner,
    peer: IdentitySigner,
    serving: PacketRoutes,
    server_addr: std::net::SocketAddr,
    conn: H3PairingConnection,
    health: shaman_pairing::PairingHealth,
    proxy: tokio::net::TcpListener,
    joins: Arc<TestJoins>,
    wifi: watch::Sender<bool>,
    replies: watch::Sender<bool>,
}

fn phone_config() -> MultipathConfig {
    assert_eq!(
        MultipathTimings::default().probe_interval,
        Duration::from_secs(15)
    );
    MultipathConfig::default().with_timings(
        MultipathTimings::default()
            .with_suspect_silence_timeout(SILENCE)
            .with_probe_interval(INTERVAL)
            .with_poll_tick(Duration::from_millis(5)),
    )
}

async fn with_phone(config: MultipathConfig, check: impl AsyncFnOnce(Phone<'_>)) {
    let harness = RealPairingHarness::start("phone-viewing").await;
    let signer = harness.seam.identity_signer().await.unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [91; 32]);
    let fixture = PacketFixture::start(signer.identity(), peer.identity()).await;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT);
    let wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &signer).await;
    let tls = QuicTlsServerConfig::new(
        &signer,
        harness.seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let bind = |tls| {
        PacketRoutes::bind(
            std::net::UdpSocket::bind(loopback_v4()).unwrap(),
            tls,
            config.clone(),
        )
        .unwrap()
    };
    let (server, serving) = bind(Some(tls.clone().into_noq_server_config()));
    let (client, calling) = bind(None);
    let (binder, _cut) = harness.seam.multipath_h3_binder();
    let handle = H3PairingServer::start(
        server,
        tls,
        harness.seam.handshake_admission(),
        Arc::new(binder),
        H3PairingServerConfig::default().with_packet_routes(serving.clone()),
    )
    .unwrap();
    harness
        .enroll_peer_over_h3(
            &Endpoint::client(loopback_v4()).unwrap(),
            &peer,
            PeerGrantPreset::Full.grant(),
            "fixture",
        )
        .await;

    // Both Wi-Fi routes silently stop forwarding. A new TCP dial is independent.
    let (wifi, reachable) = watch::channel(true);
    let (replies, return_path) = watch::channel(true);
    let udp = tokio::net::UdpSocket::bind(loopback_v4()).await.unwrap();
    let target = H3PairingDialTarget::new(
        &client,
        harness.server_pin,
        &peer,
        udp.local_addr().unwrap(),
    )
    .with_config(H3PairingClientConfig::default().with_packet_routes(calling));
    let c = client.local_addr().unwrap();
    let s = handle.local_addr().unwrap();
    let direct = tokio::spawn(async move {
        let mut buf = [0; 1500];
        loop {
            let (n, addr) = udp.recv_from(&mut buf).await.unwrap();
            if *reachable.borrow() && (addr == c || *return_path.borrow()) {
                udp.send_to(&buf[..n], if addr == c { s } else { c })
                    .await
                    .unwrap();
            }
        }
    });
    let proxy = tokio::net::TcpListener::bind(loopback_v4()).await.unwrap();
    let proxy_dialer = PqDialer::new().with_proxy(
        reqwest::Proxy::http(format!("http://{}", proxy.local_addr().unwrap())).unwrap(),
    );
    let (conn, health) = H3PairingClient::connect_authenticated(&target)
        .await
        .unwrap();
    let joins = Arc::new(TestJoins {
        proxy: Mutex::new(Some(proxy_dialer)),
        packets: Mutex::new(None),
        peer: peer.clone(),
        attempts: AtomicUsize::new(0),
        login_checked: Default::default(),
    });
    check(Phone {
        harness: &harness,
        fixture: &fixture,
        packets,
        wait,
        signer,
        peer,
        serving,
        server_addr: s,
        conn,
        health,
        proxy,
        joins,
        wifi,
        replies,
    })
    .await;
    direct.abort();
    handle.shutdown_abrupt().await;
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
    harness.shutdown().await;
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Recovery {
    Standby,
    Primary,
    OnlyRelay,
    RetiringRelay,
    RetiringPrimary,
    DirectSurvivor,
    LowDataDirect,
}

impl Recovery {
    fn reserve(self) -> u32 {
        // The third path consumes one slot before the handoff.
        match self {
            Self::DirectSurvivor | Self::LowDataDirect => 1,
            _ => 2,
        }
    }

    fn retires_during_validation(self) -> bool {
        matches!(self, Self::RetiringRelay | Self::RetiringPrimary)
    }

    fn disables_standby(self) -> bool {
        matches!(
            self,
            Self::OnlyRelay | Self::RetiringRelay | Self::RetiringPrimary | Self::LowDataDirect
        )
    }

    fn speculative(self) -> bool {
        matches!(
            self,
            Self::Standby | Self::DirectSurvivor | Self::LowDataDirect
        )
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promoted_relay_can_spend_the_reserve_on_transport_recovery() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::Primary))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_only_remaining_relay_can_recover_during_a_network_handoff() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::OnlyRelay))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_surviving_direct_path_preserves_the_reserve_while_there_is_no_primary() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::DirectSurvivor))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_data_releases_the_lease_when_a_direct_survivor_awaits_revalidation() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::LowDataDirect))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_data_keeps_the_only_replacement_while_its_predecessor_retires() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::RetiringRelay))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_data_keeps_a_primary_replacement_when_the_direct_path_is_suspect() {
    timeout(TEST_TIMEOUT, credit_recovery(Recovery::RetiringPrimary))
        .await
        .unwrap();
}

async fn wait_snapshot(
    handle: &shaman_quic::ClientMultipathHandle,
    ready: impl Fn(&shaman_quic::MultipathSnapshot) -> bool,
) -> shaman_quic::MultipathSnapshot {
    let mut events = handle.subscribe_events();
    loop {
        let snapshot = handle.snapshot().await.unwrap();
        if ready(&snapshot) {
            return snapshot;
        }
        events.recv().await.unwrap();
    }
}

async fn credit_recovery(recovery: Recovery) {
    with_phone(
        phone_config().with_reserved_spare_paths(recovery.reserve()),
        async |phone| disconnect_relay(phone, recovery).await,
    )
    .await;
}

async fn disconnect_relay(phone: Phone<'_>, recovery: Recovery) {
    let Phone {
        harness,
        fixture,
        packets,
        mut wait,
        signer,
        serving,
        conn,
        server_addr,
        proxy,
        joins,
        wifi,
        replies,
        ..
    } = phone;
    let destination = fixture.saved.local_addr().unwrap();
    let (pause_original, pause_requested) = tokio::sync::oneshot::channel();
    let (original_paused, wait_for_pause) = tokio::sync::oneshot::channel();
    let (disconnect, cut) = tokio::sync::oneshot::channel();
    let (reconnecting, mut reproof) = tokio::sync::oneshot::channel();
    let paths = conn.paths().unwrap();
    let (replacement_paused, wait_for_replacement) = tokio::sync::oneshot::channel();
    let hold = recovery
        .retires_during_validation()
        .then(|| paths.handle.subscribe_events());
    let tunnel = tokio::spawn(async move {
        let (mut phone, _) = proxy.accept().await.unwrap();
        let mut upstream = TcpStream::connect(destination).await.unwrap();
        tokio::select! {
            _ = pause_requested => {},
            _ = tokio::io::copy_bidirectional(&mut phone, &mut upstream) => panic!("standby closed early"),
        }
        original_paused.send(()).unwrap();
        cut.await.unwrap();
        drop((upstream, phone));
        let (mut phone, _) = proxy.accept().await.unwrap();
        reconnecting.send(()).unwrap();
        let mut upstream = TcpStream::connect(destination).await.unwrap();
        let forward = tokio::io::copy_bidirectional(&mut phone, &mut upstream);
        tokio::pin!(forward);
        if let Some(mut events) = hold {
            // Pause the new tunnel once the association is proven and
            // before the replacement can validate at both ends.
            let opened = async {
                loop {
                    if let shaman_quic::MultipathEvent::PathOpened { owner, .. } =
                        events.recv().await.unwrap()
                        && owner.relay_generation() == Some(2)
                    {
                        break;
                    }
                }
            };
            tokio::select! {
                biased;
                _ = opened => {}
                _ = &mut forward => panic!("tunnel closed before replacement"),
            }
            let (resume, resumed) = tokio::sync::oneshot::channel();
            replacement_paused.send(resume).unwrap();
            resumed.await.unwrap();
        }
        let _ = forward.await;
    });
    use shaman_quic::{RouteDescriptor, RouteOwner};
    let capacity = || {
        conn.quic_connection()
            .multipath_capacity()
            .unwrap()
            .usable_replacement_paths
    };
    wait_until(|| capacity() == 3, "all peer path IDs available").await;
    let carrier = DirectH3Carrier::new(conn.clone());
    let mut demand = shaman_pairing::PacketDemand {
        relay: Some(fixture.address.clone()),
        ways: joins.clone(),
        server: harness.server_pin,
        upgrades: false,
        standby: shaman_pairing::RelayStandby::Proactive,
        foreground: true,
        network: 1,
        observations: Default::default(),
        changes: Arc::new(watch::Sender::new(0)),
    };
    if recovery == Recovery::Standby {
        // Occupy the only speculative slot before the viewer arrives.
        let sink = tokio::net::UdpSocket::bind(loopback_v4()).await.unwrap();
        let (occupied, _) = paths
            .handle
            .open_standby(RouteDescriptor::from_remote(
                RouteOwner::Direct,
                sink.local_addr().unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(capacity(), 2);
        carrier.set_packet_demand(demand.clone());
        sleep(Duration::from_millis(50)).await;
        assert_eq!(joins.attempts.load(Ordering::Relaxed), 0);
        paths.handle.cancel_validation(occupied).await.unwrap();
    } else {
        carrier.set_packet_demand(demand.clone());
    }
    let relay = serving
        .accept_demand(&packets, &signer, wait.reach().await.unwrap())
        .await
        .unwrap();
    wait_until(
        || carrier.has_validated_backup(),
        "standby after replenishment",
    )
    .await;
    assert_eq!(capacity(), 2);

    let standby = paths
        .handle
        .snapshot()
        .await
        .unwrap()
        .routes
        .into_iter()
        .find(|r| r.owner.is_relay() && r.is_validated_permitted_survivor())
        .unwrap();
    let revoke = match recovery {
        Recovery::Primary | Recovery::RetiringPrimary => {
            if recovery == Recovery::RetiringPrimary {
                // Keep the failed direct route open for possible later switch-back.
                wifi.send_replace(false);
                paths
                    .handle
                    .mark_path_doubtful(noq::PathId::ZERO)
                    .await
                    .unwrap();
            }
            paths.handle.promote_route(standby.route_id).await.unwrap();
            None
        }
        Recovery::DirectSurvivor | Recovery::LowDataDirect => {
            let (route, punched) = paths
                .handle
                .open_and_validate_standby(RouteDescriptor::from_remote(
                    RouteOwner::PunchedDirect,
                    server_addr,
                ))
                .await
                .unwrap();
            paths.handle.promote_route(route).await.unwrap();
            assert_eq!(
                paths.handle.snapshot().await.unwrap().active_primary,
                Some(punched)
            );
            Some(shaman_quic::PolicyCut::DisablePunchedDirect)
        }
        Recovery::OnlyRelay | Recovery::RetiringRelay => {
            Some(shaman_quic::PolicyCut::DisableDirect)
        }
        Recovery::Standby => None,
    };

    // Delay any new path IDs on both legs until we observe whether
    // the caller tries to spend its credential at the reserve.
    replies.send_replace(false);
    pause_original.send(()).unwrap();
    wait_for_pause.await.unwrap();
    if let Some(cut) = revoke {
        paths.handle.update_network(true, Some(2));
        paths.handle.apply_policy_cut(cut).await.unwrap();
        assert_eq!(paths.handle.snapshot().await.unwrap().active_primary, None);
    }
    if recovery.disables_standby() {
        demand.standby = shaman_pairing::RelayStandby::Disabled;
        carrier.set_packet_demand(demand.clone());
    }
    assert_eq!(capacity(), recovery.reserve());
    if recovery == Recovery::LowDataDirect {
        let snapshot = wait_snapshot(&paths.handle, |s| {
            !s.routes
                .iter()
                .any(|r| r.owner.is_relay() && r.is_validated_permitted_survivor())
        })
        .await;
        assert!(
            snapshot
                .routes
                .iter()
                .any(|r| r.owner.is_direct() && r.is_validated_permitted_survivor())
        );
        assert_eq!(snapshot.active_primary, None);
    }
    disconnect.send(()).unwrap();
    let speculative = recovery.speculative();
    if speculative {
        wait_until(|| !carrier.has_validated_backup(), "lost standby").await;
        assert!(
            timeout(Duration::from_millis(50), &mut reproof)
                .await
                .is_err(),
            "reproof started without replacement credit"
        );
        replies.send_replace(true);
    } else {
        timeout(Duration::from_millis(350), &mut reproof)
            .await
            .expect("a primary or sole relay must be able to spend the reserve")
            .unwrap();
    }
    if revoke.is_some() {
        paths.handle.resume_network(2, None).await.unwrap();
    }
    if recovery.retires_during_validation() {
        let resume = wait_for_replacement.await.unwrap();
        conn.quic_connection()
            .path(standby.path_id)
            .unwrap()
            .close()
            .unwrap();
        wait_snapshot(&paths.handle, |s| {
            !s.routes
                .iter()
                .any(|r| r.path_id == standby.path_id && r.is_validated_permitted_survivor())
        })
        .await;
        // Force a new report only after the old path is gone. This fixture has
        // no automatic probes. With standby disabled, only a viewer keeping
        // the replacement checks the new report's relay login. A generic
        // change notification can also come from opening the replacement.
        let recheck = test_joins(&joins.peer);
        demand.ways = recheck.clone();
        demand.upgrades = true;
        carrier.set_packet_demand(demand);
        timeout(Duration::from_millis(350), recheck.login_checked.notified())
            .await
            .expect("viewer did not retain the replacement after retirement");
        assert_eq!(recheck.attempts.load(Ordering::Relaxed), 0);
        let snapshot = paths.handle.snapshot().await.unwrap();
        if recovery == Recovery::RetiringPrimary {
            assert!(snapshot.active_primary.is_none());
            assert!(
                snapshot
                    .routes
                    .iter()
                    .any(|r| r.owner.is_direct() && r.is_validated_permitted_survivor())
            );
        }
        assert!(
            snapshot
                .routes
                .iter()
                .any(|r| r.owner.relay_generation() == Some(2)
                    && r.role == shaman_quic::PathRole::Validating
                    && r.permitted),
            "retiring the old relay cancelled its pending replacement"
        );
        resume.send(()).unwrap();
    }
    if recovery == Recovery::LowDataDirect {
        assert!(
            timeout(Duration::from_millis(50), &mut reproof)
                .await
                .is_err()
        );
        assert!(!carrier.has_validated_backup());
    } else if speculative {
        reproof.await.unwrap();
        wait_until(|| carrier.has_validated_backup(), "reproved standby").await;
        assert_eq!(
            paths.handle.snapshot().await.unwrap().active_primary,
            Some(noq::PathId::ZERO)
        );
    } else {
        wait_snapshot(&paths.handle, |s| {
            s.routes.iter().any(|r| {
                r.owner.relay_generation() == Some(2)
                    && r.is_validated_permitted_survivor()
                    && Some(r.path_id) == s.active_primary
            })
        })
        .await;
        replies.send_replace(true);
    }
    assert_eq!(joins.attempts.load(Ordering::Relaxed), 1);
    assert!(matches!(
        conn.check_health().await.unwrap(),
        H3HealthCheckOutcome::Compatible(_)
    ));
    drop((relay, carrier, conn, wait));
    tunnel.abort();
}

async fn phone(scenario: Scenario) {
    with_phone(phone_config(), async |phone| view(phone, scenario).await).await;
}

async fn view(phone: Phone<'_>, scenario: Scenario) {
    let Phone {
        harness,
        fixture,
        packets,
        mut wait,
        signer,
        peer,
        serving,
        conn,
        health,
        proxy,
        joins,
        wifi,
        replies,
        ..
    } = phone;
    let destination = fixture.saved.local_addr().unwrap();
    let mut online = wifi.subscribe();
    let lose_both = scenario == Scenario::LoseBoth;
    let tunnel = tokio::spawn(async move {
        let (mut phone, _) = proxy.accept().await.unwrap();
        let mut upstream = TcpStream::connect(destination).await.unwrap();
        tokio::select! {
            _ = online.changed(), if lose_both => std::future::pending::<()>().await,
            _ = tokio::io::copy_bidirectional(&mut phone, &mut upstream) => {},
        }
    });
    let dir = TempDir::new().unwrap();
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(IdentityMaterial::new(peer))),
        RedeemerTimings {
            direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
            ..Default::default()
        },
    )
    .unwrap();
    redeemer.reach_relays_through(joins.clone());
    let origin = harness.server_pin.to_hex();
    let way = Way::Direct(harness.h2_addr);
    let stored = StoredRemote {
        remote: Remote {
            edit_revision: Default::default(),
            name: "desk".into(),
            fingerprint: origin.clone(),
            ways: vec![way.clone(), Way::Relay(fixture.address.clone())],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: Some(vec![PeerCapability::SessionsRead]),
            posture_ceiling: Some(PostureCeiling::Ask),
            identity: None,
            network_sharing: Default::default(),
        },
        server_pin: harness.server_pin,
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
    let pairing = redeemer
        .staged_pairing_client(&stored)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    let facts = AuthenticatedServerConnection::from_verified_identity(
        conn.server_facts().peer_identity().clone(),
        &harness.server_pin,
    )
    .unwrap();
    let carrier = DirectH3Carrier::new(conn.clone());
    let mut standing = Carrier::from_custom(carrier.clone(), facts);
    standing.verified_health = Some(Arc::new(health));
    pairing.over(&way).install_standing(standing);
    if scenario == Scenario::Viewing {
        // Keep the isolated relay offered when the session request starts the feed.
        let _feed = pairing.try_claim_pairing_feed().unwrap();
        // A desktop reader on this same direct connection must not spend
        // a relay association. The phone below should still prepare one.
        let session: SessionSnapshot = harness
            .http
            .post(format!(
                "{}/v1/sessions",
                harness.server.descriptor().base_url
            ))
            .bearer_auth(&harness.server.descriptor().token)
            .json(&harness.create_session_body(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let (_tx, logins) = watch::channel(shaman_protocol::RelayListing {
            instance: uuid::Uuid::new_v4(),
            revision: 0,
            relays: vec![],
        });
        let request = Request::get(format!("/v1/sessions/{}/events", session.session.id))
            .body(Full::<Bytes>::default())
            .unwrap();
        let shaman_pairing::Carried::Answered(mut response) = redeemer
            .ask_remote("desk", request, None, 0)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
        else {
            panic!("missing stream")
        };
        assert_eq!(response.status(), StatusCode::OK);
        let _app = redeemer.open_app(logins);
        wait_for_sse_substring(response.body_mut(), "session_snapshot").await;
        sleep(INTERVAL).await;
        assert_eq!(joins.attempts.load(Ordering::Relaxed), 0);
    }
    let device = Arc::new(DeviceVisibility::new());
    let (network, network_rx) = watch::channel(true);
    let (_logins, login_rx) = watch::channel(0);
    let follower = tokio::spawn({
        let device = device.clone();
        let redeemer = redeemer.clone();
        let origin = origin.clone();
        async move {
            follow_packet_viewing(&redeemer, "desk", &origin, &device, network_rx, login_rx).await
        }
    });
    let backup = || redeemer.connectivity_snapshot("desk").validated_backup;
    device.report_scene_state("scene", AppSceneState::ForegroundActive);
    device.bind_window_scene(1, "scene".into());
    device.bind_window_scene(2, "scene".into());
    device.set_window_visible_session(1, Some(format!("{origin}/1")));
    device.set_window_visible_session(2, Some(format!("{origin}/2")));
    let accept = async |wait: &mut shaman_pairing::relay::PacketWait| {
        let a = serving
            .accept_demand(&packets, &signer, wait.reach().await.unwrap())
            .await
            .unwrap();
        while backup() != Some(ServingPathKind::RelayQuic) {
            sleep(Duration::from_millis(5)).await;
        }
        a
    };
    let server = tokio::spawn(accept(&mut wait).await.serve(TEST_TIMEOUT));
    assert_eq!(joins.attempts.load(Ordering::Relaxed), 1);
    if scenario != Scenario::Viewing {
        // Own the fixture's feed so the isolated packet relay stays offered.
        // The ordinary server's live relay list contains only byte joins.
        let (publisher, _cancel) = pairing.try_claim_pairing_feed().unwrap();
        let mut updates = match conn.open_updates().await.unwrap() {
            H3UpdatesOpenOutcome::Stream(stream) => stream,
            _ => panic!("missing grant feed"),
        };
        updates.next().await.unwrap();
        let epochs = redeemer.subscribe_connection_changes("desk").unwrap();
        let epoch = *epochs.borrow();
        // Let the session creation reach the server but withhold its reply.
        // A handoff can still finish the original request. Fresh recovery
        // must never submit a second copy of an uncertain action.
        replies.send_replace(false);
        let action = tokio::spawn({
            let redeemer = redeemer.clone();
            let body = harness.create_session_body(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            });
            async move {
                let req = Request::post("/v1/sessions")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Full::new(Bytes::from(serde_json::to_vec(&body).unwrap())))
                    .unwrap();
                redeemer.ask_remote("desk", req, None, 65536).await
            }
        });
        while session_count(harness).await == 0 {
            sleep(Duration::from_millis(5)).await;
        }
        assert!(!action.is_finished());
        assert_eq!(backup(), Some(ServingPathKind::RelayQuic));
        wifi.send_replace(false);
        let changed = std::time::Instant::now();
        let generation = redeemer.note_network_change();
        if !lose_both {
            // Force the viewing task to prove the survivor before the
            // recovery task starts. This response belongs to the new network.
            while !carrier.backup_answered_since(changed) {
                sleep(Duration::from_millis(2)).await;
            }
        }
        let started = Instant::now();
        let promote_after = if lose_both {
            // Force the fresh-dial decision before the silence deadline.
            Duration::from_millis(60)
        } else {
            SILENCE
        };
        let result = redeemer
            .validate_or_replace_connection(
                "desk",
                Some(generation),
                promote_after,
                Duration::from_millis(1800),
            )
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        if lose_both {
            assert!(matches!(
                result,
                ConnectionCheckOrReplaceOutcome::Replaced { .. }
            ));
            assert!(
                (Duration::from_millis(60)..Duration::from_millis(500))
                    .contains(&started.elapsed()),
                "ready alternative delayed for {:?}",
                started.elapsed()
            );
            assert_eq!(*epochs.borrow(), epoch + 1);
            assert!(!pairing.is_pairing_feed_current(publisher));
            assert_eq!(
                pairing.over(&way).standing().unwrap().kind(),
                shaman_pairing::CarrierKind::Http2Tcp
            );
            conn.close(H3ErrorCode::H3_NO_ERROR, b"lost Wi-Fi");
            assert!(
                matches!(action.await.unwrap(), Err(e) if e.code == SessionErrorCode::PairingOutcomeUnknown)
            );
        } else {
            match action.await.unwrap() {
                Ok(shaman_pairing::Carried::Answered(reply)) => {
                    assert_eq!(reply.status(), StatusCode::CREATED)
                }
                Ok(shaman_pairing::Carried::TooLarge) => panic!("unexpected body limit"),
                Err(e) => panic!("action lost: {}", e.message),
            }
            assert!(matches!(
                result,
                ConnectionCheckOrReplaceOutcome::Survived { .. }
            ));
            assert_eq!(*epochs.borrow(), epoch);
            assert!(pairing.is_pairing_feed_current(publisher));
            assert!(pairing.try_claim_pairing_feed().is_none());
        }
        assert_eq!(session_count(harness).await, 1);
        server.abort();
    } else {
        let standby = conn
            .paths()
            .unwrap()
            .handle
            .snapshot()
            .await
            .unwrap()
            .routes
            .into_iter()
            .find(|r| r.owner.is_relay())
            .unwrap()
            .path_id;
        let stats = |id| conn.quic_connection().path_stats(id).unwrap();
        let primary = noq::PathId::ZERO;
        let probes = || stats(standby).frame_tx.path_challenge;
        let pings = || stats(primary).frame_tx.ping;
        let server_pings = || stats(primary).frame_rx.ping + stats(standby).frame_rx.ping;
        let server_before = server_pings();
        let first = probes();
        while probes() == first {
            sleep(Duration::from_millis(2)).await;
        }
        let started = Instant::now();
        sleep(INTERVAL / 2).await;
        // Mid-interval activity must not move the primary onto its own timer.
        conn.check_health().await.unwrap();
        let before = (pings(), probes());
        while probes() == before.1 {
            sleep(Duration::from_millis(2)).await;
        }
        assert!(started.elapsed() >= INTERVAL * 3 / 4);
        sleep(INTERVAL / 5).await;
        // QUIC can retransmit a challenge after a probe timeout. Count
        // the batch by its first challenge and the primary's single ping.
        assert_eq!((pings(), server_pings()), (before.0 + 1, server_before));
        // A transient overlay stays foreground. A VPN change rechecks both paths.
        device.remove_window(1);
        device.report_scene_state("scene", AppSceneState::ForegroundInactive);
        let responses = || {
            conn.quic_connection()
                .path_progress(primary)
                .unwrap()
                .on_path_responses
        };
        let old = responses();
        redeemer.note_network_change();
        // The two paths answer independently. Neither keeps its pre-roam
        // evidence while waiting for the other.
        while responses() == old || backup().is_none() {
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(backup(), Some(ServingPathKind::RelayQuic));
        assert_eq!(joins.attempts.load(Ordering::Relaxed), 1);
        network.send_replace(false);
        server.await.unwrap();
        assert_eq!(backup(), None);
        network.send_replace(true);
        let server = tokio::spawn(accept(&mut wait).await.serve(TEST_TIMEOUT));
        device.report_scene_state("scene", AppSceneState::Background);
        server.await.unwrap();
        let quiet = stats(primary);
        sleep(INTERVAL * 2).await;
        assert_eq!(backup(), None);
        assert_eq!(pings(), quiet.frame_tx.ping);
        assert_eq!(stats(primary).frame_rx.ping, quiet.frame_rx.ping);
        redeemer.note_system_wake();
        device.report_scene_state("scene", AppSceneState::ForegroundActive);
        let server = tokio::spawn(accept(&mut wait).await.serve(TEST_TIMEOUT));
        assert_eq!(joins.attempts.load(Ordering::Relaxed), 3);
        // A same-address wake in the foreground has no scene transition.
        let old = responses();
        redeemer.note_system_wake();
        while responses() == old {
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(joins.attempts.load(Ordering::Relaxed), 3);
        device.remove_window(2);
        server.await.unwrap();
        assert_eq!(backup(), None);
    }
    follower.abort();
    tunnel.abort();
}

/// Observe the public demand delivered to a carrier behind the real loopback proxy.
#[derive(Default)]
struct StreamCarrier {
    upgrades: std::sync::atomic::AtomicBool,
}

impl CustomCarrier for StreamCarrier {
    fn send(
        &self,
        req: Request<RequestBody>,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<Response<shaman_pairing::BoxAnswerBody>, shaman_pairing::CustomUnanswered>,
    > {
        Box::pin(async move {
            let (status, content) = match req.uri().query() {
                Some("missing") => (404, "text/event-stream"),
                Some("json") => (200, "application/json"),
                _ => (200, "text/event-stream; charset=utf-8"),
            };
            let body: shaman_pairing::BoxAnswerBody = Box::pin(
                Full::new(Bytes::from_static(b": event\n\n")).map_err(|never| match never {}),
            );
            Ok(Response::builder()
                .status(status)
                .header(
                    PAIRING_PROTOCOL_HEADER,
                    PairingProtocol::CURRENT.header_value(),
                )
                .header(header::CONTENT_TYPE, content)
                .body(body)
                .unwrap())
        })
    }

    fn set_packet_demand(&self, report: shaman_pairing::PacketDemand) {
        assert_eq!(report.standby, shaman_pairing::RelayStandby::Disabled);
        self.upgrades
            .store(report.upgrades && report.foreground, Ordering::Release);
    }
    fn is_closed(&self) -> bool {
        false
    }
    fn give_up(&self) {}
    fn kind(&self) -> shaman_pairing::CarrierKind {
        shaman_pairing::CarrierKind::Http3DirectQuic
    }
}

async fn observed_pairing() -> (
    RealPairingHarness,
    shaman_pairing::StrongClient,
    Carrier,
    Arc<StreamCarrier>,
) {
    let harness = RealPairingHarness::start("loopback-viewing").await;
    let redeemer = harness.seam.redeemer();
    let remote = deterministic_signer(IdentityKind::SoftwareMlDsa87, [92; 32]);
    let way = Way::Direct(harness.h2_addr);
    let stored = StoredRemote {
        remote: Remote {
            edit_revision: Default::default(),
            name: "desk".into(),
            fingerprint: remote.fingerprint().to_hex(),
            ways: vec![way.clone()],
            status: RemoteStatus::Available,
            icon: None,
            capabilities: Some(vec![PeerCapability::SessionsRead]),
            posture_ceiling: Some(PostureCeiling::Ask),
            identity: None,
            network_sharing: Default::default(),
        },
        server_pin: remote.fingerprint(),
        answered: vec![],
        generation: 1,
        offer: None,
        uncommitted: false,
        direct_ways: Default::default(),
    };
    redeemer
        .change_remotes(|records| {
            records.push(stored.clone());
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{}", e.message));
    let client = redeemer
        .staged_pairing_client(&stored)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    let observer = Arc::new(StreamCarrier::default());
    let facts = AuthenticatedServerConnection::from_verified_identity(
        remote.identity().clone(),
        &stored.server_pin,
    )
    .unwrap();
    (
        harness,
        client,
        Carrier::from_custom(observer.clone(), facts),
        observer,
    )
}

#[tokio::test]
async fn phone_listing_starts_before_installation_and_resumes_without_a_view() {
    let (harness, client, carrier, observer) = observed_pairing().await;
    let redeemer = harness.seam.redeemer();
    let origin = redeemer
        .stored_remote("desk")
        .unwrap_or_else(|e| panic!("{}", e.message))
        .remote
        .fingerprint;
    let device = DeviceVisibility::new();
    device.report_scene_state("phone", AppSceneState::ForegroundActive);
    let (network, online) = watch::channel(true);
    let (_logins, changes) = watch::channel(0);
    {
        let mut follow = std::pin::pin!(follow_packet_viewing(
            &redeemer, "desk", &origin, &device, online, changes
        ));
        assert!(futures_util::poll!(&mut follow).is_pending());
        client.install_standing_lan(
            shaman_pairing::DiscoveryCandidateKey::new(
                1,
                harness.h2_addr.ip(),
                shaman_pairing::DirectPorts::from_dual(7443, 7443).unwrap(),
            ),
            carrier,
        );
        let mut check = async |expected| {
            assert!(futures_util::poll!(&mut follow).is_pending());
            assert_eq!(observer.upgrades.load(Ordering::Acquire), expected);
        };
        check(true).await;
        network.send_replace(false);
        check(false).await;
        network.send_replace(true);
        check(true).await;
        device.set_low_data_mode(true);
        check(false).await;
        device.set_low_data_mode(false);
        check(true).await;
        device.report_scene_state("phone", AppSceneState::Background);
        redeemer.set_backgrounded(true);
        check(false).await;
        device.report_scene_state("phone", AppSceneState::ForegroundActive);
        check(false).await;
        redeemer.set_backgrounded(false);
        check(true).await;
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn loopback_apps_share_upgrades_independently_of_session_streams() {
    let (harness, client, carrier, observer) = observed_pairing().await;
    let _feed = client.try_claim_pairing_feed().unwrap();
    client
        .over(&Way::Direct(harness.h2_addr))
        .install_standing(carrier);
    let descriptor = harness.server.descriptor();
    let get = async |path: &str| {
        harness
            .http
            .get(format!("{}/v1/remotes/desk/v1/{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    let session = format!("sessions/{}", SessionId::new());
    for path in [
        "sessions",
        "session-events",
        &session,
        &format!("{session}/subagent-tree/events"),
        &format!("{session}/brokered-events"),
        &format!("{session}/events?json"),
    ] {
        assert_eq!(get(path).await, 200);
        assert!(!observer.upgrades.load(Ordering::Acquire), "{path}");
    }
    assert_eq!(get(&format!("{session}/events?missing")).await, 404);
    assert!(!observer.upgrades.load(Ordering::Acquire));
    assert_eq!(get(&format!("{session}/events")).await, 200);
    let events = async |app: bool| {
        let mut req = harness
            .http
            .get(format!("{}/v1/events", descriptor.base_url))
            .bearer_auth(&descriptor.token);
        if app {
            req = req.header(shaman_protocol::APP_EVENTS_HEADER, "1");
        }
        req.send().await.unwrap().error_for_status().unwrap()
    };
    let service = events(false).await;
    assert!(!observer.upgrades.load(Ordering::Acquire));
    let first = events(true).await;
    assert!(observer.upgrades.load(Ordering::Acquire));
    let second = events(true).await;
    drop(first);
    assert_eq!(get("sessions").await, 200);
    assert_eq!(get(&format!("{session}/events")).await, 200);
    assert!(observer.upgrades.load(Ordering::Acquire));
    drop(second);
    timeout(Duration::from_secs(2), async {
        while observer.upgrades.load(Ordering::Acquire) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("last app closes while service remains");
    drop(service);
    harness.shutdown().await;
}
