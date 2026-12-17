//! Full 16 ordered strategy pairs × both 256-bit TLS 1.3 cipher suites
//! (`TLS13_AES_256_GCM_SHA384` and `TLS13_CHACHA20_POLY1305_SHA256`) on real
//! isolated loopback UDP sockets, asserting all immutable completed connection
//! facts, bidirectional 1-RTT data, and distinct matching TLS exporters.

use std::{collections::BTreeSet, net::SocketAddr, sync::Arc, time::Duration};

use rustls::{HandshakeKind, NamedGroup, ProtocolVersion};
use shaman_identity::{CanonicalIdentity, IdentityKind, testing::deterministic_signer};
use shaman_pairing::{
    SERVING_IDENTITY_NAME,
    invite_v2::InviteToken,
    pq::{
        leaf::{LeafRole, build_client_leaf, build_server_leaf},
        tls::ClientEligibility,
    },
};
use shaman_quic::{
    QuicAlpn, QuicCipherSuitePolicy, QuicNegotiatedSuite, QuicPinnedClient, QuicTlsServerConfig,
    extract_completed_peer_facts, extract_completed_server_facts,
};
use shaman_tls::rustls_signature_scheme;

#[derive(Debug)]
struct AllowAll;

impl ClientEligibility for AllowAll {
    fn is_eligible(
        &self,
        _identity: &CanonicalIdentity,
        _enrollment_token: Option<&InviteToken>,
    ) -> bool {
        true
    }
}

fn loopback_v4() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

async fn run_isolated_pair(
    client_kind: IdentityKind,
    server_kind: IdentityKind,
    suite: QuicNegotiatedSuite,
    seed_base: u8,
    enrollment_token: Option<InviteToken>,
) -> [u8; 32] {
    let client_signer = deterministic_signer(client_kind, [seed_base; 32]);
    let server_signer = deterministic_signer(server_kind, [seed_base.wrapping_add(64); 32]);
    let policy = QuicCipherSuitePolicy::single(suite);

    let server_cfg = QuicTlsServerConfig::new(&server_signer, Arc::new(AllowAll), policy)
        .unwrap()
        .into_noq_server_config();
    let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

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
        assert_eq!(facts.facts().peer_role(), LeafRole::Client);
        assert_eq!(facts.identity(), &expected_client_identity);
        assert_eq!(facts.fingerprint(), expected_client_identity.fingerprint());
        assert_eq!(
            facts.proof_scheme(),
            rustls_signature_scheme(expected_client_identity.tls_scheme())
        );
        assert_eq!(facts.leaf_der(), &expected_client_leaf);
        assert_eq!(facts.enrollment_token(), expected_token_for_server.as_ref());
        assert!(!facts.arrived_via_wsl());
        assert!(!facts.facts().zero_rtt_used());
        assert_eq!(facts.facts().tickets_received(), 0);

        let mut server_exporter = [0u8; 32];
        conn.export_keying_material(&mut server_exporter, b"shaman-quic-matrix-test", b"ctx")
            .expect("server TLS exporter succeeded");

        let (mut send, mut recv) = conn.accept_bi().await.expect("server accepted stream");
        let received = recv.read_to_end(128).await.expect("server read payload");
        send.write_all(&received)
            .await
            .expect("server echoed payload");
        send.finish().expect("server finished stream");
        conn.closed().await;
        server_exporter
    });

    let client_factory = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        enrollment_token.as_ref(),
        policy,
    )
    .unwrap();
    let (client_cfg, verifier) = client_factory
        .for_attempt()
        .unwrap()
        .into_noq_client_config();
    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();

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
    assert_eq!(facts.facts().peer_role(), LeafRole::Server);
    assert_eq!(facts.identity(), &expected_server_identity);
    assert_eq!(facts.fingerprint(), expected_server_identity.fingerprint());
    assert_eq!(
        facts.proof_scheme(),
        rustls_signature_scheme(expected_server_identity.tls_scheme())
    );
    assert_eq!(facts.leaf_der(), &expected_server_leaf);
    assert_eq!(facts.facts().enrollment_token(), None);
    assert!(!facts.arrived_via_wsl());
    assert!(!facts.facts().zero_rtt_used());
    assert_eq!(facts.facts().tickets_received(), 0);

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
    conn.close(0u32.into(), b"done");

    let server_exporter = tokio::time::timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server task timed out")
        .expect("server task succeeded");
    assert_eq!(
        client_exporter, server_exporter,
        "client and server TLS exporters must match"
    );

    client_exporter
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_16_ordered_strategy_pairs_times_both_256bit_suites_on_real_isolated_sockets() {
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
                    run_isolated_pair(client_kind, server_kind, suite, seed_base, token).await;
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
