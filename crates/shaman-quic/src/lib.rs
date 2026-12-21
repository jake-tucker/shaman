//! Production QUIC v1 mutual TLS 1.3 and direct HTTP/3 transport over `noq`
//! under Shaman's existing post-quantum identity, cipher-suite,
//! fresh-handshake, non-blocking signing, and shared serving admission
//! policies (ADRs 0108, 0115–0118, 0121; #1181, #1182, #1190).

mod admission;
mod facts;
pub mod h3_noq;
pub mod http3;
mod initial_retry;
pub mod multipath;
pub mod pairing;
mod signing;
#[cfg(feature = "test-support")]
pub mod testing;
mod tls;

/// Filters an observed outer socket IP for passive local correlation (`#1288`,
/// `#1289`), rejecting unspecified addresses and synthetic loopback addresses on
/// relay-muxed paths.
pub(crate) fn filter_observed_socket_ip(
    ip: std::net::IpAddr,
    is_relay: bool,
) -> Option<std::net::IpAddr> {
    (!ip.is_unspecified() && (!is_relay || !ip.is_loopback())).then_some(ip)
}

pub use admission::{
    EstablishedQuicClientConnection, EstablishedQuicConnection, QuicAcceptOptions,
    QuicAddressValidationPolicy, QuicClientConnectError, QuicConnectOptions, QuicIncomingScreen,
    QuicServingHandshakeError, accept_quic_incoming, accept_quic_with_slot,
    connect_quic_with_context, screen_quic_incoming,
};
pub use facts::{
    CompletedQuicPeerFacts, CompletedQuicServerFacts, CompletedQuicTlsFacts, H3_ALPN, QuicAlpn,
    QuicConnectionAuthError, QuicNegotiatedSuite, extract_completed_facts_from_rustls_quic,
    extract_completed_peer_facts, extract_completed_server_facts,
};
pub use http3::{
    H3BodyError, H3Client, H3ClientDriver, H3ClientError, H3ConfigError, H3ErrorCode, H3Limits,
    H3RequestBody, H3ResponseBody, H3SendError, H3ServerConnection, H3ServerError, H3ServerHandle,
    H3StreamEvent, H3StreamId,
};
pub use initial_retry::{
    QUIC_V1_VERSION, interpret_quic_v1, quic_v1_initial_suite, quic_v1_retry_tag,
    verify_quic_v1_retry_tag,
};
pub use multipath::{
    ClientMultipathCoordinator, ClientMultipathDriver, ClientMultipathHandle,
    DEFAULT_PROBE_INTERVAL, DEFAULT_REVALIDATION_TIMEOUT, DEFAULT_SUSPECT_SILENCE_TIMEOUT,
    DEFAULT_VALIDATION_TIMEOUT, FreshRecoveryNeed, FreshRecoveryReason,
    MIN_CONCURRENT_MULTIPATH_PATHS, ManagedRouteSnapshot, MultipathConfig, MultipathConfigError,
    MultipathError, MultipathEvent, MultipathSnapshot, MultipathTimings, NetworkResume,
    ObservedMultipathPaths, PathRole, PolicyCut, PolicyCutOutcome, PromotionReason,
    RESERVED_REPLACEMENT_PATHS, RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy,
    RoutePreference, ServerMultipathCoordinator, ServerMultipathDriver, ServerMultipathHandle,
    ServerRouteRegistry, StaleRelayGeneration,
};
pub use pairing::{
    DirectH3Carrier, DirectH3Dialer, H3BoundPeerService, H3CommitOutcome, H3EnrollmentError,
    H3HealthCheckOutcome, H3PairingAnswerBody, H3PairingBinder, H3PairingClient,
    H3PairingClientConfig, H3PairingClientError, H3PairingConnectError, H3PairingConnection,
    H3PairingDialTarget, H3PairingServer, H3PairingServerConfig, H3PairingServerHandle,
    H3PairingServerSnapshot, H3PrepareOutcome, H3TwoPhaseEnrollment, H3Unanswered,
    H3UpdatesOpenOutcome, MapRequestBody,
};
pub use tls::{
    QuicCipherSuitePolicy, QuicHandshakeData, QuicOpeningFlightPadding, QuicPinnedClient,
    QuicTlsClientAttempt, QuicTlsClientConfig, QuicTlsConfigError, QuicTlsServerConfig,
    ShamanQuicTlsSession, validate_client_rustls_config, validate_server_rustls_config,
};
pub mod packet;

#[cfg(all(test, feature = "test-support"))]
mod performance_tests {
    use std::time::Duration;

    use shaman_identity::{IdentityKind, IdentitySigner, testing::deterministic_signer};

    use crate::{H3Limits, MultipathConfig, testing::MultipathTestEndpoints};

    #[tokio::test]
    async fn quic_path_stats_exposes_real_smoothed_rtt_and_excludes_probe_only_traffic() {
        let server_signer: IdentitySigner =
            deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x71; 32]);
        let client_signer: IdentitySigner =
            deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x72; 32]);
        let endpoints = MultipathTestEndpoints::bind(
            &server_signer,
            &client_signer,
            &MultipathConfig::default(),
            H3Limits::default(),
        )
        .expect("bind loopback endpoints");
        let server_addr = endpoints.server_addr().expect("server addr");
        let pair = endpoints
            .establish(server_addr, Duration::from_secs(5))
            .await
            .expect("establish loopback QUIC pair");

        // Send one small application stream to ensure 1-RTT traffic + ACK exchange.
        let mut send = pair.client_conn.open_uni().await.expect("open uni stream");
        send.write_all(b"hello-performance-check")
            .await
            .expect("write stream");
        send.finish().expect("finish stream");
        let mut recv = pair
            .server_conn
            .accept_uni()
            .await
            .expect("accept uni stream");
        let _ = recv.read_to_end(1024).await.expect("read stream");

        let stats = pair
            .client_conn
            .path_stats(noq::PathId::ZERO)
            .expect("primary path stats present");
        assert!(
            stats.smoothed_rtt.is_some(),
            "established QUIC path after ACK must expose real smoothed_rtt"
        );
        assert!(
            stats.rtt_sample_at.is_some(),
            "established QUIC path after ACK must expose rtt_sample_at"
        );
        assert!(
            stats.udp_tx.bytes > 0 && stats.udp_rx.bytes > 0,
            "QUIC path must expose real transport byte counters: tx={} rx={}",
            stats.udp_tx.bytes,
            stats.udp_rx.bytes
        );
        assert!(
            stats.eligible_sent_packets_30s > 0
                && stats.eligible_sent_packets_30s < shaman_protocol::MIN_ELIGIBLE_LOSS_PACKETS,
            "small exchange must stay below 100 eligible packets (Insufficient traffic): sent={}",
            stats.eligible_sent_packets_30s
        );
        assert_eq!(
            shaman_protocol::PathLossReading::from_quic_window(
                stats.eligible_sent_packets_30s,
                stats.eligible_lost_packets_30s
            ),
            shaman_protocol::PathLossReading::InsufficientTraffic {
                eligible_sent_packets: stats.eligible_sent_packets_30s
            }
        );

        // Sending an on-path PATH_CHALLENGE probe + PING must NOT inflate eligible_sent_packets_30s.
        let before_eligible = stats.eligible_sent_packets_30s;
        let before_tx_bytes = stats.udp_tx.bytes;
        let path0 = pair
            .client_conn
            .path(noq::PathId::ZERO)
            .expect("primary path handle");
        let _ = path0.probe();
        let _ = path0.ping();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let after_probe = loop {
            let current = pair
                .client_conn
                .path_stats(noq::PathId::ZERO)
                .expect("primary path stats after probe");
            if current.udp_tx.bytes > before_tx_bytes || tokio::time::Instant::now() >= deadline {
                break current;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(2)).await;
        };
        assert!(
            after_probe.udp_tx.bytes > before_tx_bytes,
            "PATH_CHALLENGE/PING probe should transmit UDP bytes"
        );
        assert_eq!(
            after_probe.eligible_sent_packets_30s, before_eligible,
            "PATH_CHALLENGE/PING probes must be excluded from eligible loss window count"
        );

        // Resetting path measurements (e.g. wake, roam, or relay carrier change) must withdraw
        // smoothed_rtt/rtt_sample_at and restart the rolling 30 s loss window cleanly.
        pair.client_conn.reset_path_measurements(noq::PathId::ZERO);
        let after_reset = pair
            .client_conn
            .path_stats(noq::PathId::ZERO)
            .expect("primary path stats after reset");
        assert_eq!(after_reset.smoothed_rtt, None);
        assert_eq!(after_reset.rtt_sample_at, None);
        assert_eq!(after_reset.eligible_sent_packets_30s, 0);
        assert_eq!(after_reset.eligible_lost_packets_30s, 0);

        pair.client_conn.close(0u32.into(), b"done");
        pair.server_conn.close(0u32.into(), b"done");
    }

    #[tokio::test]
    async fn quic_path_remote_address_reports_live_path_socket_and_none_for_unknown_path() {
        let server_signer: IdentitySigner =
            deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x73; 32]);
        let client_signer: IdentitySigner =
            deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x74; 32]);
        let endpoints = MultipathTestEndpoints::bind(
            &server_signer,
            &client_signer,
            &MultipathConfig::default(),
            H3Limits::default(),
        )
        .expect("bind loopback endpoints");
        let server_addr = endpoints.server_addr().expect("server addr");
        let pair = endpoints
            .establish(server_addr, Duration::from_secs(5))
            .await
            .expect("establish loopback QUIC pair");

        assert_eq!(
            pair.client_conn.path_remote_address(noq::PathId::ZERO),
            Some(server_addr),
            "client primary path must report the live remote server socket address"
        );
        let server_observed_client = pair
            .server_conn
            .path_remote_address(noq::PathId::ZERO)
            .expect("server primary path must report live remote client socket address");
        assert!(
            server_observed_client.ip().is_loopback() && server_observed_client.port() != 0,
            "server primary path should observe the client loopback socket: {server_observed_client}"
        );
        assert_eq!(
            pair.client_conn
                .path_remote_address(noq::PathId::from(99u32)),
            None,
            "unknown path_id must return None"
        );
        // Stock `noq::Path::local_ip()` returns `Some(ip)` when the platform
        // exposes `RecvMeta::dst_ip` and `None` otherwise; when present on a
        // loopback connection it must be a specific loopback IP (never
        // unspecified).
        if let Some(local_ip) = pair
            .client_conn
            .path(noq::PathId::ZERO)
            .and_then(|p| p.local_ip().ok().flatten())
        {
            assert!(
                !local_ip.is_unspecified() && local_ip.is_loopback(),
                "client Path::local_ip() when present on loopback must be a specific loopback IP: {local_ip}"
            );
        }
        assert_eq!(
            crate::filter_observed_socket_ip("0.0.0.0".parse().unwrap(), false),
            None
        );
        assert_eq!(
            crate::filter_observed_socket_ip("127.0.0.1".parse().unwrap(), true),
            None
        );
        assert_eq!(
            crate::filter_observed_socket_ip("100.64.0.1".parse().unwrap(), true),
            Some("100.64.0.1".parse().unwrap())
        );

        pair.client_conn.close(0u32.into(), b"done");
        pair.server_conn.close(0u32.into(), b"done");
    }

    #[tokio::test]
    async fn quic_correlation_id_matches_across_endpoints_survives_direct_to_relay_handoff_and_replaces_on_reconnect()
     {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        use crate::{
            ClientMultipathCoordinator, RouteDescriptor, RouteOwner, RoutePolicy,
            ServerMultipathCoordinator, ServerRouteRegistry, extract_completed_peer_facts,
            extract_completed_server_facts,
        };

        let derive_from_conn = |conn: &noq::Connection| -> String {
            let mut out = [0u8; 16];
            conn.export_keying_material(
                &mut out,
                shaman_protocol::CONNECTION_CORRELATION_EXPORTER_LABEL,
                b"",
            )
            .expect("QUIC TLS 1.3 exporter succeeds");
            shaman_protocol::format_correlation_id(&out)
        };

        let server_signer: IdentitySigner =
            deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x81; 32]);
        let client_signer: IdentitySigner =
            deterministic_signer(IdentityKind::SoftwareMlDsa87, [0x82; 32]);
        let server_pin = server_signer.identity().fingerprint();

        let endpoints = MultipathTestEndpoints::bind(
            &server_signer,
            &client_signer,
            &MultipathConfig::default(),
            H3Limits::default(),
        )
        .expect("bind loopback endpoints");
        let server_addr = endpoints.server_addr().expect("server addr");

        // Tiny loopback UDP relay forwarder so the standby relay path has a distinct remote address.
        let relay_client_sock =
            tokio::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .await
                .expect("bind relay front socket");
        let relay_server_sock =
            tokio::net::UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .await
                .expect("bind relay back socket");
        let relay_front_addr = relay_client_sock.local_addr().expect("relay front addr");
        let relay_back_addr = relay_server_sock.local_addr().expect("relay back addr");
        let relay_task = tokio::spawn(async move {
            let mut client_peer: Option<SocketAddr> = None;
            let mut buf_c = vec![0u8; 65_536];
            let mut buf_s = vec![0u8; 65_536];
            loop {
                tokio::select! {
                    res = relay_client_sock.recv_from(&mut buf_c) => {
                        let Ok((n, from)) = res else { break };
                        client_peer = Some(from);
                        let _ = relay_server_sock.send_to(&buf_c[..n], server_addr).await;
                    }
                    res = relay_server_sock.recv_from(&mut buf_s) => {
                        let Ok((n, _)) = res else { break };
                        if let Some(peer) = client_peer {
                            let _ = relay_client_sock.send_to(&buf_s[..n], peer).await;
                        }
                    }
                }
            }
        });

        // 1. Establish initial QUIC connection over Direct path.
        let pair1 = endpoints
            .establish(server_addr, Duration::from_secs(5))
            .await
            .expect("establish first QUIC pair");

        let client_corr_before = derive_from_conn(&pair1.client_conn);
        let server_facts_before =
            extract_completed_peer_facts(&pair1.server_conn).expect("server completed peer facts");
        let client_facts_before = extract_completed_server_facts(&pair1.client_conn, &server_pin)
            .expect("client completed server facts");
        assert_eq!(
            server_facts_before.correlation_id(),
            Some(client_corr_before.as_str()),
            "server (rustls) and client (noq) must derive the exact same QUIC correlation_id"
        );
        assert_eq!(
            client_facts_before.correlation_id(),
            Some(client_corr_before.as_str())
        );
        assert_eq!(client_corr_before.len(), 32);

        // 2. Open and validate a Relay backup path, then promote it to primary (direct -> relay handoff).
        let relay_owner = RouteOwner::Relay {
            association_id: 7,
            generation: 1,
        };
        let registry = ServerRouteRegistry::new(Some(RouteOwner::Direct));
        registry.register_remote(relay_back_addr, relay_owner);

        let (server_coord, server_driver) = ServerMultipathCoordinator::attach(
            pair1.server_conn.clone(),
            RouteOwner::Direct,
            registry,
            RoutePolicy::default(),
            MultipathConfig::default(),
        )
        .expect("attach server multipath coordinator");
        let server_coord_task = tokio::spawn(server_driver.run());

        let (client_coord, client_driver, _direct_route) = ClientMultipathCoordinator::attach(
            pair1.client_conn.clone(),
            RouteDescriptor::from_remote(RouteOwner::Direct, server_addr),
            RoutePolicy::default(),
            MultipathConfig::default(),
        )
        .expect("attach client multipath coordinator");
        let client_coord_task = tokio::spawn(client_driver.run());

        // Wait for reserved path CIDs before opening standby.
        let cid_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while pair1
            .client_conn
            .multipath_capacity()
            .is_none_or(|c| c.usable_replacement_paths != c.remaining_path_ids)
        {
            assert!(
                tokio::time::Instant::now() < cid_deadline,
                "timed out waiting for QUIC multipath CIDs"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let (relay_route_id, relay_path_id) = client_coord
            .open_and_validate_standby(RouteDescriptor::from_remote(relay_owner, relay_front_addr))
            .await
            .expect("open and validate relay standby path");
        assert_ne!(relay_path_id, noq::PathId::ZERO);

        let promoted_path_id = client_coord
            .promote_route(relay_route_id)
            .await
            .expect("promote validated relay path to primary");
        assert_eq!(promoted_path_id, relay_path_id);
        assert_eq!(
            client_coord
                .snapshot()
                .await
                .expect("client snapshot")
                .active_primary,
            Some(relay_path_id)
        );
        let _ = server_coord.snapshot().await.expect("server snapshot");

        // Correlation ID MUST remain identical on BOTH endpoints after direct -> relay handoff.
        assert_eq!(
            derive_from_conn(&pair1.client_conn),
            client_corr_before,
            "client QUIC correlation_id must survive direct-to-relay handoff"
        );
        assert_eq!(
            derive_from_conn(&pair1.server_conn),
            client_corr_before,
            "server QUIC correlation_id must survive direct-to-relay handoff"
        );
        assert_eq!(
            extract_completed_peer_facts(&pair1.server_conn)
                .expect("server facts after handoff")
                .correlation_id(),
            Some(client_corr_before.as_str())
        );

        // 3. Reconnect (fresh QUIC connection between same identities) MUST mint a fresh correlation_id.
        let endpoints2 = MultipathTestEndpoints::bind(
            &server_signer,
            &client_signer,
            &MultipathConfig::default(),
            H3Limits::default(),
        )
        .expect("bind second loopback endpoints for reconnect");
        let server_addr2 = endpoints2.server_addr().expect("second server addr");
        let pair2 = endpoints2
            .establish(server_addr2, Duration::from_secs(5))
            .await
            .expect("establish reconnected QUIC pair");
        let client_corr_reconnect = derive_from_conn(&pair2.client_conn);
        let server_facts_reconnect =
            extract_completed_peer_facts(&pair2.server_conn).expect("reconnected server facts");
        assert_eq!(
            server_facts_reconnect.correlation_id(),
            Some(client_corr_reconnect.as_str()),
            "both endpoints must agree on the reconnected QUIC correlation_id"
        );
        assert_ne!(
            client_corr_reconnect, client_corr_before,
            "reconnected QUIC connection must receive a fresh correlation_id"
        );

        pair1.client_conn.close(0u32.into(), b"done");
        pair1.server_conn.close(0u32.into(), b"done");
        pair2.client_conn.close(0u32.into(), b"done");
        pair2.server_conn.close(0u32.into(), b"done");
        client_coord_task.abort();
        server_coord_task.abort();
        relay_task.abort();
    }
}
