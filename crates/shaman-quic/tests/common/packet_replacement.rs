//! Recovery uses the original QUIC connection and actual shard-issued credentials.
use super::{packet_fixture::PacketFixture, *};
use shaman_pairing::relay::{PacketDialer, v2::PqDialer};
use shaman_quic::{
    FreshRecoveryReason, MultipathConfig, MultipathError, MultipathEvent, MultipathTimings,
    packet::PacketRoutes,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_relay_transmit_queue_does_not_block_direct_setup_on_the_same_endpoint() {
    let harness = RealPairingHarness::start("packet-backpressure").await;
    let signer = harness.seam.identity_signer().await.unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [63; 32]);
    let fixture = PacketFixture::start(signer.identity(), peer.identity()).await;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT);
    let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &signer).await;
    let (mut caller, server) = tokio::try_join!(packets.join(&peer, harness.server_pin), async {
        packets.accept(&signer, wait.reach().await.unwrap()).await
    })
    .unwrap();
    let (endpoint, routes) = PacketRoutes::bind(
        std::net::UdpSocket::bind(loopback_v4()).unwrap(),
        None,
        MultipathConfig::default(),
    )
    .unwrap();
    harness
        .enroll_peer_over_h3(&endpoint, &peer, PeerGrantPreset::Full.grant(), "fixture")
        .await;

    // Occupy every slot on a live leg. Wait for an actual rejected QUIC
    // datagram before starting the direct handshake on this same socket.
    let queue = caller.hold_transmit_queue();
    let path = routes.install(caller).unwrap();
    let direct = H3PairingDialTarget::new(&endpoint, harness.server_pin, &peer, harness.h3_addr)
        .with_config(H3PairingClientConfig::default().with_packet_routes(routes));
    let mut relayed = direct.clone();
    relayed.addr = path.route().tuple.remote();
    let setup = async {
        queue.rejected().await;
        let (conn, health) = H3PairingClient::connect_authenticated(&direct)
            .await
            .unwrap();
        assert_eq!(health.protocol_version, PROTOCOL_VERSION);
        assert_eq!(
            conn.quic_connection()
                .path_remote_address(noq::PathId::ZERO),
            Some(direct.addr)
        );
    };
    tokio::select! {
        _ = H3PairingClient::connect_authenticated(&relayed) => panic!("blocked relay dial finished first"),
        result = timeout(Duration::from_millis(900), setup) => result.expect("direct setup stalled behind relay sends"),
    }
    drop((queue, path, server, wait));
    fixture.listener.abort();
    fixture.relay.shutdown().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn packet_recovery_uses_the_reserved_pair_on_the_original_connection() {
    timeout(TEST_TIMEOUT, exercise(true)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn packet_loss_without_a_survivor_or_spare_requires_fresh_recovery() {
    timeout(TEST_TIMEOUT, exercise(false)).await.unwrap();
}

async fn exercise(recover: bool) {
    let harness = RealPairingHarness::start("h3-packet-recovery").await;
    let signer = harness.seam.identity_signer().await.unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [88; 32]);
    let mut fixture = PacketFixture::start(signer.identity(), peer.identity()).await;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT);
    let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &signer).await;
    let mut join = async || {
        tokio::try_join!(packets.join(&peer, harness.server_pin), async {
            packets.accept(&signer, wait.reach().await.unwrap()).await
        })
        .unwrap()
    };
    let tls = QuicTlsServerConfig::new(
        &signer,
        harness.seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let config = MultipathConfig::default()
        .with_max_concurrent_paths(2.try_into().unwrap())
        .with_reserved_spare_paths(1)
        .with_timings(
            MultipathTimings::default()
                .with_suspect_silence_timeout(Duration::from_millis(180))
                .with_probe_interval(Duration::from_millis(40))
                .with_poll_tick(Duration::from_millis(15)),
        );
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
    let handle = H3PairingServer::start(
        server,
        tls,
        harness.admission.clone(),
        Arc::new(RealServingBinder {
            seam: harness.seam.clone(),
        }),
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

    let (left, mut right) = join().await;
    assert!(!left.try_send(&[1; 1201]));
    assert!(left.try_send(&[2; 1200]));
    assert_eq!(right.recv().await.unwrap().as_ref(), &[2; 1200]);
    let old_call = left.recovery();
    let old_serve = right.recovery();
    let disconnect_call = left.transport_abort_handle();
    let disconnect_serve = right.transport_abort_handle();
    let mut outgoing = calling.install(left).unwrap();
    let mut incoming = serving.install(right).unwrap();
    let old = outgoing.route();
    let target = H3PairingDialTarget::new(&client, harness.server_pin, &peer, old.tuple.remote())
        .with_config(H3PairingClientConfig::default().with_packet_routes(calling.clone()));
    let (conn, _) = H3PairingClient::connect_authenticated(&target)
        .await
        .unwrap();
    let paths = conn.paths().unwrap();
    let server = incoming.server().unwrap();
    let initial = paths.handle.snapshot().await.unwrap();
    let initial_route = initial.routes[0].route_id;
    let spare = initial.capacity.unwrap();
    assert_eq!(spare.usable_replacement_paths, 1);
    assert!(spare.next_path_has_remote_cid);
    assert_eq!(
        conn.quic_connection()
            .path_stats(noq::PathId::ZERO)
            .unwrap()
            .current_mtu,
        1200
    );
    let id = conn.stable_id();
    let mut events = paths.handle.subscribe_events();
    if recover {
        let mut updates = match conn.open_updates().await.unwrap() {
            H3UpdatesOpenOutcome::Stream(stream) => stream,
            _ => panic!("missing grant feed"),
        };
        updates.next().await.unwrap();
        let mut direct = target.clone();
        direct.addr = handle.local_addr().unwrap();
        let (other, _) = H3PairingClient::connect_authenticated(&direct)
            .await
            .unwrap();

        // Both live leases remain held through real, independently proven
        // generation changes. Wait for the shard to mark each owner lost.
        disconnect_call.abort();
        disconnect_serve.abort();
        for _ in 0..2 {
            fixture.ended.recv().await.unwrap();
        }
        let (left, right) = tokio::try_join!(
            packets.recover_credential(&peer, old_call),
            packets.recover_credential(&signer, old_serve)
        )
        .unwrap();
        outgoing.replace(left).unwrap();
        incoming.replace(right).unwrap();
        let new = outgoing.route();
        assert_eq!(
            new.owner.relay_association_id(),
            old.owner.relay_association_id()
        );
        assert_eq!(new.owner.relay_generation(), Some(2));
        assert_ne!(new.tuple, old.tuple);
        assert!(matches!(
            other
                .paths()
                .unwrap()
                .open_replacement(&outgoing, true)
                .await,
            Err(MultipathError::PolicyDenied(_))
        ));
        let (route, path) = paths.open_replacement(&outgoing, true).await.unwrap();
        assert_eq!(
            paths.handle.wait_validated_both_ends(route).await.unwrap(),
            path
        );
        assert_ne!(path, noq::PathId::ZERO);
        assert_eq!(
            conn.quic_connection().path_stats(path).unwrap().current_mtu,
            1200
        );
        // Replaying the old descriptor and delayed completion/promotion
        // requests must not reactivate the retired generation.
        assert!(matches!(
            paths.handle.open_replacement(old, true).await,
            Err(MultipathError::StaleRelayGeneration { .. })
        ));
        assert!(
            paths
                .handle
                .wait_validated_both_ends(initial_route)
                .await
                .is_err()
        );
        assert!(paths.handle.promote_route(initial_route).await.is_err());
        for snapshot in [
            paths.handle.snapshot().await.unwrap(),
            server.snapshot().await.unwrap(),
        ] {
            assert_eq!(snapshot.active_primary, Some(path));
            assert!(snapshot.fresh_recovery.is_none());
            assert!(
                snapshot
                    .routes
                    .iter()
                    .filter(|r| r.is_validated_permitted_survivor())
                    .all(|r| r.owner.relay_generation() == Some(2))
            );
        }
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
        assert_eq!(conn.stable_id(), id);
        assert_eq!(handle.snapshot().total_accepted, 2);
        // Drop a newly claimed replacement while validation events can
        // still arrive. The cut must reach only its owning connection.
        let other_paths = other.paths().unwrap();
        let mut other_events = other_paths.handle.subscribe_events();
        let (pending, remote) = join().await;
        let _remote = serving.install(remote).unwrap();
        let pending = calling.install(pending).unwrap();
        let retired = pending.route();
        let (retired_id, _) = other_paths.open_replacement(&pending, false).await.unwrap();
        assert!(matches!(
            paths.validate(&pending).await,
            Err(MultipathError::PolicyDenied(_))
        ));
        drop(pending);
        loop {
            if let MultipathEvent::PolicyCutApplied {
                cut:
                    shaman_quic::PolicyCut::SupersedeRelayGeneration {
                        association_id,
                        min_generation: 2,
                    },
                ..
            } = other_events.recv().await.unwrap()
            {
                assert_eq!(Some(association_id), retired.owner.relay_association_id());
                break;
            }
        }
        assert!(
            other_paths
                .handle
                .wait_validated_both_ends(retired_id)
                .await
                .is_err()
        );
        assert!(other_paths.handle.promote_route(retired_id).await.is_err());
        assert!(matches!(
            other_paths.handle.open_replacement(retired, true).await,
            Err(MultipathError::StaleRelayGeneration { .. })
        ));
        assert!(matches!(
            other.check_health().await.unwrap(),
            H3HealthCheckOutcome::Compatible(_)
        ));
        assert!(matches!(
            conn.check_health().await.unwrap(),
            H3HealthCheckOutcome::Compatible(_)
        ));
    } else {
        let (second, peer_leg) = join().await;
        let disconnect_second = second.transport_abort_handle();
        let _peer_lease = serving.install(peer_leg).unwrap();
        let backup = calling.install(second).unwrap();
        let (route, _) = paths.open_replacement(&backup, false).await.unwrap();
        paths.handle.wait_validated_both_ends(route).await.unwrap();
        let (extra, peer_leg) = join().await;
        let _extra_peer = serving.install(peer_leg).unwrap();
        let extra = calling.install(extra).unwrap();
        let err = paths.open_replacement(&extra, true).await.unwrap_err();
        let MultipathError::NoReplacementCredit { capacity, .. } = err else {
            panic!("expected exhausted replacement credit, got {err:?}");
        };
        assert_eq!(capacity.usable_replacement_paths, 0);
        disconnect_call.abort();
        disconnect_second.abort();
        loop {
            if let MultipathEvent::FreshRecoveryRequired(need) = events.recv().await.unwrap() {
                assert_eq!(need.connection_stable_id, id);
                assert!(
                    matches!(
                        need.reason,
                        FreshRecoveryReason::AllRoutesLostNoCredit { .. }
                    ),
                    "{:?}",
                    need.reason
                );
                assert!(need.retry_fresh_connection_permitted);
                break;
            }
        }
    }
    drop((outgoing, incoming, conn));
    handle.shutdown_abrupt().await;
    fixture.listener.abort();
    drop(wait);
    fixture.relay.shutdown().await.unwrap();
    harness.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn packet_lease_waits_for_peer_authentication_beyond_path_validation() {
    let harness = RealPairingHarness::start("h3-packet-claim").await;
    let signer = harness.seam.identity_signer().await.unwrap();
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [88; 32]);
    let fixture = PacketFixture::start(signer.identity(), peer.identity()).await;
    let dialer = PqDialer::new();
    let packets = PacketDialer::new(&dialer, &fixture.address, TEST_TIMEOUT);
    let mut wait = super::packet_fixture::wait_at(&fixture.relay, &packets, &signer).await;
    let tls = QuicTlsServerConfig::new(
        &signer,
        harness.seam.client_eligibility(),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let config = MultipathConfig::default().with_timings(
        MultipathTimings::default().with_validation_timeout(Duration::from_millis(20)),
    );
    let (server, serving) = PacketRoutes::bind(
        std::net::UdpSocket::bind(loopback_v4()).unwrap(),
        Some(tls.clone().into_noq_server_config()),
        config,
    )
    .unwrap();
    let handle = H3PairingServer::start(
        server,
        tls,
        harness.admission.clone(),
        Arc::new(RealServingBinder {
            seam: harness.seam.clone(),
        }),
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
    let mut join = async || {
        tokio::join!(packets.join(&peer, harness.server_pin), async {
            serving
                .accept_demand(&packets, &signer, wait.reach().await.unwrap())
                .await
                .unwrap()
        })
    };
    let (left, right) = join().await;
    let (client, calling) = PacketRoutes::websocket(None).unwrap();
    let outgoing = calling.install(left.unwrap()).unwrap();
    let target = H3PairingDialTarget::new(
        &client,
        harness.server_pin,
        &peer,
        outgoing.route().tuple.remote(),
    )
    .with_config(H3PairingClientConfig::default().with_packet_routes(calling));
    // A slow relay can deliver the join before either side has authenticated QUIC.
    let mut lease = tokio::spawn(right.serve(Duration::from_millis(800)));
    assert!(
        timeout(Duration::from_millis(80), &mut lease)
            .await
            .is_err(),
        "server released the packet lease before the handshake budget elapsed"
    );
    let (conn, _) = H3PairingClient::connect_authenticated(&target)
        .await
        .unwrap();
    assert!(!lease.is_finished());
    drop((conn, outgoing));
    lease.abort();
    let (idle, unclaimed) = join().await;
    let idle = idle.unwrap();
    timeout(
        Duration::from_millis(500),
        unclaimed.serve(Duration::from_millis(60)),
    )
    .await
    .expect("idle lease must expire");
    drop(idle);
    handle.shutdown_abrupt().await;
    fixture.listener.abort();
    drop(wait);
    fixture.relay.shutdown().await.unwrap();
    harness.shutdown().await;
}
