//! Reproduces both stock `noq-proto` / `rustls` QUIC configuration failures on
//! Shaman's post-quantum TLS policy, verifies fallible validation on both
//! sides, tests separate QUIC v1 Initial & Retry protection (including RFC 9001
//! Appendix A.4 and live Retry over real UDP sockets), and tests strict
//! encryption-level enforcement in `read_hs_in_space`.

mod common;

use std::{panic::AssertUnwindSafe, sync::Arc, time::Duration};

use common::{AllowAll, loopback_v4};
use noq_proto::{
    ConnectionId, Side,
    crypto::{
        ClientConfig as ProtoClientConfig, EncryptionLevel, ServerConfig as ProtoServerConfig,
        rustls::{
            QuicClientConfig as StockQuicClientConfig, QuicServerConfig as StockQuicServerConfig,
        },
    },
    transport_parameters::TransportParameters,
};
use rustls::{
    CipherSuite, ClientConfig as RustlsClientConfig, ServerConfig as RustlsServerConfig,
    SignatureScheme,
    client::{ResolvesClientCert, Resumption},
    crypto::{CryptoProvider, ring as rustls_ring},
    pki_types::ServerName,
    quic::{
        ClientConnection as RustlsQuicClientConnection,
        ServerConnection as RustlsQuicServerConnection, Space, Version,
    },
    server::{NoServerSessionStorage, ServerSessionMemoryCache},
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{IdentityKind, testing::deterministic_signer};
use shaman_pairing::{
    SERVING_IDENTITY_NAME,
    pq::tls::{
        PqClientVerifier, PqPinnedServerVerifier, certified_client_leaf, certified_server_leaf,
        pq_client_config, pq_server_config,
    },
};
use shaman_quic::{
    H3_ALPN, QUIC_V1_VERSION, QuicAlpn, QuicCipherSuitePolicy, QuicConnectionAuthError,
    QuicNegotiatedSuite, QuicPinnedClient, QuicTlsClientConfig, QuicTlsConfigError,
    QuicTlsServerConfig, extract_completed_peer_facts, extract_completed_server_facts,
    interpret_quic_v1, quic_v1_initial_suite, quic_v1_retry_tag, validate_client_rustls_config,
    validate_server_rustls_config, verify_quic_v1_retry_tag,
};
use shaman_tls::{https_provider, pq_pairing_provider, pq_relay_https_provider};

#[derive(Debug)]
struct EmptyClientCertResolver;

impl ResolvesClientCert for EmptyClientCertResolver {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        None
    }

    fn has_certs(&self) -> bool {
        false
    }
}

fn empty_transport_params(side: Side) -> TransportParameters {
    TransportParameters::read(side, &mut std::io::Cursor::new(&[][..])).unwrap()
}

#[test]
fn reproduces_stock_client_quic_configuration_failures() {
    let server = deterministic_signer(IdentityKind::HardwareMlDsa87, [1; 32]);
    let client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [2; 32]);
    let pq_client =
        pq_client_config(server.fingerprint(), &client, None, vec![H3_ALPN.to_vec()]).unwrap();

    // Failure 1a: stock rustls check_quic rejects pq_pairing_provider because AES-128 is omitted.
    let rustls_err = pq_client
        .config
        .check_quic()
        .err()
        .expect("stock rustls ClientConfig::check_quic must fail without AES-128");
    assert!(
        rustls_err.to_string().contains("TLS13_AES_128_GCM_SHA256"),
        "unexpected stock rustls error: {rustls_err}"
    );

    // Failure 1b: stock noq-proto TryFrom fails with NoInitialCipherSuite.
    let try_from_err = StockQuicClientConfig::try_from(pq_client.config.clone())
        .err()
        .expect("stock QuicClientConfig::try_from must fail without AES-128");
    assert!(
        try_from_err.to_string().contains("no initial cipher suite"),
        "unexpected stock TryFrom error: {try_from_err}"
    );

    // Failure 1c: stock noq-proto with_initial accepts the separate suite at construction time,
    // then PANICS inside start_session when stock rustls ClientConnection::new re-checks the
    // negotiated provider list and unwraps.
    let stock_cfg = StockQuicClientConfig::with_initial(pq_client.config, quic_v1_initial_suite())
        .expect("stock with_initial accepts separate AES-128 suite");
    let panicked = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let _ = stock_cfg.start_session(
            QUIC_V1_VERSION,
            SERVING_IDENTITY_NAME,
            &empty_transport_params(Side::Client),
        );
    }));
    assert!(
        panicked.is_err(),
        "stock QuicClientConfig::with_initial must reproduce the start_session panic"
    );
}

#[test]
fn reproduces_stock_server_quic_configuration_failures() {
    let server = deterministic_signer(IdentityKind::HardwareMlDsa87, [3; 32]);
    let pq_server =
        pq_server_config(&server, Arc::new(AllowAll), vec![H3_ALPN.to_vec()], false).unwrap();

    // Failure 2a: stock rustls quic_initial_suite rejects pq_pairing_provider without AES-128.
    let rustls_err = pq_server
        .config
        .quic_initial_suite()
        .err()
        .expect("stock rustls ServerConfig::quic_initial_suite must fail without AES-128");
    assert!(
        rustls_err.to_string().contains("TLS13_AES_128_GCM_SHA256"),
        "unexpected stock rustls error: {rustls_err}"
    );

    // Failure 2b: stock noq-proto TryFrom fails with NoInitialCipherSuite.
    let try_from_err = StockQuicServerConfig::try_from(pq_server.config.clone())
        .err()
        .expect("stock QuicServerConfig::try_from must fail without AES-128");
    assert!(
        try_from_err.to_string().contains("no initial cipher suite"),
        "unexpected stock TryFrom error: {try_from_err}"
    );

    // Failure 2c: stock noq-proto with_initial accepts the separate suite at construction time,
    // then PANICS inside start_session when stock rustls ServerConnection::new re-checks the
    // negotiated provider list and unwraps.
    let stock_cfg = StockQuicServerConfig::with_initial(pq_server.config, quic_v1_initial_suite())
        .expect("stock with_initial accepts separate AES-128 suite");
    let panicked = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let _ = stock_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));
    }));
    assert!(
        panicked.is_err(),
        "stock QuicServerConfig::with_initial must reproduce the start_session panic"
    );
}

#[test]
fn fallible_validation_rejects_every_policy_violation_without_panicking() {
    let server = deterministic_signer(IdentityKind::HardwareMlDsa87, [4; 32]);
    let client = deterministic_signer(IdentityKind::HardwareMlDsa65, [5; 32]);
    let initial = quic_v1_initial_suite();
    let wrong_initial = rustls_ring::cipher_suite::TLS13_AES_256_GCM_SHA384
        .tls13()
        .unwrap()
        .quic_suite()
        .unwrap();

    // Valid client and server configs pass fallible validation.
    let base_client =
        pq_client_config(server.fingerprint(), &client, None, vec![H3_ALPN.to_vec()]).unwrap();
    validate_client_rustls_config(&base_client.config, initial).unwrap();

    let base_server =
        pq_server_config(&server, Arc::new(AllowAll), vec![H3_ALPN.to_vec()], false).unwrap();
    validate_server_rustls_config(&base_server.config, initial).unwrap();

    // 1. Non-AES-128 Initial suite rejected on both client and server.
    assert_eq!(
        validate_client_rustls_config(&base_client.config, wrong_initial),
        Err(QuicTlsConfigError::InvalidInitialSuite(
            CipherSuite::TLS13_AES_256_GCM_SHA384
        ))
    );
    assert_eq!(
        validate_server_rustls_config(&base_server.config, wrong_initial),
        Err(QuicTlsConfigError::InvalidInitialSuite(
            CipherSuite::TLS13_AES_256_GCM_SHA384
        ))
    );

    // 2. Enabling AES-128 in negotiated cipher suites is rejected on both client and server.
    let mut aes128_provider = (*pq_pairing_provider()).clone();
    aes128_provider
        .cipher_suites
        .push(rustls_ring::cipher_suite::TLS13_AES_128_GCM_SHA256);
    let aes128_provider = Arc::new(aes128_provider);

    let mut aes128_client = RustlsClientConfig::builder_with_provider(aes128_provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
            server.fingerprint(),
        )))
        .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified_client_leaf(
            &client, None,
        ))));
    aes128_client.resumption = Resumption::disabled();
    aes128_client.enable_early_data = false;
    aes128_client.enable_sni = false;
    aes128_client.alpn_protocols = vec![H3_ALPN.to_vec()];
    assert_eq!(
        validate_client_rustls_config(&aes128_client, initial),
        Err(QuicTlsConfigError::Aes128EnabledForNegotiation)
    );

    let mut aes128_server = RustlsServerConfig::builder_with_provider(aes128_provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified_server_leaf(
            &server,
        ))));
    aes128_server.session_storage = Arc::new(NoServerSessionStorage {});
    aes128_server.send_tls13_tickets = 0;
    aes128_server.max_early_data_size = 0;
    aes128_server.alpn_protocols = vec![H3_ALPN.to_vec()];
    assert_eq!(
        validate_server_rustls_config(&aes128_server, initial),
        Err(QuicTlsConfigError::Aes128EnabledForNegotiation)
    );

    // 3. Classical KX groups or classical hybrid fallback rejected.
    let mut classical_kx = (*pq_pairing_provider()).clone();
    classical_kx.kx_groups.push(rustls_ring::kx_group::X25519);
    let mut bad_kx_client = RustlsClientConfig::builder_with_provider(Arc::new(classical_kx))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
            server.fingerprint(),
        )))
        .with_no_client_auth();
    bad_kx_client.enable_sni = false;
    bad_kx_client.alpn_protocols = vec![H3_ALPN.to_vec()];
    assert!(matches!(
        validate_client_rustls_config(&bad_kx_client, initial),
        Err(QuicTlsConfigError::DisallowedKeyExchangeGroups(_))
    ));

    // Non-strict X25519MLKEM768 (which emits a classical hybrid component) is rejected.
    let mut non_strict_kem = (*pq_pairing_provider()).clone();
    non_strict_kem.kx_groups = vec![https_provider().kx_groups[0]];
    let mut non_strict_client = RustlsClientConfig::builder_with_provider(Arc::new(non_strict_kem))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
            server.fingerprint(),
        )))
        .with_no_client_auth();
    non_strict_client.enable_sni = false;
    non_strict_client.alpn_protocols = vec![H3_ALPN.to_vec()];
    assert_eq!(
        validate_client_rustls_config(&non_strict_client, initial),
        Err(QuicTlsConfigError::ClassicalKeyShareFallbackEnabled)
    );

    // 4. Classical signature schemes rejected (e.g. web PKI relay provider).
    let mut webpki_sig_client =
        RustlsClientConfig::builder_with_provider(pq_relay_https_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server.fingerprint(),
            )))
            .with_no_client_auth();
    webpki_sig_client.enable_sni = false;
    webpki_sig_client.alpn_protocols = vec![H3_ALPN.to_vec()];
    assert_eq!(
        validate_client_rustls_config(&webpki_sig_client, initial),
        Err(QuicTlsConfigError::DisallowedSignatureSchemes)
    );

    // 5. Wrong ALPN (`h2` or empty) rejected on both sides.
    let mut h2_client = (*base_client.config).clone();
    h2_client.alpn_protocols = vec![b"h2".to_vec()];
    assert!(matches!(
        validate_client_rustls_config(&h2_client, initial),
        Err(QuicTlsConfigError::InvalidAlpnProtocols(_))
    ));
    let mut empty_alpn_server = (*base_server.config).clone();
    empty_alpn_server.alpn_protocols.clear();
    assert!(matches!(
        validate_server_rustls_config(&empty_alpn_server, initial),
        Err(QuicTlsConfigError::InvalidAlpnProtocols(_))
    ));

    // 6. Early data rejected on both sides (including u32::MAX on server).
    let mut early_client = (*base_client.config).clone();
    early_client.enable_early_data = true;
    assert_eq!(
        validate_client_rustls_config(&early_client, initial),
        Err(QuicTlsConfigError::EarlyDataEnabled)
    );
    for bad_early in [1, u32::MAX] {
        let mut early_server = (*base_server.config).clone();
        early_server.max_early_data_size = bad_early;
        assert_eq!(
            validate_server_rustls_config(&early_server, initial),
            Err(QuicTlsConfigError::EarlyDataEnabled)
        );
    }

    // 7. Server resumption tickets and caching session storage rejected.
    let mut ticket_server = (*base_server.config).clone();
    ticket_server.send_tls13_tickets = 1;
    assert_eq!(
        validate_server_rustls_config(&ticket_server, initial),
        Err(QuicTlsConfigError::ResumptionTicketsEnabled { count: 1 })
    );
    let mut caching_server = (*base_server.config).clone();
    caching_server.session_storage = ServerSessionMemoryCache::new(16);
    assert_eq!(
        validate_server_rustls_config(&caching_server, initial),
        Err(QuicTlsConfigError::SessionStorageEnabled)
    );

    // 7b. Client without a client certificate resolver (missing mTLS identity) rejected.
    let mut no_client_cert = RustlsClientConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
            server.fingerprint(),
        )))
        .with_no_client_auth();
    no_client_cert.resumption = Resumption::disabled();
    no_client_cert.enable_early_data = false;
    no_client_cert.enable_sni = false;
    no_client_cert.alpn_protocols = vec![H3_ALPN.to_vec()];
    assert_eq!(
        validate_client_rustls_config(&no_client_cert, initial),
        Err(QuicTlsConfigError::MissingClientAuthCert)
    );
    assert_eq!(
        QuicPinnedClient::with_resolver(
            server.fingerprint(),
            Arc::new(EmptyClientCertResolver),
            QuicCipherSuitePolicy::Standard,
        )
        .err(),
        Some(QuicTlsConfigError::MissingClientAuthCert)
    );

    // 8. Client SNI rejected.
    let mut sni_client = (*base_client.config).clone();
    sni_client.enable_sni = true;
    assert_eq!(
        validate_client_rustls_config(&sni_client, initial),
        Err(QuicTlsConfigError::SniEnabled)
    );

    // 9. Invalid max_fragment_size rejected fallibly at config validation time.
    let mut bad_frag_client = (*base_client.config).clone();
    bad_frag_client.max_fragment_size = Some(16);
    assert!(matches!(
        validate_client_rustls_config(&bad_frag_client, initial),
        Err(QuicTlsConfigError::RustlsValidation(_))
    ));
    let mut bad_frag_server = (*base_server.config).clone();
    bad_frag_server.max_fragment_size = Some(16);
    assert!(matches!(
        validate_server_rustls_config(&bad_frag_server, initial),
        Err(QuicTlsConfigError::RustlsValidation(_))
    ));

    // 10. TLS 1.2-only provider rejected by rustls builder and QUIC validation.
    let mut tls12_provider = (*pq_pairing_provider()).clone();
    tls12_provider.cipher_suites =
        vec![rustls_ring::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384];
    let tls12_cfg = RustlsClientConfig::builder_with_provider(Arc::new(tls12_provider))
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
            server.fingerprint(),
        )))
        .with_no_client_auth();
    assert!(validate_client_rustls_config(&tls12_cfg, initial).is_err());

    // 11. Only QUIC v1 (0x0000_0001) is accepted; draft & unknown versions rejected.
    assert!(interpret_quic_v1(QUIC_V1_VERSION).is_ok());
    for bad_version in [0u32, 0xff00_001d, 0xff00_0020, 0xff00_0022, 0x6b33_43cf] {
        assert!(interpret_quic_v1(bad_version).is_err());
    }

    // 12. Reusing a single-attempt QuicTlsClientConfig fails fallibly without sharing verifier.
    let attempt = QuicPinnedClient::new(
        server.fingerprint(),
        &client,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap()
    .for_attempt()
    .unwrap();
    assert!(
        attempt
            .config
            .start_session(
                QUIC_V1_VERSION,
                SERVING_IDENTITY_NAME,
                &empty_transport_params(Side::Client),
            )
            .is_ok()
    );
    assert!(
        attempt
            .config
            .start_session(
                QUIC_V1_VERSION,
                SERVING_IDENTITY_NAME,
                &empty_transport_params(Side::Client),
            )
            .is_err(),
        "single-attempt QuicTlsClientConfig must refuse a second start_session"
    );
}

#[test]
fn retry_integrity_matches_rfc9001_appendix_a4_vector() {
    // RFC 9001 Appendix A.4 exact Retry Packet test vector:
    // ODCID: 0x8394c8f03e515708
    // Retry packet (header + token, excluding 16-byte tag):
    //   ff000000010008f067a5502a4262b5746f6b656e
    // Expected 16-byte Retry Integrity Tag:
    //   04a265ba2eff4d829058fb3f0f2496ba
    let odcid = ConnectionId::new(&[0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08]);
    let header_and_token: [u8; 20] = [
        0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x08, 0xf0, 0x67, 0xa5, 0x50, 0x2a, 0x42, 0x62, 0xb5,
        0x74, 0x6f, 0x6b, 0x65, 0x6e,
    ];
    let expected_tag: [u8; 16] = [
        0x04, 0xa2, 0x65, 0xba, 0x2e, 0xff, 0x4d, 0x82, 0x90, 0x58, 0xfb, 0x3f, 0x0f, 0x24, 0x96,
        0xba,
    ];

    let computed = quic_v1_retry_tag(&odcid, &header_and_token);
    assert_eq!(computed, expected_tag);

    let (header, token) = header_and_token.split_at(15);
    let mut payload = token.to_vec();
    payload.extend_from_slice(&expected_tag);
    assert!(verify_quic_v1_retry_tag(&odcid, header, &payload));

    // Tampered tag, header, ODCID, or truncated payload must all fail verification.
    let mut bad_payload = payload.clone();
    bad_payload[payload.len() - 1] ^= 0x01;
    assert!(!verify_quic_v1_retry_tag(&odcid, header, &bad_payload));

    let mut bad_header = header.to_vec();
    bad_header[0] ^= 0x01;
    assert!(!verify_quic_v1_retry_tag(&odcid, &bad_header, &payload));

    let wrong_odcid = ConnectionId::new(&[0x00; 8]);
    assert!(!verify_quic_v1_retry_tag(&wrong_odcid, header, &payload));
    assert!(!verify_quic_v1_retry_tag(
        &odcid,
        header,
        &expected_tag[..15]
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_quic_v1_retry_completes_under_separate_initial_and_retry_protection() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [10; 32]);
    let client_signer = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [11; 32]);

    let server_cfg = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap()
    .into_noq_server_config();

    let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let mut saw_unvalidated_and_sent_retry = false;
        while let Some(incoming) = server_ep.accept().await {
            if !incoming.remote_address_validated() {
                assert!(incoming.may_retry());
                incoming.retry().expect("server sends QUIC v1 Retry");
                saw_unvalidated_and_sent_retry = true;
                continue;
            }
            assert!(
                saw_unvalidated_and_sent_retry,
                "validated arrival must follow the issued Retry"
            );
            let conn = incoming
                .await
                .expect("validated retried handshake succeeds");
            let peer_facts = extract_completed_peer_facts(&conn).unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let msg = recv.read_to_end(64).await.unwrap();
            send.write_all(&msg).await.unwrap();
            send.finish().unwrap();
            conn.closed().await;
            return peer_facts;
        }
        panic!("server endpoint closed before accepting retried connection");
    });

    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
    let client_factory = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let (client_cfg, _verifier) = client_factory
        .for_attempt()
        .unwrap()
        .into_noq_client_config();

    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        client_ep
            .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
            .unwrap(),
    )
    .await
    .expect("retried QUIC handshake timed out")
    .expect("retried QUIC handshake failed");

    let server_facts = extract_completed_server_facts(&conn, &server_signer.fingerprint()).unwrap();
    assert_eq!(server_facts.peer_fingerprint(), server_signer.fingerprint());
    assert_eq!(server_facts.alpn(), QuicAlpn::H3);
    assert_eq!(
        server_facts.cipher_suite(),
        QuicNegotiatedSuite::Aes256GcmSha384
    );
    assert!(!server_facts.arrived_via_wsl());

    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"retry-ok").await.unwrap();
    send.finish().unwrap();
    let echoed = recv.read_to_end(64).await.unwrap();
    assert_eq!(echoed, b"retry-ok");
    conn.close(0u32.into(), b"done");

    let peer_facts = server_task.await.unwrap();
    assert_eq!(peer_facts.peer_fingerprint(), client_signer.fingerprint());
    assert_eq!(peer_facts.alpn(), QuicAlpn::H3);
    assert!(!peer_facts.arrived_via_wsl());
}

#[test]
fn read_hs_in_space_enforces_exact_encryption_levels_and_rejects_misaligned_splits() {
    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [12; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [13; 32]);

    let server_cfg = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let client_factory = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let client_attempt = client_factory.for_attempt().unwrap();

    let mut client = client_attempt
        .config
        .start_session(
            QUIC_V1_VERSION,
            SERVING_IDENTITY_NAME,
            &empty_transport_params(Side::Client),
        )
        .unwrap();
    let mut server =
        server_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));

    // Facts cannot be extracted before handshake completes.
    let incomplete = *client
        .peer_identity()
        .unwrap()
        .downcast::<Result<shaman_quic::CompletedQuicTlsFacts, QuicConnectionAuthError>>()
        .unwrap();
    assert_eq!(
        incomplete,
        Err(QuicConnectionAuthError::HandshakeIncomplete)
    );

    // Legacy space-unaware read_handshake is rejected unconditionally.
    assert!(server.read_handshake(b"ignored").is_err());
    assert!(client.read_handshake(b"ignored").is_err());

    // Emit ClientHello (Initial).
    let mut client_hello = Vec::new();
    assert!(client.write_handshake(&mut client_hello).is_none());
    assert!(!client_hello.is_empty());

    // 1. Supplying Handshake or ApplicationData while expecting Initial is rejected.
    assert!(
        server
            .read_handshake_in_space(&client_hello, EncryptionLevel::Handshake)
            .is_err(),
        "server expecting Initial must reject Handshake level"
    );
    assert!(
        server
            .read_handshake_in_space(&client_hello, EncryptionLevel::ApplicationData)
            .is_err(),
        "server expecting Initial must reject ApplicationData level"
    );

    // Feed ClientHello at Initial level.
    server
        .read_handshake_in_space(&client_hello, EncryptionLevel::Initial)
        .unwrap();

    // Server emits ServerHello (Initial) + Handshake keys, then EncryptedExtensions..Finished (Handshake) + 1-RTT keys.
    let mut server_hello = Vec::new();
    assert!(server.write_handshake(&mut server_hello).is_some());
    assert!(!server_hello.is_empty());

    let mut server_hs = Vec::new();
    assert!(server.write_handshake(&mut server_hs).is_some());
    assert!(!server_hs.is_empty());

    // 2. Client expecting Initial rejects ServerHello supplied at Handshake or ApplicationData.
    assert!(
        client
            .read_handshake_in_space(&server_hello, EncryptionLevel::Handshake)
            .is_err()
    );
    assert!(
        client
            .read_handshake_in_space(&server_hello, EncryptionLevel::ApplicationData)
            .is_err()
    );

    // Feed ServerHello at Initial level, then obtain Handshake keys.
    client
        .read_handshake_in_space(&server_hello, EncryptionLevel::Initial)
        .unwrap();
    let mut empty = Vec::new();
    assert!(client.write_handshake(&mut empty).is_some());

    // 3. Client now expecting Handshake rejects Initial and ApplicationData.
    assert!(
        client
            .read_handshake_in_space(&server_hs, EncryptionLevel::Initial)
            .is_err(),
        "client expecting Handshake must reject Initial level"
    );
    assert!(
        client
            .read_handshake_in_space(&server_hs, EncryptionLevel::ApplicationData)
            .is_err(),
        "client expecting Handshake must reject ApplicationData level"
    );

    // Feed Server Handshake flight at Handshake level.
    client
        .read_handshake_in_space(&server_hs, EncryptionLevel::Handshake)
        .unwrap();
    assert!(!client.is_handshaking());

    let mut client_hs = Vec::new();
    assert!(client.write_handshake(&mut client_hs).is_some());
    assert!(!client_hs.is_empty());

    // 4. Server expecting Handshake rejects Initial and ApplicationData.
    assert!(
        server
            .read_handshake_in_space(&client_hs, EncryptionLevel::Initial)
            .is_err(),
        "server expecting Handshake must reject Initial level"
    );
    assert!(
        server
            .read_handshake_in_space(&client_hs, EncryptionLevel::ApplicationData)
            .is_err(),
        "server expecting Handshake must reject ApplicationData level"
    );

    // Feed Client Handshake flight at Handshake level -> handshake completes!
    server
        .read_handshake_in_space(&client_hs, EncryptionLevel::Handshake)
        .unwrap();
    assert!(!server.is_handshaking());

    // 5. After completion, both client and server reject Initial and Handshake levels.
    for bad_level in [EncryptionLevel::Initial, EncryptionLevel::Handshake] {
        assert!(
            client
                .read_handshake_in_space(&[0u8; 4], bad_level)
                .is_err(),
            "completed client must reject {bad_level:?}"
        );
        assert!(
            server
                .read_handshake_in_space(&[0u8; 4], bad_level)
                .is_err(),
            "completed server must reject {bad_level:?}"
        );
    }

    // 6. Direct rustls read_hs_in_space check: splitting a TLS handshake message across
    //    Initial -> Handshake fails with KeyEpochWithPendingFragment / UnexpectedMessage.
    let initial = quic_v1_initial_suite();
    let pq_client = pq_client_config(
        server_signer.fingerprint(),
        &client_signer,
        None,
        vec![H3_ALPN.to_vec()],
    )
    .unwrap();
    let pq_server = pq_server_config(
        &server_signer,
        Arc::new(AllowAll),
        vec![H3_ALPN.to_vec()],
        false,
    )
    .unwrap();
    let mut raw_client = RustlsQuicClientConnection::new_with_initial(
        pq_client.config,
        Version::V1,
        ServerName::try_from(SERVING_IDENTITY_NAME).unwrap(),
        Vec::new(),
        initial,
    )
    .unwrap();
    let mut raw_server = RustlsQuicServerConnection::new_with_initial(
        pq_server.config,
        Version::V1,
        Vec::new(),
        initial,
    )
    .unwrap();
    let mut ch = Vec::new();
    let _ = raw_client.write_hs(&mut ch);
    assert!(ch.len() > 16);
    raw_server
        .read_hs_in_space(&ch[..16], Space::Initial)
        .unwrap();
    let split_err = raw_server
        .read_hs_in_space(&ch[16..], Space::Handshake)
        .expect_err("splitting a handshake message across Initial and Handshake must fail");
    assert!(
        matches!(
            split_err,
            rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::KeyEpochWithPendingFragment)
        ),
        "unexpected error for cross-space split: {split_err:?}"
    );
}

#[test]
fn rejects_handshake_flight_in_initial_before_write_handshake_on_both_client_and_server() {
    let server_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [16; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [17; 32]);
    let server_cfg = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let client_factory = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();

    // Helper: obtain valid (ClientHello, ServerHello, ServerHandshakeFlight, ClientHandshakeFlight)
    // using an honest session pair.
    let capture_flights = || {
        let mut c = client_factory
            .for_attempt()
            .unwrap()
            .config
            .start_session(
                QUIC_V1_VERSION,
                SERVING_IDENTITY_NAME,
                &empty_transport_params(Side::Client),
            )
            .unwrap();
        let mut s =
            server_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));
        let mut ch = Vec::new();
        assert!(c.write_handshake(&mut ch).is_none());
        s.read_handshake_in_space(&ch, EncryptionLevel::Initial)
            .unwrap();
        let mut sh = Vec::new();
        assert!(s.write_handshake(&mut sh).is_some());
        let mut s_hs = Vec::new();
        assert!(s.write_handshake(&mut s_hs).is_some());
        c.read_handshake_in_space(&sh, EncryptionLevel::Initial)
            .unwrap();
        let mut empty = Vec::new();
        assert!(c.write_handshake(&mut empty).is_some());
        c.read_handshake_in_space(&s_hs, EncryptionLevel::Handshake)
            .unwrap();
        let mut c_hs = Vec::new();
        assert!(c.write_handshake(&mut c_hs).is_some());
        (ch, sh, s_hs, c_hs)
    };

    // Case 1a (Client, two CRYPTO frames in one Initial packet, NO intervening write_handshake):
    // ServerHello at Initial followed immediately by EncryptedExtensions..Finished at Initial.
    {
        let mut victim_client = client_factory
            .for_attempt()
            .unwrap()
            .config
            .start_session(
                QUIC_V1_VERSION,
                SERVING_IDENTITY_NAME,
                &empty_transport_params(Side::Client),
            )
            .unwrap();
        let mut honest_server =
            server_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));

        let mut ch = Vec::new();
        assert!(victim_client.write_handshake(&mut ch).is_none());
        honest_server
            .read_handshake_in_space(&ch, EncryptionLevel::Initial)
            .unwrap();
        let mut sh = Vec::new();
        assert!(honest_server.write_handshake(&mut sh).is_some());
        let mut s_hs = Vec::new();
        assert!(honest_server.write_handshake(&mut s_hs).is_some());

        victim_client
            .read_handshake_in_space(&sh, EncryptionLevel::Initial)
            .unwrap();
        // Deliberately do NOT call `victim_client.write_handshake(...)` before Frame 2!
        let err = victim_client
            .read_handshake_in_space(&s_hs, EncryptionLevel::Initial)
            .expect_err(
                "client must reject Handshake flight in second Initial CRYPTO frame before write_handshake",
            );
        assert_eq!(err.code, noq_proto::TransportErrorCode::PROTOCOL_VIOLATION);
    }

    // Case 1b (Client, ServerHello || EncryptedExtensions..Finished concatenated in ONE Initial frame):
    {
        let mut victim_client = client_factory
            .for_attempt()
            .unwrap()
            .config
            .start_session(
                QUIC_V1_VERSION,
                SERVING_IDENTITY_NAME,
                &empty_transport_params(Side::Client),
            )
            .unwrap();
        let mut honest_server =
            server_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));

        let mut ch = Vec::new();
        assert!(victim_client.write_handshake(&mut ch).is_none());
        honest_server
            .read_handshake_in_space(&ch, EncryptionLevel::Initial)
            .unwrap();
        let mut combined = Vec::new();
        assert!(honest_server.write_handshake(&mut combined).is_some());
        assert!(honest_server.write_handshake(&mut combined).is_some());

        let err = victim_client
            .read_handshake_in_space(&combined, EncryptionLevel::Initial)
            .expect_err("client must reject ServerHello || Handshake flight in a single Initial CRYPTO frame");
        assert_eq!(err.code, noq_proto::TransportErrorCode::PROTOCOL_VIOLATION);
    }

    // Case 2a (Server, two CRYPTO frames in one Initial packet, NO intervening write_handshake):
    // ClientHello at Initial followed immediately by client Certificate..Finished at Initial.
    {
        let (ch, _sh, _s_hs, c_hs) = capture_flights();
        let mut victim_server =
            server_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));

        victim_server
            .read_handshake_in_space(&ch, EncryptionLevel::Initial)
            .unwrap();
        // Deliberately do NOT call `victim_server.write_handshake(...)` before Frame 2!
        let err = victim_server
            .read_handshake_in_space(&c_hs, EncryptionLevel::Initial)
            .expect_err(
                "server must reject client Handshake flight in second Initial CRYPTO frame before write_handshake",
            );
        assert_eq!(err.code, noq_proto::TransportErrorCode::PROTOCOL_VIOLATION);
    }

    // Case 2b (Server, ClientHello || client Handshake flight concatenated in ONE Initial frame):
    {
        let (mut combined, _sh, _s_hs, c_hs) = capture_flights();
        combined.extend_from_slice(&c_hs);
        let mut victim_server =
            server_cfg.start_session(QUIC_V1_VERSION, &empty_transport_params(Side::Server));

        let err = victim_server
            .read_handshake_in_space(&combined, EncryptionLevel::Initial)
            .expect_err("server must reject ClientHello || client Handshake flight in one Initial CRYPTO frame");
        assert_eq!(err.code, noq_proto::TransportErrorCode::PROTOCOL_VIOLATION);
    }
}

#[test]
fn standard_provider_omits_aes128_and_single_suite_providers_stay_256bit_only() {
    for policy in [
        QuicCipherSuitePolicy::Standard,
        QuicCipherSuitePolicy::Aes256GcmOnly,
        QuicCipherSuitePolicy::ChaCha20Poly1305Only,
    ] {
        let provider: Arc<CryptoProvider> = policy.provider();
        assert!(!provider.cipher_suites.is_empty());
        for cs in &provider.cipher_suites {
            assert_ne!(
                cs.suite(),
                CipherSuite::TLS13_AES_128_GCM_SHA256,
                "AES-128 must never appear in {policy:?}"
            );
            assert!(QuicNegotiatedSuite::from_rustls(cs.suite()).is_some());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn noq_proto_forwards_actual_encryption_levels_over_live_sockets() {
    use std::sync::Mutex;

    struct RecordingClientConfig {
        inner: Arc<QuicTlsClientConfig>,
        levels: Arc<Mutex<Vec<EncryptionLevel>>>,
    }
    struct RecordingServerConfig {
        inner: QuicTlsServerConfig,
        levels: Arc<Mutex<Vec<EncryptionLevel>>>,
    }
    struct RecordingSession {
        inner: Box<dyn noq_proto::crypto::Session>,
        levels: Arc<Mutex<Vec<EncryptionLevel>>>,
    }

    impl ProtoClientConfig for RecordingClientConfig {
        fn start_session(
            &self,
            version: u32,
            server_name: &str,
            params: &TransportParameters,
        ) -> Result<Box<dyn noq_proto::crypto::Session>, noq_proto::ConnectError> {
            Ok(Box::new(RecordingSession {
                inner: self.inner.start_session(version, server_name, params)?,
                levels: self.levels.clone(),
            }))
        }
    }

    impl ProtoServerConfig for RecordingServerConfig {
        fn initial_keys(
            &self,
            version: u32,
            dst_cid: ConnectionId,
        ) -> Result<noq_proto::crypto::Keys, noq_proto::crypto::UnsupportedVersion> {
            self.inner.initial_keys(version, dst_cid)
        }
        fn retry_tag(&self, version: u32, orig_dst_cid: ConnectionId, packet: &[u8]) -> [u8; 16] {
            self.inner.retry_tag(version, orig_dst_cid, packet)
        }
        fn start_session(
            &self,
            version: u32,
            params: &TransportParameters,
        ) -> Box<dyn noq_proto::crypto::Session> {
            Box::new(RecordingSession {
                inner: self.inner.start_session(version, params),
                levels: self.levels.clone(),
            })
        }
    }

    impl noq_proto::crypto::Session for RecordingSession {
        fn initial_keys(&self, dst_cid: ConnectionId, side: Side) -> noq_proto::crypto::Keys {
            self.inner.initial_keys(dst_cid, side)
        }
        fn handshake_data(&self) -> Option<Box<dyn std::any::Any>> {
            self.inner.handshake_data()
        }
        fn peer_identity(&self) -> Option<Box<dyn std::any::Any>> {
            self.inner.peer_identity()
        }
        fn early_crypto(
            &self,
        ) -> Option<(
            Box<dyn noq_proto::crypto::HeaderKey>,
            Box<dyn noq_proto::crypto::PacketKey>,
        )> {
            self.inner.early_crypto()
        }
        fn early_data_accepted(&self) -> Option<bool> {
            self.inner.early_data_accepted()
        }
        fn is_handshaking(&self) -> bool {
            self.inner.is_handshaking()
        }
        fn read_handshake(&mut self, _buf: &[u8]) -> Result<bool, noq_proto::TransportError> {
            panic!(
                "noq-proto must call read_handshake_in_space, never space-unaware read_handshake"
            )
        }
        fn read_handshake_in_space(
            &mut self,
            buf: &[u8],
            level: EncryptionLevel,
        ) -> Result<bool, noq_proto::TransportError> {
            self.levels.lock().unwrap().push(level);
            self.inner.read_handshake_in_space(buf, level)
        }
        fn transport_parameters(
            &self,
        ) -> Result<Option<TransportParameters>, noq_proto::TransportError> {
            self.inner.transport_parameters()
        }
        fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<noq_proto::crypto::Keys> {
            self.inner.write_handshake(buf)
        }
        fn poll_handshake(
            &mut self,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<bool, noq_proto::TransportError>> {
            self.inner.poll_handshake(cx)
        }
        fn cancel_handshake(&mut self) {
            self.inner.cancel_handshake();
        }
        fn next_1rtt_keys(
            &mut self,
        ) -> Option<noq_proto::crypto::KeyPair<Box<dyn noq_proto::crypto::PacketKey>>> {
            self.inner.next_1rtt_keys()
        }
        fn is_valid_retry(
            &self,
            orig_dst_cid: ConnectionId,
            header: &[u8],
            payload: &[u8],
        ) -> bool {
            self.inner.is_valid_retry(orig_dst_cid, header, payload)
        }
        fn export_keying_material(
            &self,
            output: &mut [u8],
            label: &[u8],
            context: &[u8],
        ) -> Result<(), noq_proto::crypto::ExportKeyingMaterialError> {
            self.inner.export_keying_material(output, label, context)
        }
    }

    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [14; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [15; 32]);
    let server_levels = Arc::new(Mutex::new(Vec::new()));
    let client_levels = Arc::new(Mutex::new(Vec::new()));

    let server_cfg = noq::ServerConfig::with_crypto(Arc::new(RecordingServerConfig {
        inner: QuicTlsServerConfig::new(
            &server_signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap(),
        levels: server_levels.clone(),
    }));
    let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let conn = server_ep.accept().await.unwrap().await.unwrap();
        let _ = extract_completed_peer_facts(&conn).unwrap();
        conn.closed().await;
    });

    let client_attempt = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap()
    .for_attempt()
    .unwrap();
    let client_cfg = noq::ClientConfig::new(Arc::new(RecordingClientConfig {
        inner: client_attempt.config,
        levels: client_levels.clone(),
    }));
    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
    let conn = client_ep
        .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
        .unwrap()
        .await
        .unwrap();
    let _ = extract_completed_server_facts(&conn, &server_signer.fingerprint()).unwrap();
    conn.close(0u32.into(), b"done");
    server_task.await.unwrap();

    for (label, levels) in [
        ("client", client_levels.lock().unwrap().clone()),
        ("server", server_levels.lock().unwrap().clone()),
    ] {
        assert!(
            levels.contains(&EncryptionLevel::Initial),
            "{label} must observe Initial encryption level"
        );
        assert!(
            levels.contains(&EncryptionLevel::Handshake),
            "{label} must observe Handshake encryption level"
        );
        assert!(
            !levels.contains(&EncryptionLevel::ApplicationData),
            "{label} must observe zero post-handshake ApplicationData CRYPTO frames"
        );
        let first_hs = levels
            .iter()
            .position(|l| *l == EncryptionLevel::Handshake)
            .unwrap();
        let last_init = levels
            .iter()
            .rposition(|l| *l == EncryptionLevel::Initial)
            .unwrap();
        assert!(
            last_init < first_hs,
            "{label} must finish all Initial reads before Handshake reads: {levels:?}"
        );
    }
}
