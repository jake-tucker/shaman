//! Full 16 ordered strategy pairs × both 256-bit TLS 1.3 cipher suites
//! (`TLS13_AES_256_GCM_SHA384` and `TLS13_CHACHA20_POLY1305_SHA256`) on real
//! isolated loopback sockets, framed, mixed and UDP packet joins. Check completed connection
//! facts, bidirectional 1-RTT data, and distinct matching TLS exporters.

mod common;
#[path = "common/packet_fixture.rs"]
mod packet_fixture;

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use common::{AllowAll, loopback_v4};
use rustls::{HandshakeKind, NamedGroup, ProtocolVersion};
use shaman_identity::{IdentityKind, testing::deterministic_signer};
use shaman_pairing::{
    SERVING_IDENTITY_NAME,
    invite_v2::InviteToken,
    pq::leaf::{LeafRole, build_client_leaf, build_server_leaf},
};
use shaman_quic::{
    QuicAlpn, QuicCipherSuitePolicy, QuicNegotiatedSuite, QuicPinnedClient, QuicTlsServerConfig,
    extract_completed_peer_facts, extract_completed_server_facts,
};
use shaman_tls::rustls_signature_scheme;

#[derive(Clone, Copy)]
enum Carrier {
    Direct,
    WebSocket,
    RelayUdp { caller: bool, serving: bool },
    Shared,
}

async fn run_isolated_pair(
    client_kind: IdentityKind,
    server_kind: IdentityKind,
    suite: QuicNegotiatedSuite,
    seed_base: u8,
    enrollment_token: Option<InviteToken>,
    carrier: Carrier,
) -> [u8; 32] {
    let client_signer = deterministic_signer(client_kind, [seed_base; 32]);
    let server_signer = deterministic_signer(server_kind, [seed_base.wrapping_add(64); 32]);
    let policy = QuicCipherSuitePolicy::single(suite);

    let mut server_cfg = QuicTlsServerConfig::new(&server_signer, Arc::new(AllowAll), policy)
        .unwrap()
        .into_noq_server_config();
    let client_factory = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        enrollment_token.as_ref(),
        policy,
    )
    .unwrap();
    let (mut client_cfg, verifier) = client_factory
        .for_attempt()
        .unwrap()
        .into_noq_client_config();

    let mut shared_ports = Vec::new();
    let (server_ep, client_ep, server_addr, packet_join) =
        if matches!(carrier, Carrier::WebSocket | Carrier::RelayUdp { .. }) {
            use packet_fixture::PacketFixture;
            use shaman_pairing::relay::{PacketDialer, v2::PqDialer};
            use shaman_quic::{MultipathConfig, packet::PacketRoutes};
            let (fixture, dialer) = if matches!(carrier, Carrier::WebSocket) {
                (
                    PacketFixture::start(server_signer.identity(), client_signer.identity()).await,
                    PqDialer::new(),
                )
            } else {
                PacketFixture::secure(server_signer.identity(), client_signer.identity()).await
            };
            let packets = PacketDialer::new(&dialer, &fixture.address, Duration::from_secs(5));
            let mut wait = packet_fixture::wait_at(&fixture.relay, &packets, &server_signer).await;
            let (outgoing, incoming) = tokio::try_join!(
                packets.join(&client_signer, server_signer.fingerprint()),
                async {
                    packets
                        .accept(&server_signer, wait.reach().await.unwrap())
                        .await
                }
            )
            .unwrap();
            let mp = MultipathConfig::default();
            let packet_transport = |mut config: noq::TransportConfig| {
                config
                    .mtu_discovery_config(None)
                    .enable_segmentation_offload(false);
                Arc::new(config)
            };
            server_cfg.transport_config(packet_transport(mp.build_server_transport()));
            client_cfg.transport_config(packet_transport(mp.build_client_transport()));
            let bind = |cfg| {
                PacketRoutes::bind(
                    std::net::UdpSocket::bind(loopback_v4()).unwrap(),
                    cfg,
                    mp.clone(),
                )
                .unwrap()
            };
            let ((server, serving), (client, calling)) =
                if let Carrier::RelayUdp { caller, serving } = carrier {
                    let addr = fixture.udp.unwrap();
                    let mut open = |cfg| {
                        let mut sockets = shaman_quic::packet::shared::SharedSockets::default();
                        let (ep, routes, port) = sockets
                            .open(
                                std::net::UdpSocket::bind(loopback_v4()).unwrap(),
                                None,
                                cfg,
                                move |_, to| to == addr,
                            )
                            .unwrap();
                        let leg = port.relay_port().unwrap();
                        shared_ports.push((sockets, port));
                        ((ep, routes), leg)
                    };
                    let (server, down) = open(Some(server_cfg));
                    let (client, up) = open(None);
                    if caller {
                        assert!(outgoing.carrier().replace(Some(Box::new(up))).await);
                    }
                    if serving {
                        assert!(incoming.carrier().replace(Some(Box::new(down))).await);
                    }
                    (server, client)
                } else {
                    (bind(Some(server_cfg)), bind(None))
                };
            let left = calling.install(outgoing).unwrap();
            let right = serving.install(incoming).unwrap();
            (
                server,
                client,
                left.route().tuple.remote(),
                Some((fixture, left, right)),
            )
        } else if matches!(carrier, Carrier::Shared) {
            // One registry per machine. Only allow the isolated test network.
            let mut bind = |cfg| {
                let mut sockets = shaman_quic::packet::shared::SharedSockets::default();
                let (endpoint, _, mut port) = sockets
                    .open(
                        std::net::UdpSocket::bind(loopback_v4()).unwrap(),
                        None,
                        cfg,
                        |_, addr| addr.ip().is_loopback(),
                    )
                    .unwrap();
                port.set_direct(true);
                shared_ports.push((sockets, port));
                endpoint
            };
            let server = bind(Some(server_cfg));
            let addr = server.local_addr().unwrap();
            (server, bind(None), addr, None)
        } else {
            let server = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
            let addr = server.local_addr().unwrap();
            (
                server,
                noq::Endpoint::client(loopback_v4()).unwrap(),
                addr,
                None,
            )
        };

    let expected_client_identity = client_signer.identity().clone();
    let expected_client_leaf =
        build_client_leaf(&expected_client_identity, enrollment_token.as_ref());
    let expected_token_for_server = enrollment_token.clone();

    let server_task = tokio::spawn(async move {
        let incoming = server_ep.accept().await.expect("server received incoming");
        let conn = incoming.await.expect("server QUIC handshake completed");

        let facts = extract_completed_peer_facts(&conn).expect("server extracted peer facts");
        assert_eq!(facts.protocol_version(), ProtocolVersion::TLSv1_3);
        assert_eq!(facts.handshake_kind(), HandshakeKind::Full);
        assert_eq!(facts.key_exchange_group(), NamedGroup::X25519MLKEM768);
        assert_eq!(facts.cipher_suite(), suite);
        assert_eq!(facts.alpn(), QuicAlpn::H3);
        assert_eq!(facts.peer_role(), LeafRole::Client);
        assert_eq!(facts.peer_identity(), &expected_client_identity);
        assert_eq!(
            facts.peer_fingerprint(),
            expected_client_identity.fingerprint()
        );
        assert_eq!(
            facts.proof_scheme(),
            rustls_signature_scheme(expected_client_identity.tls_scheme())
        );
        assert_eq!(facts.peer_leaf_der(), &expected_client_leaf);
        assert_eq!(facts.enrollment_token(), expected_token_for_server.as_ref());
        assert!(!facts.arrived_via_wsl());
        assert!(!facts.zero_rtt_used());
        assert_eq!(facts.tickets_received(), 0);

        let mut server_exporter = [0u8; 32];
        conn.export_keying_material(&mut server_exporter, b"shaman-quic-matrix-test", b"ctx")
            .expect("server TLS exporter succeeded");

        let (mut send, mut recv) = conn.accept_bi().await.expect("server accepted stream");
        let received = recv.read_to_end(128).await.expect("server read payload");
        send.write_all(&received)
            .await
            .expect("server echoed payload");
        send.finish().expect("server finished stream");
        // Prove delivery by the stream ACK. A UDP CONNECTION_CLOSE can
        // be lost after the client has already read the complete echo.
        assert_eq!(send.stopped().await.expect("echo acknowledged"), None);
        server_exporter
    });

    let conn = tokio::time::timeout(
        Duration::from_secs(10),
        client_ep
            .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
            .unwrap(),
    )
    .await
    .expect("QUIC handshake timed out")
    .expect("client QUIC handshake completed");

    assert_eq!(verifier.cert_verified_count(), 1);
    assert_eq!(verifier.sig_verified_count(), 1);
    assert_eq!(verifier.last_failure(), None);

    let expected_server_identity = server_signer.identity().clone();
    let expected_server_leaf = build_server_leaf(&expected_server_identity);
    let facts = extract_completed_server_facts(&conn, &expected_server_identity.fingerprint())
        .expect("client extracted server facts");
    assert_eq!(facts.protocol_version(), ProtocolVersion::TLSv1_3);
    assert_eq!(facts.handshake_kind(), HandshakeKind::Full);
    assert_eq!(facts.key_exchange_group(), NamedGroup::X25519MLKEM768);
    assert_eq!(facts.cipher_suite(), suite);
    assert_eq!(facts.alpn(), QuicAlpn::H3);
    assert_eq!(facts.peer_role(), LeafRole::Server);
    assert_eq!(facts.peer_identity(), &expected_server_identity);
    assert_eq!(
        facts.peer_fingerprint(),
        expected_server_identity.fingerprint()
    );
    assert_eq!(
        facts.proof_scheme(),
        rustls_signature_scheme(expected_server_identity.tls_scheme())
    );
    assert_eq!(facts.peer_leaf_der(), &expected_server_leaf);
    assert_eq!(facts.enrollment_token(), None);
    assert!(!facts.arrived_via_wsl());
    assert!(!facts.zero_rtt_used());
    assert_eq!(facts.tickets_received(), 0);

    let mut client_exporter = [0u8; 32];
    conn.export_keying_material(&mut client_exporter, b"shaman-quic-matrix-test", b"ctx")
        .expect("client TLS exporter succeeded");

    let payload = format!("pair-{client_kind:?}-{server_kind:?}-{suite:?}");
    let (mut send, mut recv) = conn.open_bi().await.expect("client opened stream");
    send.write_all(payload.as_bytes())
        .await
        .expect("client wrote payload");
    send.finish().expect("client finished stream");
    let echoed = recv.read_to_end(128).await.expect("client read echo");
    assert_eq!(echoed, payload.as_bytes());

    let server_exporter = tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task succeeded");
    conn.close(0u32.into(), b"done");
    assert_eq!(
        client_exporter, server_exporter,
        "client and server TLS exporters must match"
    );

    if let Some((fixture, left, right)) = packet_join {
        drop((left, right, fixture.saved, fixture.ended));
        fixture.listener.abort();
        let _ = fixture.listener.await;
        fixture.relay.shutdown().await.unwrap();
    }
    client_exporter
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets() {
    run_matrix(Carrier::Direct).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_16_ordered_strategy_pairs_times_both_suites_over_two_websockets() {
    run_matrix(Carrier::WebSocket).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_16_ordered_strategy_pairs_times_both_suites_on_shared_sockets() {
    run_matrix(Carrier::Shared).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_ordered_pairs_and_both_suites_over_udp_and_mixed_legs() {
    for (caller, serving) in [(true, true), (false, true), (true, false)] {
        run_matrix(Carrier::RelayUdp { caller, serving }).await;
    }
}

async fn run_matrix(carrier: Carrier) {
    let mut observed_exporters = BTreeSet::new();
    let mut completed_runs = 0usize;

    for (suite_idx, suite) in QuicNegotiatedSuite::ALL.into_iter().enumerate() {
        for (c_idx, client_kind) in IdentityKind::ALL.into_iter().enumerate() {
            for (s_idx, server_kind) in IdentityKind::ALL.into_iter().enumerate() {
                let run_index = suite_idx * 16 + c_idx * 4 + s_idx;
                let seed_base = (run_index as u8).wrapping_add(1);
                // Exercise both regular (no token) and enrolment (token-carrying) client leaves
                // across the 32 runs.
                let token = (run_index % 2 == 1).then(|| {
                    InviteToken::from_bytes([seed_base.wrapping_add(0x80); InviteToken::LEN])
                });

                let exporter =
                    run_isolated_pair(client_kind, server_kind, suite, seed_base, token, carrier)
                        .await;
                assert!(
                    observed_exporters.insert(exporter),
                    "each fresh QUIC handshake must derive a distinct TLS exporter"
                );
                completed_runs += 1;
            }
        }
    }

    assert_eq!(
        completed_runs, 32,
        "must complete all 16 ordered strategy pairs x 2 suites = 32 real-socket runs"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standard_policy_prefers_aes256_and_interoperates_with_chacha20_only_peer() {
    let server_signer = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [90; 32]);
    let client_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [91; 32]);

    for (server_policy, expected_suite) in [
        (
            QuicCipherSuitePolicy::Standard,
            QuicNegotiatedSuite::Aes256GcmSha384,
        ),
        (
            QuicCipherSuitePolicy::ChaCha20Poly1305Only,
            QuicNegotiatedSuite::ChaCha20Poly1305Sha256,
        ),
    ] {
        let server_cfg =
            QuicTlsServerConfig::new(&server_signer, Arc::new(AllowAll), server_policy)
                .unwrap()
                .into_noq_server_config();
        let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
        let server_addr = server_ep.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let conn = server_ep.accept().await.unwrap().await.unwrap();
            let facts = extract_completed_peer_facts(&conn).unwrap();
            conn.close(0u32.into(), b"done");
            facts
        });

        let client_factory = QuicPinnedClient::new(
            server_signer.fingerprint(),
            &client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let (client_cfg, _) = client_factory
            .for_attempt()
            .unwrap()
            .into_noq_client_config();
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let conn = client_ep
            .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
            .unwrap()
            .await
            .unwrap();
        let srv_facts =
            extract_completed_server_facts(&conn, &server_signer.fingerprint()).unwrap();
        assert_eq!(srv_facts.cipher_suite(), expected_suite);

        let peer_facts = server_task.await.unwrap();
        assert_eq!(peer_facts.cipher_suite(), expected_suite);
    }
}
