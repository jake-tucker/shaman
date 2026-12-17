//! Negative security, non-disclosure, hybrid half, resumption, early-data,
//! downgrade, verifier isolation, and WSL-absence tests over real isolated
//! QUIC v1 sockets.

use std::{
    any::Any,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use noq_proto::{
    ConnectionId, Side, TransportError,
    crypto::{
        ClientConfig as ProtoClientConfig, EncryptionLevel, ExportKeyingMaterialError, HeaderKey,
        KeyPair, Keys, PacketKey, ServerConfig as ProtoServerConfig, Session as ProtoSession,
        UnsupportedVersion,
    },
    transport_parameters::TransportParameters,
};
use rustls::{
    ClientConfig as RustlsClientConfig, HandshakeKind, ServerConfig as RustlsServerConfig,
    SignatureScheme,
    client::{ResolvesClientCert, Resumption},
    crypto::{CryptoProvider, ring as rustls_ring},
    pki_types::ServerName,
    quic::{
        ClientConnection as RustlsQuicClientConnection,
        ServerConnection as RustlsQuicServerConnection, Version,
    },
    server::{NoServerSessionStorage, ResolvesServerCert, ServerSessionMemoryCache},
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{
    CallbackSigner, CanonicalIdentity, IdentityKind, IdentitySigner, testing::deterministic_signer,
};
use shaman_pairing::{
    SERVING_IDENTITY_NAME,
    invite_v2::InviteToken,
    pq::{
        leaf::{LeafRole, build_client_leaf},
        tls::{
            ClientEligibility, PeerAuthFailure, PqClientVerifier, PqPinnedServerVerifier,
            certified_client_leaf, certified_custom_leaf,
        },
    },
};
use shaman_quic::{
    H3_ALPN, QuicCipherSuitePolicy, QuicConnectionAuthError, QuicPinnedClient, QuicTlsServerConfig,
    extract_completed_peer_facts, extract_completed_server_facts, quic_v1_initial_suite,
    quic_v1_retry_tag,
};
use shaman_tls::pq_pairing_provider;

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

#[derive(Debug)]
struct ToggleEligibility(Arc<AtomicBool>);

impl ClientEligibility for ToggleEligibility {
    fn is_eligible(
        &self,
        _identity: &CanonicalIdentity,
        _enrollment_token: Option<&InviteToken>,
    ) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

fn loopback_v4() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn counting_signer(inner: IdentitySigner) -> (IdentitySigner, Arc<AtomicU64>) {
    let calls = Arc::new(AtomicU64::new(0));
    let calls_ref = calls.clone();
    let wrapped = IdentitySigner::new(CallbackSigner::new(inner.identity().clone(), move |msg| {
        calls_ref.fetch_add(1, Ordering::AcqRel);
        inner.sign(msg)
    }));
    (wrapped, calls)
}

#[derive(Debug)]
struct ObservingClientResolver {
    inner: Arc<CertifiedKey>,
    resolves: Arc<AtomicU64>,
}

impl ResolvesClientCert for ObservingClientResolver {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        self.resolves.fetch_add(1, Ordering::AcqRel);
        Some(self.inner.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Parses TLS 1.3 handshake framing in `buf` and flips 1 bit in the `verify_data`
/// of the `Finished` (`0x14`) message, returning `true` if `Finished` was found.
fn corrupt_tls13_finished_in_flight(buf: &mut [u8]) -> bool {
    let mut offset = 0usize;
    while offset + 4 <= buf.len() {
        let msg_type = buf[offset];
        let len =
            u32::from_be_bytes([0, buf[offset + 1], buf[offset + 2], buf[offset + 3]]) as usize;
        let body_start = offset + 4;
        let body_end = body_start + len;
        if body_end > buf.len() {
            return false;
        }
        if msg_type == 0x14 && len > 0 {
            buf[body_end - 1] ^= 0x01;
            return true;
        }
        offset = body_end;
    }
    false
}

/// Test-only server crypto wrapper around `QuicTlsServerConfig` that corrupts
/// the server's TLS 1.3 `Finished` message before QUIC packet protection and
/// records all client Handshake-level bytes ever received from the client.
struct CorruptFinishedServerConfig {
    inner: QuicTlsServerConfig,
    corrupted_finished: Arc<AtomicBool>,
    client_hs_bytes_received: Arc<Mutex<Vec<u8>>>,
}

impl ProtoServerConfig for CorruptFinishedServerConfig {
    fn initial_keys(
        &self,
        version: u32,
        dst_cid: ConnectionId,
    ) -> Result<Keys, UnsupportedVersion> {
        self.inner.initial_keys(version, dst_cid)
    }

    fn retry_tag(&self, version: u32, orig_dst_cid: ConnectionId, packet: &[u8]) -> [u8; 16] {
        self.inner.retry_tag(version, orig_dst_cid, packet)
    }

    fn start_session(&self, version: u32, params: &TransportParameters) -> Box<dyn ProtoSession> {
        Box::new(CorruptFinishedSession {
            inner: self.inner.start_session(version, params),
            corrupted_finished: self.corrupted_finished.clone(),
            client_hs_bytes_received: self.client_hs_bytes_received.clone(),
        })
    }
}

struct CorruptFinishedSession {
    inner: Box<dyn ProtoSession>,
    corrupted_finished: Arc<AtomicBool>,
    client_hs_bytes_received: Arc<Mutex<Vec<u8>>>,
}

impl ProtoSession for CorruptFinishedSession {
    fn initial_keys(&self, dst_cid: ConnectionId, side: Side) -> Keys {
        self.inner.initial_keys(dst_cid, side)
    }
    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        self.inner.handshake_data()
    }
    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        self.inner.peer_identity()
    }
    fn early_crypto(&self) -> Option<(Box<dyn HeaderKey>, Box<dyn PacketKey>)> {
        self.inner.early_crypto()
    }
    fn early_data_accepted(&self) -> Option<bool> {
        self.inner.early_data_accepted()
    }
    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }
    fn read_handshake(&mut self, buf: &[u8]) -> Result<bool, TransportError> {
        self.inner.read_handshake(buf)
    }
    fn read_handshake_in_space(
        &mut self,
        buf: &[u8],
        level: EncryptionLevel,
    ) -> Result<bool, TransportError> {
        if level == EncryptionLevel::Handshake {
            self.client_hs_bytes_received
                .lock()
                .unwrap()
                .extend_from_slice(buf);
        }
        self.inner.read_handshake_in_space(buf, level)
    }
    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        self.inner.transport_parameters()
    }
    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<Keys> {
        let start = buf.len();
        let keys = self.inner.write_handshake(buf);
        if buf.len() > start && corrupt_tls13_finished_in_flight(&mut buf[start..]) {
            self.corrupted_finished.store(true, Ordering::Release);
        }
        keys
    }
    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn PacketKey>>> {
        self.inner.next_1rtt_keys()
    }
    fn is_valid_retry(&self, orig_dst_cid: ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        self.inner.is_valid_retry(orig_dst_cid, header, payload)
    }
    fn export_keying_material(
        &self,
        output: &mut [u8],
        label: &[u8],
        context: &[u8],
    ) -> Result<(), ExportKeyingMaterialError> {
        self.inner.export_keying_material(output, label, context)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tampered_server_finished_aborts_before_client_identity_or_token_disclosure() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [20; 32]);
    let raw_client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [21; 32]);
    let (client_signer, client_sign_calls) = counting_signer(raw_client);
    let token = InviteToken::from_bytes([0xAB; InviteToken::LEN]);

    let base_server = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let corrupted_finished = Arc::new(AtomicBool::new(false));
    let client_hs_bytes_received = Arc::new(Mutex::new(Vec::<u8>::new()));
    let malicious_server = Arc::new(CorruptFinishedServerConfig {
        inner: base_server,
        corrupted_finished: corrupted_finished.clone(),
        client_hs_bytes_received: client_hs_bytes_received.clone(),
    });

    let server_ep = noq::Endpoint::server(
        noq::ServerConfig::with_crypto(malicious_server),
        loopback_v4(),
    )
    .unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        if let Some(incoming) = server_ep.accept().await {
            let res = incoming.await;
            assert!(
                res.is_err(),
                "server with tampered Finished must not complete handshake"
            );
        }
    });

    let resolve_calls = Arc::new(AtomicU64::new(0));
    let resolver = Arc::new(ObservingClientResolver {
        inner: certified_client_leaf(&client_signer, Some(&token)),
        resolves: resolve_calls.clone(),
    });
    let client_factory = QuicPinnedClient::with_resolver(
        server_signer.fingerprint(),
        resolver,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let (client_cfg, verifier) = client_factory
        .for_attempt()
        .unwrap()
        .into_noq_client_config();

    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        client_ep
            .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
            .unwrap(),
    )
    .await
    .expect("handshake should fail promptly, not time out");
    assert!(res.is_err(), "client must reject corrupted server Finished");

    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;

    assert!(
        corrupted_finished.load(Ordering::Acquire),
        "test server must have located and corrupted TLS 1.3 Finished"
    );
    assert_eq!(
        verifier.cert_verified_count(),
        1,
        "client verified the pinned server leaf before Finished"
    );
    assert_eq!(
        verifier.sig_verified_count(),
        1,
        "client verified the server CertificateVerify before Finished"
    );
    assert_eq!(
        client_sign_calls.load(Ordering::Acquire),
        0,
        "client must never sign CertificateVerify after a bad server Finished"
    );
    let received_hs = client_hs_bytes_received.lock().unwrap();
    assert!(
        received_hs.is_empty(),
        "client must disclose zero Handshake bytes (no leaf and no token) on tampered Finished; got {} bytes",
        received_hs.len()
    );
    let token_cn = token.enrollment_common_name();
    assert!(
        !received_hs
            .windows(token_cn.len())
            .any(|w| w == token_cn.as_bytes()),
        "enrolment token must never appear in server-received bytes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_server_pin_and_corrupt_server_proof_abort_without_client_disclosure() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa65, [22; 32]);
    let other_server = deterministic_signer(IdentityKind::HardwareMlDsa87, [23; 32]);
    let token = InviteToken::from_bytes([0xCD; InviteToken::LEN]);

    // Case 1: wrong server pin.
    {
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
            if let Some(incoming) = server_ep.accept().await {
                assert!(incoming.await.is_err());
            }
        });

        let raw_client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [24; 32]);
        let (client_signer, sign_calls) = counting_signer(raw_client);
        let client_factory = QuicPinnedClient::new(
            other_server.fingerprint(),
            &client_signer,
            Some(&token),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let (client_cfg, verifier) = client_factory
            .for_attempt()
            .unwrap()
            .into_noq_client_config();
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            client_ep
                .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(res.is_err());
        assert_eq!(
            verifier.last_failure(),
            Some(PeerAuthFailure::WrongPin {
                expected: other_server.fingerprint(),
                actual: server_signer.fingerprint(),
            })
        );
        assert_eq!(sign_calls.load(Ordering::Acquire), 0);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    // Case 2: matching pin but corrupted server CertificateVerify proof.
    {
        let honest = server_signer.clone();
        let corrupt_server = IdentitySigner::new(CallbackSigner::new(
            server_signer.identity().clone(),
            move |msg| {
                let mut sig = honest.sign(msg)?;
                sig[0] ^= 0xFF;
                Ok(sig)
            },
        ));
        let server_cfg = QuicTlsServerConfig::new(
            &corrupt_server,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap()
        .into_noq_server_config();
        let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            if let Some(incoming) = server_ep.accept().await {
                assert!(incoming.await.is_err());
            }
        });

        let raw_client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [25; 32]);
        let (client_signer, sign_calls) = counting_signer(raw_client);
        let client_factory = QuicPinnedClient::new(
            server_signer.fingerprint(),
            &client_signer,
            Some(&token),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let (client_cfg, verifier) = client_factory
            .for_attempt()
            .unwrap()
            .into_noq_client_config();
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            client_ep
                .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
                .unwrap(),
        )
        .await
        .unwrap();
        assert!(res.is_err());
        assert!(matches!(
            verifier.last_failure(),
            Some(PeerAuthFailure::FailedProof(_))
        ));
        assert_eq!(sign_calls.load(Ordering::Acquire), 0);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }
}

/// Mutates a composite RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512` signature
/// (`3309` bytes ML-DSA-65 || DER ECDSA P-256 signature) according to `mode`.
#[derive(Clone, Copy, Debug)]
enum HybridHalfTamper {
    MissingP256,
    MissingMlDsa,
    CorruptMlDsa,
    CorruptP256,
}

/// Test-only raw `rustls::sign::SigningKey` that bypasses `CallbackSigner`'s
/// local length check so truncated half-signatures (missing P-256 or missing
/// ML-DSA-65) actually cross the real QUIC wire to exercise the receiver's
/// `CertificateVerify` rejection.
#[derive(Clone, Debug)]
struct TamperedHybridSigningKey {
    honest: IdentitySigner,
    mode: HybridHalfTamper,
}

impl rustls::sign::SigningKey for TamperedHybridSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        let scheme = shaman_tls::rustls_signature_scheme(self.honest.tls_scheme());
        offered
            .contains(&scheme)
            .then(|| Box::new(self.clone()) as Box<dyn rustls::sign::Signer>)
    }

    fn algorithm(&self) -> rustls::SignatureAlgorithm {
        rustls::SignatureAlgorithm::Unknown(0)
    }

    fn public_key(&self) -> Option<rustls::pki_types::SubjectPublicKeyInfoDer<'_>> {
        Some(rustls::pki_types::SubjectPublicKeyInfoDer::from(
            self.honest.identity().spki_der(),
        ))
    }
}

impl rustls::sign::Signer for TamperedHybridSigningKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        const ML_DSA_65_SIG_LEN: usize = 3309;
        let mut sig = self
            .honest
            .sign(message)
            .map_err(|err| rustls::Error::General(err.to_string()))?;
        assert!(sig.len() > ML_DSA_65_SIG_LEN);
        match self.mode {
            HybridHalfTamper::MissingP256 => sig.truncate(ML_DSA_65_SIG_LEN),
            HybridHalfTamper::MissingMlDsa => {
                sig = sig.split_off(ML_DSA_65_SIG_LEN);
            }
            HybridHalfTamper::CorruptMlDsa => sig[16] ^= 0x01,
            HybridHalfTamper::CorruptP256 => {
                let last = sig.len() - 1;
                sig[last] ^= 0x01;
            }
        }
        Ok(sig)
    }

    fn scheme(&self) -> SignatureScheme {
        shaman_tls::rustls_signature_scheme(self.honest.tls_scheme())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hybrid_composite_rejects_missing_or_corrupted_half_in_both_directions() {
    let honest_hybrid = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [30; 32]);
    let peer_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [31; 32]);

    for mode in [
        HybridHalfTamper::MissingP256,
        HybridHalfTamper::MissingMlDsa,
        HybridHalfTamper::CorruptMlDsa,
        HybridHalfTamper::CorruptP256,
    ] {
        // Direction 1: malicious hybrid server -> client rejects before client signing.
        {
            let server_leaf = shaman_pairing::pq::leaf::build_server_leaf(honest_hybrid.identity());
            let bad_certified = Arc::new(CertifiedKey::new(
                vec![server_leaf],
                Arc::new(TamperedHybridSigningKey {
                    honest: honest_hybrid.clone(),
                    mode,
                }),
            ));
            let server_cfg = QuicTlsServerConfig::with_resolver(
                Arc::new(SingleCertAndKey::from(bad_certified)),
                Arc::new(AllowAll),
                QuicCipherSuitePolicy::Standard,
            )
            .unwrap()
            .into_noq_server_config();
            let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
            let server_addr = server_ep.local_addr().unwrap();
            let server_task = tokio::spawn(async move {
                if let Some(incoming) = server_ep.accept().await {
                    assert!(incoming.await.is_err());
                }
            });

            let (client_signer, sign_calls) = counting_signer(peer_signer.clone());
            let client_factory = QuicPinnedClient::new(
                honest_hybrid.fingerprint(),
                &client_signer,
                None,
                QuicCipherSuitePolicy::Standard,
            )
            .unwrap();
            let (client_cfg, verifier) = client_factory
                .for_attempt()
                .unwrap()
                .into_noq_client_config();
            let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
            let res = tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            .unwrap();
            assert!(res.is_err(), "client must reject tampered hybrid server");
            assert!(matches!(
                verifier.last_failure(),
                Some(PeerAuthFailure::FailedProof(_))
            ));
            assert_eq!(sign_calls.load(Ordering::Acquire), 0);
            let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
        }

        // Direction 2: malicious hybrid client -> server rejects proof.
        {
            let client_leaf = build_client_leaf(honest_hybrid.identity(), None);
            let bad_certified = Arc::new(CertifiedKey::new(
                vec![client_leaf],
                Arc::new(TamperedHybridSigningKey {
                    honest: honest_hybrid.clone(),
                    mode,
                }),
            ));
            let server_tls = QuicTlsServerConfig::new(
                &peer_signer,
                Arc::new(AllowAll),
                QuicCipherSuitePolicy::Standard,
            )
            .unwrap();
            let server_verifier = server_tls.verifier().clone();
            let server_ep =
                noq::Endpoint::server(server_tls.into_noq_server_config(), loopback_v4()).unwrap();
            let server_addr = server_ep.local_addr().unwrap();
            let server_task = tokio::spawn(async move {
                let incoming = server_ep.accept().await.unwrap();
                assert!(
                    incoming.await.is_err(),
                    "server must reject tampered hybrid client"
                );
            });

            let client_factory = QuicPinnedClient::with_resolver(
                peer_signer.fingerprint(),
                Arc::new(SingleCertAndKey::from(bad_certified)),
                QuicCipherSuitePolicy::Standard,
            )
            .unwrap();
            let (client_cfg, _verifier) = client_factory
                .for_attempt()
                .unwrap()
                .into_noq_client_config();
            let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
            if let Ok(Ok(conn)) = tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(client_cfg, server_addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            {
                let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            }
            tokio::time::timeout(Duration::from_secs(5), server_task)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                server_verifier.last_failure(),
                Some(PeerAuthFailure::FailedProof(_))
            ));
        }
    }
}

/// Minimal test-only raw `noq_proto::crypto::ClientConfig` wrapping an arbitrary
/// `rustls::ClientConfig` (using our separate QUIC v1 Initial suite) so tests
/// can simulate adversarial peers (ticket-caching clients, AES-128-only,
/// classical KX, h2 ALPN, early data) against Shaman's production server.
struct RawTestClientConfig {
    inner: Arc<RustlsClientConfig>,
    initial: rustls::quic::Suite,
    observed_tickets: Arc<AtomicU64>,
    observed_handshake_kind: Arc<Mutex<Option<HandshakeKind>>>,
}

impl ProtoClientConfig for RawTestClientConfig {
    fn start_session(
        &self,
        _version: u32,
        server_name: &str,
        params: &TransportParameters,
    ) -> Result<Box<dyn ProtoSession>, noq_proto::ConnectError> {
        let mut p = Vec::new();
        params.write(&mut p);
        let conn = RustlsQuicClientConnection::new_with_initial(
            self.inner.clone(),
            Version::V1,
            ServerName::try_from(server_name).unwrap().to_owned(),
            p,
            self.initial,
        )
        .unwrap();
        Ok(Box::new(RawTestSession {
            inner: rustls::quic::Connection::Client(conn),
            initial: self.initial,
            got_hs: false,
            next: None,
            observed_tickets: Some(self.observed_tickets.clone()),
            observed_handshake_kind: Some(self.observed_handshake_kind.clone()),
        }))
    }
}

struct RawTestServerConfig {
    inner: Arc<RustlsServerConfig>,
    initial: rustls::quic::Suite,
}

impl ProtoServerConfig for RawTestServerConfig {
    fn initial_keys(
        &self,
        _version: u32,
        dst_cid: ConnectionId,
    ) -> Result<Keys, UnsupportedVersion> {
        let keys = self
            .initial
            .keys(&dst_cid, rustls::Side::Server, Version::V1);
        Ok(Keys {
            header: KeyPair {
                local: Box::new(keys.local.header),
                remote: Box::new(keys.remote.header),
            },
            packet: KeyPair {
                local: Box::new(keys.local.packet),
                remote: Box::new(keys.remote.packet),
            },
        })
    }

    fn retry_tag(&self, _version: u32, orig_dst_cid: ConnectionId, packet: &[u8]) -> [u8; 16] {
        quic_v1_retry_tag(&orig_dst_cid, packet)
    }

    fn start_session(&self, _version: u32, params: &TransportParameters) -> Box<dyn ProtoSession> {
        let mut p = Vec::new();
        params.write(&mut p);
        let conn = RustlsQuicServerConnection::new_with_initial(
            self.inner.clone(),
            Version::V1,
            p,
            self.initial,
        )
        .unwrap();
        Box::new(RawTestSession {
            inner: rustls::quic::Connection::Server(conn),
            initial: self.initial,
            got_hs: false,
            next: None,
            observed_tickets: None,
            observed_handshake_kind: None,
        })
    }
}

struct RawTestSession {
    inner: rustls::quic::Connection,
    initial: rustls::quic::Suite,
    got_hs: bool,
    next: Option<rustls::quic::Secrets>,
    observed_tickets: Option<Arc<AtomicU64>>,
    observed_handshake_kind: Option<Arc<Mutex<Option<HandshakeKind>>>>,
}

impl ProtoSession for RawTestSession {
    fn initial_keys(&self, dst_cid: ConnectionId, side: Side) -> Keys {
        let rside = match side {
            Side::Client => rustls::Side::Client,
            Side::Server => rustls::Side::Server,
        };
        let keys = self.initial.keys(&dst_cid, rside, Version::V1);
        Keys {
            header: KeyPair {
                local: Box::new(keys.local.header),
                remote: Box::new(keys.remote.header),
            },
            packet: KeyPair {
                local: Box::new(keys.local.packet),
                remote: Box::new(keys.remote.packet),
            },
        }
    }
    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        self.got_hs.then(|| Box::new(()) as Box<dyn Any>)
    }
    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        None
    }
    fn early_crypto(&self) -> Option<(Box<dyn HeaderKey>, Box<dyn PacketKey>)> {
        let keys = self.inner.zero_rtt_keys()?;
        Some((Box::new(keys.header), Box::new(keys.packet)))
    }
    fn early_data_accepted(&self) -> Option<bool> {
        match self.inner {
            rustls::quic::Connection::Client(ref c) => Some(c.is_early_data_accepted()),
            _ => None,
        }
    }
    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }
    fn read_handshake(&mut self, buf: &[u8]) -> Result<bool, TransportError> {
        self.read_handshake_in_space(buf, EncryptionLevel::Initial)
    }
    fn read_handshake_in_space(
        &mut self,
        buf: &[u8],
        level: EncryptionLevel,
    ) -> Result<bool, TransportError> {
        let space = match level {
            EncryptionLevel::Initial => rustls::quic::Space::Initial,
            EncryptionLevel::Handshake => rustls::quic::Space::Handshake,
            EncryptionLevel::ApplicationData => rustls::quic::Space::ApplicationData,
        };
        self.inner.read_hs_in_space(buf, space).map_err(|e| {
            if let Some(alert) = self.inner.alert() {
                TransportError::new(
                    noq_proto::TransportErrorCode::crypto(alert.into()),
                    e.to_string(),
                )
            } else {
                TransportError::new(
                    noq_proto::TransportErrorCode::PROTOCOL_VIOLATION,
                    e.to_string(),
                )
            }
        })?;
        if let rustls::quic::Connection::Client(ref c) = self.inner
            && let Some(ref counter) = self.observed_tickets
        {
            counter.store(u64::from(c.tls13_tickets_received()), Ordering::Release);
        }
        if let Some(ref kind_slot) = self.observed_handshake_kind
            && let Some(kind) = self.inner.handshake_kind()
        {
            *kind_slot.lock().unwrap() = Some(kind);
        }
        if !self.got_hs && (self.inner.alpn_protocol().is_some() || !self.inner.is_handshaking()) {
            self.got_hs = true;
            return Ok(true);
        }
        Ok(false)
    }
    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        let side = match self.inner {
            rustls::quic::Connection::Client(_) => Side::Client,
            rustls::quic::Connection::Server(_) => Side::Server,
        };
        match self.inner.quic_transport_parameters() {
            None => Ok(None),
            Some(buf) => Ok(Some(TransportParameters::read(
                side,
                &mut std::io::Cursor::new(buf),
            )?)),
        }
    }
    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<Keys> {
        let keys = match self.inner.write_hs(buf)? {
            rustls::quic::KeyChange::Handshake { keys } => keys,
            rustls::quic::KeyChange::OneRtt { keys, next } => {
                self.next = Some(next);
                keys
            }
        };
        Some(Keys {
            header: KeyPair {
                local: Box::new(keys.local.header),
                remote: Box::new(keys.remote.header),
            },
            packet: KeyPair {
                local: Box::new(keys.local.packet),
                remote: Box::new(keys.remote.packet),
            },
        })
    }
    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn PacketKey>>> {
        let keys = self.next.as_mut()?.next_packet_keys();
        Some(KeyPair {
            local: Box::new(keys.local),
            remote: Box::new(keys.remote),
        })
    }
    fn is_valid_retry(&self, orig_dst_cid: ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        shaman_quic::verify_quic_v1_retry_tag(&orig_dst_cid, header, payload)
    }
    fn export_keying_material(
        &self,
        output: &mut [u8],
        label: &[u8],
        context: &[u8],
    ) -> Result<(), ExportKeyingMaterialError> {
        self.inner
            .export_keying_material(output, label, Some(context))
            .map_err(|_| ExportKeyingMaterialError)?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_resumption_tickets_and_enforces_fresh_handshake_on_withdrawal() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [40; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [41; 32]);

    // Part A: Adversarial ticket-caching client against Shaman QUIC server.
    // Server sends 0 tickets, so withdrawing client eligibility blocks connection 2 at TLS.
    let eligible = Arc::new(AtomicBool::new(true));
    let server_tls = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(ToggleEligibility(eligible.clone())),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let server_ep =
        noq::Endpoint::server(server_tls.into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        // Accept connection 1 (eligible).
        let conn1 = server_ep.accept().await.unwrap().await.unwrap();
        let facts1 = extract_completed_peer_facts(&conn1).unwrap();
        assert_eq!(facts1.handshake_kind(), HandshakeKind::Full);
        let (mut s, mut r) = conn1.accept_bi().await.unwrap();
        let b = r.read_to_end(32).await.unwrap();
        s.write_all(&b).await.unwrap();
        s.finish().unwrap();
        conn1.closed().await;

        // Connection 2 arrives after withdrawal -> must fail at TLS handshake.
        let incoming2 = server_ep.accept().await.unwrap();
        assert!(
            incoming2.await.is_err(),
            "withdrawn peer must be rejected on second connection (no resumption)"
        );
    });

    let mut caching_tls = RustlsClientConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
            server_signer.fingerprint(),
        )))
        .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified_client_leaf(
            &client_signer,
            None,
        ))));
    caching_tls.resumption = Resumption::in_memory_sessions(32);
    caching_tls.enable_early_data = true;
    caching_tls.enable_sni = false;
    caching_tls.alpn_protocols = vec![H3_ALPN.to_vec()];

    let tickets = Arc::new(AtomicU64::new(0));
    let hs_kind = Arc::new(Mutex::new(None));
    let raw_client = Arc::new(RawTestClientConfig {
        inner: Arc::new(caching_tls),
        initial: quic_v1_initial_suite(),
        observed_tickets: tickets.clone(),
        observed_handshake_kind: hs_kind.clone(),
    });
    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();

    // Connection 1 succeeds, receives zero TLS 1.3 tickets.
    let conn1 = client_ep
        .connect_with(
            noq::ClientConfig::new(raw_client.clone()),
            server_addr,
            SERVING_IDENTITY_NAME,
        )
        .unwrap()
        .await
        .unwrap();
    let (mut s, mut r) = conn1.open_bi().await.unwrap();
    s.write_all(b"first").await.unwrap();
    s.finish().unwrap();
    assert_eq!(r.read_to_end(32).await.unwrap(), b"first");
    conn1.close(0u32.into(), b"done");
    assert_eq!(tickets.load(Ordering::Acquire), 0);
    assert_eq!(*hs_kind.lock().unwrap(), Some(HandshakeKind::Full));

    // Withdraw client eligibility and dial again; 0-RTT must be unavailable and handshake must fail.
    eligible.store(false, Ordering::Release);
    let connecting2 = client_ep
        .connect_with(
            noq::ClientConfig::new(raw_client),
            server_addr,
            SERVING_IDENTITY_NAME,
        )
        .unwrap();
    let connecting2 = match connecting2.into_0rtt() {
        Ok(_) => panic!("0-RTT must never succeed against Shaman QUIC server"),
        Err(c) => c,
    };
    if let Ok(Ok(conn2)) = tokio::time::timeout(Duration::from_secs(5), connecting2).await {
        let _ = tokio::time::timeout(Duration::from_secs(3), conn2.closed()).await;
    }
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .unwrap()
        .unwrap();

    // Part B: Adversarial ticket-sending server against Shaman QUIC client.
    // Completed connection fact extraction rejects unsolicited TLS 1.3 resumption tickets.
    let mut ticket_server_tls = RustlsServerConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(
            shaman_pairing::pq::tls::certified_server_leaf(&server_signer),
        )));
    ticket_server_tls.session_storage = ServerSessionMemoryCache::new(32);
    ticket_server_tls.send_tls13_tickets = 2;
    ticket_server_tls.max_early_data_size = 0;
    ticket_server_tls.alpn_protocols = vec![H3_ALPN.to_vec()];

    let adv_server_ep = noq::Endpoint::server(
        noq::ServerConfig::with_crypto(Arc::new(RawTestServerConfig {
            inner: Arc::new(ticket_server_tls),
            initial: quic_v1_initial_suite(),
        })),
        loopback_v4(),
    )
    .unwrap();
    let adv_addr = adv_server_ep.local_addr().unwrap();
    let adv_server_task = tokio::spawn(async move {
        let conn = adv_server_ep.accept().await.unwrap().await.unwrap();
        let (mut s, mut r) = conn.accept_bi().await.unwrap();
        let data = r.read_to_end(32).await.unwrap();
        s.write_all(&data).await.unwrap();
        s.finish().unwrap();
        conn.closed().await;
    });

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
    let adv_client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
    let connecting = adv_client_ep
        .connect_with(client_cfg, adv_addr, SERVING_IDENTITY_NAME)
        .unwrap();
    // Shaman client never enables 0-RTT.
    let connecting = match connecting.into_0rtt() {
        Ok(_) => panic!("Shaman QUIC client must never enable 0-RTT"),
        Err(c) => c,
    };
    let conn = connecting.await.unwrap();
    // Exchange one round trip so post-handshake NewSessionTicket 1-RTT CRYPTO frames arrive.
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    s.write_all(b"ping").await.unwrap();
    s.finish().unwrap();
    assert_eq!(r.read_to_end(32).await.unwrap(), b"ping");

    let fact_err = extract_completed_server_facts(&conn, &server_signer.fingerprint())
        .expect_err("completed connection facts must reject unsolicited TLS 1.3 tickets");
    assert!(
        matches!(
            fact_err,
            QuicConnectionAuthError::UnexpectedResumptionTicket { count } if count > 0
        ),
        "expected UnexpectedResumptionTicket, got {fact_err:?}"
    );
    conn.close(0u32.into(), b"done");
    adv_server_task.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_aes128_classical_kx_h2_alpn_downgrades_and_server_leaf_token() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [50; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [51; 32]);
    let initial = quic_v1_initial_suite();

    let shaman_server = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(AllowAll),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap()
    .into_noq_server_config();
    let server_ep = noq::Endpoint::server(shaman_server, loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    // Spawn server accepting 3 downgrade attempts and asserting all 3 fail.
    let server_task = tokio::spawn(async move {
        for _ in 0..3 {
            let incoming = server_ep.accept().await.unwrap();
            assert!(
                incoming.await.is_err(),
                "Shaman QUIC server must reject downgraded peer"
            );
        }
    });

    // 1. AES-128-GCM-only client -> rejected by Shaman server.
    {
        let mut aes128_only = (*pq_pairing_provider()).clone();
        aes128_only.cipher_suites = vec![rustls_ring::cipher_suite::TLS13_AES_128_GCM_SHA256];
        let mut tls = RustlsClientConfig::builder_with_provider(Arc::new(aes128_only))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server_signer.fingerprint(),
            )))
            .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified_client_leaf(
                &client_signer,
                None,
            ))));
        tls.enable_sni = false;
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let cfg = noq::ClientConfig::new(Arc::new(RawTestClientConfig {
            inner: Arc::new(tls),
            initial,
            observed_tickets: Arc::new(AtomicU64::new(0)),
            observed_handshake_kind: Arc::new(Mutex::new(None)),
        }));
        assert!(
            tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(cfg, server_addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            .unwrap()
            .is_err()
        );
    }

    // 2. Classical-KX-only client (X25519) -> rejected by Shaman server (no classical retry).
    {
        let mut classical_kx = (*pq_pairing_provider()).clone();
        classical_kx.kx_groups = vec![rustls_ring::kx_group::X25519];
        let mut tls = RustlsClientConfig::builder_with_provider(Arc::new(classical_kx))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server_signer.fingerprint(),
            )))
            .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified_client_leaf(
                &client_signer,
                None,
            ))));
        tls.enable_sni = false;
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let cfg = noq::ClientConfig::new(Arc::new(RawTestClientConfig {
            inner: Arc::new(tls),
            initial,
            observed_tickets: Arc::new(AtomicU64::new(0)),
            observed_handshake_kind: Arc::new(Mutex::new(None)),
        }));
        assert!(
            tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(cfg, server_addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            .unwrap()
            .is_err()
        );
    }

    // 3. `h2`-only ALPN client -> rejected by Shaman server (`h3` required on QUIC).
    {
        let mut tls = RustlsClientConfig::builder_with_provider(pq_pairing_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server_signer.fingerprint(),
            )))
            .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(certified_client_leaf(
                &client_signer,
                None,
            ))));
        tls.enable_sni = false;
        tls.alpn_protocols = vec![b"h2".to_vec()];
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let cfg = noq::ClientConfig::new(Arc::new(RawTestClientConfig {
            inner: Arc::new(tls),
            initial,
            observed_tickets: Arc::new(AtomicU64::new(0)),
            observed_handshake_kind: Arc::new(Mutex::new(None)),
        }));
        assert!(
            tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(cfg, server_addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            .unwrap()
            .is_err()
        );
    }

    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .unwrap()
        .unwrap();

    // 4. Reverse direction: AES-128-only server, classical-KX-only server, h2-only server, and
    //    server leaf smuggling an enrolment token are all rejected by Shaman QUIC client.
    let token = InviteToken::from_bytes([0xEF; InviteToken::LEN]);
    let bad_server_configs: Vec<Arc<RustlsServerConfig>> = vec![
        // 4a. AES-128-only server
        {
            let mut p = (*pq_pairing_provider()).clone();
            p.cipher_suites = vec![rustls_ring::cipher_suite::TLS13_AES_128_GCM_SHA256];
            let mut s = RustlsServerConfig::builder_with_provider(Arc::new(p))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
                .with_cert_resolver(Arc::new(SingleCertAndKey::from(
                    shaman_pairing::pq::tls::certified_server_leaf(&server_signer),
                )));
            s.session_storage = Arc::new(NoServerSessionStorage {});
            s.send_tls13_tickets = 0;
            s.max_early_data_size = 0;
            s.alpn_protocols = vec![H3_ALPN.to_vec()];
            Arc::new(s)
        },
        // 4b. Classical-KX-only server
        {
            let mut p = (*pq_pairing_provider()).clone();
            p.kx_groups = vec![rustls_ring::kx_group::X25519];
            let mut s = RustlsServerConfig::builder_with_provider(Arc::new(p))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
                .with_cert_resolver(Arc::new(SingleCertAndKey::from(
                    shaman_pairing::pq::tls::certified_server_leaf(&server_signer),
                )));
            s.session_storage = Arc::new(NoServerSessionStorage {});
            s.send_tls13_tickets = 0;
            s.max_early_data_size = 0;
            s.alpn_protocols = vec![H3_ALPN.to_vec()];
            Arc::new(s)
        },
        // 4c. `h2`-only ALPN server
        {
            let mut s = RustlsServerConfig::builder_with_provider(pq_pairing_provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
                .with_cert_resolver(Arc::new(SingleCertAndKey::from(
                    shaman_pairing::pq::tls::certified_server_leaf(&server_signer),
                )));
            s.session_storage = Arc::new(NoServerSessionStorage {});
            s.send_tls13_tickets = 0;
            s.max_early_data_size = 0;
            s.alpn_protocols = vec![b"h2".to_vec()];
            Arc::new(s)
        },
        // 4d. Server leaf smuggling an enrolment token (client leaf used as server leaf)
        {
            let smuggled_leaf = build_client_leaf(server_signer.identity(), Some(&token));
            let certified = certified_custom_leaf(smuggled_leaf, &server_signer);
            let resolver: Arc<dyn ResolvesServerCert> = Arc::new(SingleCertAndKey::from(certified));
            let mut s = RustlsServerConfig::builder_with_provider(pq_pairing_provider())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_client_cert_verifier(Arc::new(PqClientVerifier::new(Arc::new(AllowAll))))
                .with_cert_resolver(resolver);
            s.session_storage = Arc::new(NoServerSessionStorage {});
            s.send_tls13_tickets = 0;
            s.max_early_data_size = 0;
            s.alpn_protocols = vec![H3_ALPN.to_vec()];
            Arc::new(s)
        },
    ];

    for bad_srv in bad_server_configs {
        let ep = noq::Endpoint::server(
            noq::ServerConfig::with_crypto(Arc::new(RawTestServerConfig {
                inner: bad_srv,
                initial,
            })),
            loopback_v4(),
        )
        .unwrap();
        let addr = ep.local_addr().unwrap();
        let task = tokio::spawn(async move {
            if let Some(incoming) = ep.accept().await {
                let _ = incoming.await;
            }
        });

        let factory = QuicPinnedClient::new(
            server_signer.fingerprint(),
            &client_signer,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let (cfg, _verifier) = factory.for_attempt().unwrap().into_noq_client_config();
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(cfg, addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            .unwrap()
            .is_err(),
            "Shaman QUIC client must reject downgraded or token-smuggling server"
        );
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }

    // 5. Classical-signature-only peer is rejected by pq_pairing_provider.
    let mut classical_sig_provider: CryptoProvider = shaman_tls::testing::ring_provider();
    classical_sig_provider.cipher_suites = pq_pairing_provider().cipher_suites.clone();
    classical_sig_provider.kx_groups = pq_pairing_provider().kx_groups.clone();
    let cert = rcgen::generate_simple_self_signed(vec![SERVING_IDENTITY_NAME.to_owned()]).unwrap();
    let cert_der = rustls::pki_types::CertificateDer::from(cert.cert.der().to_vec());
    let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()),
    );
    let mut classical_sig_srv =
        RustlsServerConfig::builder_with_provider(Arc::new(classical_sig_provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
    classical_sig_srv.alpn_protocols = vec![H3_ALPN.to_vec()];
    let ep = noq::Endpoint::server(
        noq::ServerConfig::with_crypto(Arc::new(RawTestServerConfig {
            inner: Arc::new(classical_sig_srv),
            initial,
        })),
        loopback_v4(),
    )
    .unwrap();
    let addr = ep.local_addr().unwrap();
    let task = tokio::spawn(async move {
        if let Some(incoming) = ep.accept().await {
            let _ = incoming.await;
        }
    });
    let factory = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_signer,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let (cfg, _verifier) = factory.for_attempt().unwrap().into_noq_client_config();
    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
    assert!(
        tokio::time::timeout(
            Duration::from_secs(5),
            client_ep
                .connect_with(cfg, addr, SERVING_IDENTITY_NAME)
                .unwrap(),
        )
        .await
        .unwrap()
        .is_err(),
        "Shaman QUIC client must reject classical-signature server"
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_attempt_verifier_isolation_and_per_connection_facts_without_shared_verifier_or_wsl() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [60; 32]);
    let client_a = deterministic_signer(IdentityKind::HardwareMlDsa65, [61; 32]);
    let client_b = deterministic_signer(IdentityKind::HybridMlDsa65EcdsaP256Sha512, [62; 32]);
    let client_ineligible = deterministic_signer(IdentityKind::SoftwareMlDsa87, [63; 32]);
    let token_b = InviteToken::from_bytes([0x77; InviteToken::LEN]);

    // Verify per-attempt client verifier isolation.
    let factory_a = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_a,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let attempt1 = factory_a.for_attempt().unwrap();
    let attempt2 = factory_a.for_attempt().unwrap();
    assert!(
        !Arc::ptr_eq(&attempt1.verifier, &attempt2.verifier),
        "each dial attempt must receive a fresh unshared verifier"
    );

    #[derive(Debug)]
    struct DenyOne(shaman_identity::Fingerprint);
    impl ClientEligibility for DenyOne {
        fn is_eligible(
            &self,
            identity: &CanonicalIdentity,
            _enrollment_token: Option<&InviteToken>,
        ) -> bool {
            identity.fingerprint() != self.0
        }
    }

    let server_tls = QuicTlsServerConfig::new(
        &server_signer,
        Arc::new(DenyOne(client_ineligible.fingerprint())),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let shared_server_verifier = server_tls.verifier().clone();
    let server_ep =
        noq::Endpoint::server(server_tls.into_noq_server_config(), loopback_v4()).unwrap();
    let server_addr = server_ep.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let conn_a = server_ep.accept().await.unwrap().await.unwrap();
        let conn_b = server_ep.accept().await.unwrap().await.unwrap();
        // Ineligible client C arrives and mutates shared_server_verifier.last_failure().
        let incoming_c = server_ep.accept().await.unwrap();
        assert!(incoming_c.await.is_err());

        // Extracting facts from conn_a and conn_b AFTER client C failed must remain
        // completely unaffected and reflect each connection's own completed handshake.
        let facts_a = extract_completed_peer_facts(&conn_a).unwrap();
        let facts_b = extract_completed_peer_facts(&conn_b).unwrap();

        conn_a.close(0u32.into(), b"done");
        conn_b.close(0u32.into(), b"done");
        (facts_a, facts_b)
    });

    let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();

    let (cfg_a, _) = attempt1.into_noq_client_config();
    let conn_a = client_ep
        .connect_with(cfg_a, server_addr, SERVING_IDENTITY_NAME)
        .unwrap()
        .await
        .unwrap();

    let factory_b = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_b,
        Some(&token_b),
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let (cfg_b, _) = factory_b.for_attempt().unwrap().into_noq_client_config();
    let conn_b = client_ep
        .connect_with(cfg_b, server_addr, SERVING_IDENTITY_NAME)
        .unwrap()
        .await
        .unwrap();

    // Dial ineligible client C.
    let factory_c = QuicPinnedClient::new(
        server_signer.fingerprint(),
        &client_ineligible,
        None,
        QuicCipherSuitePolicy::Standard,
    )
    .unwrap();
    let (cfg_c, _) = factory_c.for_attempt().unwrap().into_noq_client_config();
    if let Ok(Ok(conn_c)) = tokio::time::timeout(
        Duration::from_secs(5),
        client_ep
            .connect_with(cfg_c, server_addr, SERVING_IDENTITY_NAME)
            .unwrap(),
    )
    .await
    {
        let _ = tokio::time::timeout(Duration::from_secs(3), conn_c.closed()).await;
    }

    let (facts_a, facts_b) = tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .unwrap()
        .unwrap();

    // Shared server verifier saw NotEligible (and skipped signature verification for C).
    assert_eq!(
        shared_server_verifier.last_failure(),
        Some(PeerAuthFailure::NotEligible)
    );
    assert_eq!(shared_server_verifier.signature_verifications(), 2);

    // Per-connection facts for A and B are immutable, distinct, and never assert WSL.
    assert_eq!(facts_a.fingerprint(), client_a.fingerprint());
    assert_eq!(facts_a.enrollment_token(), None);
    assert_eq!(facts_a.facts().peer_role(), LeafRole::Client);
    assert!(!facts_a.arrived_via_wsl());

    assert_eq!(facts_b.fingerprint(), client_b.fingerprint());
    assert_eq!(facts_b.enrollment_token(), Some(&token_b));
    assert_eq!(facts_b.facts().peer_role(), LeafRole::Client);
    assert!(!facts_b.arrived_via_wsl());

    // Debug output redacts the enrolment token.
    let debug_b = format!("{facts_b:?}");
    assert!(
        !debug_b.contains(token_b.enrollment_common_name().as_str()),
        "Debug formatting must redact raw enrolment token"
    );

    // Client-side fact extraction re-checks the whole 32-byte server pin.
    let srv_facts = extract_completed_server_facts(&conn_a, &server_signer.fingerprint()).unwrap();
    assert_eq!(srv_facts.fingerprint(), server_signer.fingerprint());
    assert!(!srv_facts.arrived_via_wsl());
    let wrong_pin = client_a.fingerprint();
    assert_eq!(
        extract_completed_server_facts(&conn_a, &wrong_pin),
        Err(QuicConnectionAuthError::WrongServerPin {
            expected: wrong_pin,
            actual: server_signer.fingerprint(),
        })
    );

    let _ = conn_b;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_anonymous_client_and_chained_server_leaf_over_quic() {
    let server_signer = deterministic_signer(IdentityKind::HardwareMlDsa87, [70; 32]);
    let client_signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [71; 32]);
    let initial = quic_v1_initial_suite();

    // 1. Anonymous client (no client certificate) is rejected by mandatory client auth.
    {
        let server_tls = QuicTlsServerConfig::new(
            &server_signer,
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let server_verifier = server_tls.verifier().clone();
        let server_ep =
            noq::Endpoint::server(server_tls.into_noq_server_config(), loopback_v4()).unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let incoming = server_ep.accept().await.unwrap();
            assert!(
                incoming.await.is_err(),
                "server must reject anonymous client without a leaf"
            );
        });

        let mut anon_tls = RustlsClientConfig::builder_with_provider(pq_pairing_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PqPinnedServerVerifier::new(
                server_signer.fingerprint(),
            )))
            .with_no_client_auth();
        anon_tls.enable_sni = false;
        anon_tls.alpn_protocols = vec![H3_ALPN.to_vec()];
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        let cfg = noq::ClientConfig::new(Arc::new(RawTestClientConfig {
            inner: Arc::new(anon_tls),
            initial,
            observed_tickets: Arc::new(AtomicU64::new(0)),
            observed_handshake_kind: Arc::new(Mutex::new(None)),
        }));
        if let Ok(Ok(conn)) = tokio::time::timeout(
            Duration::from_secs(5),
            client_ep
                .connect_with(cfg, server_addr, SERVING_IDENTITY_NAME)
                .unwrap(),
        )
        .await
        {
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        }
        tokio::time::timeout(Duration::from_secs(5), server_task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(server_verifier.signature_verifications(), 0);
    }

    // 2. Server presenting a certificate chain (2 leaves) is rejected before client signing.
    {
        let leaf = shaman_pairing::pq::leaf::build_server_leaf(server_signer.identity());
        let base_certified = shaman_pairing::pq::tls::certified_server_leaf(&server_signer);
        let chained = Arc::new(CertifiedKey::new(
            vec![leaf.clone(), leaf],
            base_certified.key.clone(),
        ));
        let server_cfg = QuicTlsServerConfig::with_resolver(
            Arc::new(SingleCertAndKey::from(chained)),
            Arc::new(AllowAll),
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap()
        .into_noq_server_config();
        let server_ep = noq::Endpoint::server(server_cfg, loopback_v4()).unwrap();
        let server_addr = server_ep.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            if let Some(incoming) = server_ep.accept().await {
                assert!(incoming.await.is_err());
            }
        });

        let (counted_client, sign_calls) = counting_signer(client_signer);
        let factory = QuicPinnedClient::new(
            server_signer.fingerprint(),
            &counted_client,
            None,
            QuicCipherSuitePolicy::Standard,
        )
        .unwrap();
        let (cfg, verifier) = factory.for_attempt().unwrap().into_noq_client_config();
        let client_ep = noq::Endpoint::client(loopback_v4()).unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_secs(5),
                client_ep
                    .connect_with(cfg, server_addr, SERVING_IDENTITY_NAME)
                    .unwrap(),
            )
            .await
            .unwrap()
            .is_err(),
            "client must reject chained server leaf"
        );
        assert!(matches!(
            verifier.last_failure(),
            Some(PeerAuthFailure::Damaged(_))
        ));
        assert_eq!(sign_calls.load(Ordering::Acquire), 0);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }
}
