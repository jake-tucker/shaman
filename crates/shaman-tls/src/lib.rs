//! Shaman's `rustls` crypto provider: `ring` paired with hybrid post-quantum
//! `X25519MLKEM768` key exchange (`libcrux-ml-kem` + `ring` X25519) and
//! 256-bit AEAD cipher suites alone.

use std::sync::Arc;

use rustls::{
    Error, SignatureScheme, SupportedCipherSuite,
    crypto::{
        CryptoProvider, KeyProvider, SecureRandom, SupportedKxGroup, WebPkiSupportedAlgorithms,
        ring,
    },
    pki_types::PrivateKeyDer,
    sign::SigningKey,
};
use webpki::ring as webpki_algs;
use zeroize::Zeroizing;

mod kx;
mod pq_sig;

use kx::{X25519MLKEM768, X25519MLKEM768_STRICT};
pub use pq_sig::{PQ_SIGNATURE_SCHEMES, SHAMAN_COMPOSITE_TLS_SCHEME, rustls_signature_scheme};

/// Signature verification algorithms backed by `ring`, explicitly assembled so
/// `shaman-tls` does not call the deprecated `rustls::crypto::ring::default_provider()`.
const RING_SIG_ALGS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
    all: &[
        webpki_algs::ECDSA_P256_SHA256,
        webpki_algs::ECDSA_P256_SHA384,
        webpki_algs::ECDSA_P384_SHA256,
        webpki_algs::ECDSA_P384_SHA384,
        webpki_algs::ED25519,
        webpki_algs::RSA_PSS_2048_8192_SHA256_LEGACY_KEY,
        webpki_algs::RSA_PSS_2048_8192_SHA384_LEGACY_KEY,
        webpki_algs::RSA_PSS_2048_8192_SHA512_LEGACY_KEY,
        webpki_algs::RSA_PKCS1_2048_8192_SHA256,
        webpki_algs::RSA_PKCS1_2048_8192_SHA384,
        webpki_algs::RSA_PKCS1_2048_8192_SHA512,
        webpki_algs::RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS,
        webpki_algs::RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS,
        webpki_algs::RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS,
    ],
    mapping: &[
        (
            SignatureScheme::ECDSA_NISTP384_SHA384,
            &[
                webpki_algs::ECDSA_P384_SHA384,
                webpki_algs::ECDSA_P256_SHA384,
            ],
        ),
        (
            SignatureScheme::ECDSA_NISTP256_SHA256,
            &[
                webpki_algs::ECDSA_P256_SHA256,
                webpki_algs::ECDSA_P384_SHA256,
            ],
        ),
        (SignatureScheme::ED25519, &[webpki_algs::ED25519]),
        (
            SignatureScheme::RSA_PSS_SHA512,
            &[webpki_algs::RSA_PSS_2048_8192_SHA512_LEGACY_KEY],
        ),
        (
            SignatureScheme::RSA_PSS_SHA384,
            &[webpki_algs::RSA_PSS_2048_8192_SHA384_LEGACY_KEY],
        ),
        (
            SignatureScheme::RSA_PSS_SHA256,
            &[webpki_algs::RSA_PSS_2048_8192_SHA256_LEGACY_KEY],
        ),
        (
            SignatureScheme::RSA_PKCS1_SHA512,
            &[webpki_algs::RSA_PKCS1_2048_8192_SHA512],
        ),
        (
            SignatureScheme::RSA_PKCS1_SHA384,
            &[webpki_algs::RSA_PKCS1_2048_8192_SHA384],
        ),
        (
            SignatureScheme::RSA_PKCS1_SHA256,
            &[webpki_algs::RSA_PKCS1_2048_8192_SHA256],
        ),
    ],
};

#[derive(Debug)]
struct RingBackend;

impl SecureRandom for RingBackend {
    fn fill(&self, buf: &mut [u8]) -> Result<(), rustls::crypto::GetRandomFailed> {
        use ::ring::rand::SecureRandom as _;

        ::ring::rand::SystemRandom::new()
            .fill(buf)
            .map_err(|_| rustls::crypto::GetRandomFailed)
    }
}

impl KeyProvider for RingBackend {
    fn load_private_key(
        &self,
        key_der: PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn SigningKey>, Error> {
        ring::sign::any_supported_type(&Zeroizing::new(key_der))
    }
}

/// Key exchange groups shared by every Shaman TLS configuration: hybrid
/// post-quantum `X25519MLKEM768` first, followed by classical groups with
/// `X25519` first so `ActiveX25519MlKem768::hybrid_component()` reuses the
/// X25519 share without an extra classical key generation on the initial
/// `ClientHello`.
const KX_GROUPS: &[&dyn SupportedKxGroup] = &[
    X25519MLKEM768,
    ring::kx_group::X25519,
    ring::kx_group::SECP256R1,
    ring::kx_group::SECP384R1,
];

/// Key exchange group for post-quantum-only connections: `X25519MLKEM768`
/// alone, with no classical fallback or classical key-share component
/// (ADR-0115, ADR-0117).
const PQ_ONLY_KX_GROUPS: &[&dyn SupportedKxGroup] = &[X25519MLKEM768_STRICT];

/// 256-bit TLS 1.3 AEAD cipher suites alone, dropping AES-128-GCM.
const TLS13_CIPHER_SUITES: &[SupportedCipherSuite] = &[
    ring::cipher_suite::TLS13_AES_256_GCM_SHA384,
    ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
];

/// 256-bit TLS 1.3 and TLS 1.2 ECDHE AEAD cipher suites alone, dropping all
/// 128-bit suites.
const HTTPS_CIPHER_SUITES: &[SupportedCipherSuite] = &[
    ring::cipher_suite::TLS13_AES_256_GCM_SHA384,
    ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
    ring::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
    ring::cipher_suite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256,
    ring::cipher_suite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
    ring::cipher_suite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
];

/// A `rustls` crypto provider for TLS 1.3-only connections (such as pairing
/// mTLS): prefers hybrid `X25519MLKEM768` with classical fallbacks, and offers
/// only 256-bit TLS 1.3 AEAD cipher suites.
pub fn tls13_provider() -> Arc<CryptoProvider> {
    provider_with_suites(TLS13_CIPHER_SUITES)
}

/// A `rustls` crypto provider for HTTPS connections that allow TLS 1.3 and
/// TLS 1.2 (such as relays and outbound HTTPS): prefers hybrid `X25519MLKEM768`
/// on TLS 1.3 with classical fallbacks, and offers only 256-bit AEAD cipher
/// suites.
pub fn https_provider() -> Arc<CryptoProvider> {
    provider_with_suites(HTTPS_CIPHER_SUITES)
}

/// Staged post-quantum-only `rustls` crypto provider for Shaman pairing mTLS
/// (ADR-0115, ADR-0117):
/// - TLS 1.3 256-bit AEAD cipher suites only (`AES_256_GCM_SHA384`,
///   `CHACHA20_POLY1305_SHA256`)
/// - `X25519MLKEM768` key exchange only (no classical fallback or retry)
/// - Post-quantum signature verification schemes only (`0x0906`, `0x0905`,
///   `0xFE45`; no standalone P-256, P-384, RSA, or Ed25519)
pub fn pq_pairing_provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        cipher_suites: TLS13_CIPHER_SUITES.to_vec(),
        kx_groups: PQ_ONLY_KX_GROUPS.to_vec(),
        signature_verification_algorithms: pq_sig::PQ_SIG_ALGS,
        secure_random: &RingBackend,
        key_provider: &RingBackend,
    })
}

/// Staged post-quantum-only `rustls` crypto provider for outer HTTPS to Relays
/// (ADR-0115, ADR-0117):
/// - TLS 1.3 256-bit AEAD cipher suites only
/// - `X25519MLKEM768` key exchange only (no classical fallback or retry)
/// - Public web PKI signature verification algorithms preserved via `ring`
pub fn pq_relay_https_provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        cipher_suites: TLS13_CIPHER_SUITES.to_vec(),
        kx_groups: PQ_ONLY_KX_GROUPS.to_vec(),
        signature_verification_algorithms: RING_SIG_ALGS,
        secure_random: &RingBackend,
        key_provider: &RingBackend,
    })
}

fn provider_with_suites(cipher_suites: &[SupportedCipherSuite]) -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        cipher_suites: cipher_suites.to_vec(),
        kx_groups: KX_GROUPS.to_vec(),
        signature_verification_algorithms: RING_SIG_ALGS,
        secure_random: &RingBackend,
        key_provider: &RingBackend,
    })
}

/// Test-only classical `ring` providers for verifying fallback and cipher-suite
/// rejection without calling the deprecated `rustls::crypto::ring::default_provider()`.
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use super::*;

    /// Explicitly constructed classical `ring` `CryptoProvider` with all ring
    /// cipher suites and classical key exchange groups.
    pub fn ring_provider() -> CryptoProvider {
        CryptoProvider {
            cipher_suites: ring::ALL_CIPHER_SUITES.to_vec(),
            kx_groups: ring::ALL_KX_GROUPS.to_vec(),
            signature_verification_algorithms: RING_SIG_ALGS,
            secure_random: &RingBackend,
            key_provider: &RingBackend,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::Arc;

    use rcgen::generate_simple_self_signed;
    use rustls::{
        CipherSuite, ClientConfig, ClientConnection, NamedGroup, RootCertStore, ServerConfig,
        ServerConnection,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
    };

    use super::*;

    struct TestCert {
        cert: CertificateDer<'static>,
        key: PrivateKeyDer<'static>,
    }

    fn make_cert() -> TestCert {
        let certified = generate_simple_self_signed(vec!["shaman.test".to_owned()]).unwrap();
        let cert = CertificateDer::from(certified.cert.der().to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));
        TestCert { cert, key }
    }

    fn client_config(
        provider: Arc<CryptoProvider>,
        versions: &[&'static rustls::SupportedProtocolVersion],
        cert: &CertificateDer<'static>,
    ) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }

    fn server_config(
        provider: Arc<CryptoProvider>,
        versions: &[&'static rustls::SupportedProtocolVersion],
        cert: &TestCert,
    ) -> Arc<ServerConfig> {
        Arc::new(
            ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.cert.clone()], cert.key.clone_key())
                .unwrap(),
        )
    }

    struct HandshakeOutcome {
        client: ClientConnection,
        server: ServerConnection,
        server_flights: usize,
    }

    fn handshake(
        client_cfg: Arc<ClientConfig>,
        server_cfg: Arc<ServerConfig>,
    ) -> Result<HandshakeOutcome, rustls::Error> {
        let mut client =
            ClientConnection::new(client_cfg, ServerName::try_from("shaman.test").unwrap())?;
        let mut server = ServerConnection::new(server_cfg)?;

        let mut c2s = Vec::new();
        let mut s2c = Vec::new();
        let mut server_flights = 0;
        while client.is_handshaking() || server.is_handshaking() {
            client.write_tls(&mut c2s).unwrap();
            if !c2s.is_empty() {
                let mut cursor = std::io::Cursor::new(std::mem::take(&mut c2s));
                while cursor.position() < cursor.get_ref().len() as u64 {
                    server.read_tls(&mut cursor).unwrap();
                    server.process_new_packets()?;
                }
            }

            server.write_tls(&mut s2c).unwrap();
            if !s2c.is_empty() {
                if client.is_handshaking() {
                    server_flights += 1;
                }
                let mut cursor = std::io::Cursor::new(std::mem::take(&mut s2c));
                while cursor.position() < cursor.get_ref().len() as u64 {
                    client.read_tls(&mut cursor).unwrap();
                    client.process_new_packets()?;
                }
            }
        }

        // Verify bidirectional application data flows over the negotiated session.
        client.writer().write_all(b"ping").unwrap();
        client.write_tls(&mut c2s).unwrap();
        server.read_tls(&mut std::io::Cursor::new(c2s)).unwrap();
        server.process_new_packets()?;
        let mut buf = [0u8; 4];
        server.reader().read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");

        Ok(HandshakeOutcome {
            client,
            server,
            server_flights,
        })
    }

    fn provider_with_only_suite(suite: SupportedCipherSuite) -> Arc<CryptoProvider> {
        let mut provider = testing::ring_provider();
        provider.cipher_suites = vec![suite];
        Arc::new(provider)
    }

    #[test]
    fn tls13_peers_negotiate_x25519_mlkem768_and_aes256_gcm() {
        let cert = make_cert();
        let client_cfg = client_config(tls13_provider(), &[&rustls::version::TLS13], &cert.cert);
        let server_cfg = server_config(tls13_provider(), &[&rustls::version::TLS13], &cert);

        let outcome = handshake(client_cfg, server_cfg).unwrap();

        assert_eq!(outcome.server_flights, 1);
        assert_eq!(
            outcome
                .client
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            outcome
                .server
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            outcome.client.negotiated_cipher_suite().unwrap().suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
    }

    #[test]
    fn https_peers_negotiate_x25519_mlkem768_on_tls13() {
        let cert = make_cert();
        let versions = rustls::ALL_VERSIONS;
        let client_cfg = client_config(https_provider(), versions, &cert.cert);
        let server_cfg = server_config(https_provider(), versions, &cert);

        let outcome = handshake(client_cfg, server_cfg).unwrap();

        assert_eq!(outcome.server_flights, 1);
        assert_eq!(
            outcome
                .client
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            outcome.client.negotiated_cipher_suite().unwrap().suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
    }

    #[test]
    fn pq_client_falls_back_to_x25519_against_classical_server_without_hello_retry() {
        let cert = make_cert();
        let client_cfg = client_config(tls13_provider(), &[&rustls::version::TLS13], &cert.cert);
        // A classical server preferring X25519 (without P-384, which rustls 0.23.49
        // ranks above X25519) accepts the X25519 share already sent via
        // `ActiveX25519MlKem768::hybrid_component()` in one round-trip.
        let mut classical_provider = testing::ring_provider();
        classical_provider.kx_groups = vec![ring::kx_group::X25519, ring::kx_group::SECP256R1];
        let classical_server = server_config(
            Arc::new(classical_provider),
            &[&rustls::version::TLS13],
            &cert,
        );

        let outcome = handshake(client_cfg, classical_server).unwrap();

        assert_eq!(
            outcome.server_flights, 1,
            "hybrid_component should avoid a HelloRetryRequest round-trip"
        );
        assert_eq!(
            outcome
                .client
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::X25519
        );
        assert_eq!(
            outcome.client.negotiated_cipher_suite().unwrap().suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
    }

    #[test]
    fn classical_client_connects_to_pq_server_falling_back_to_classical() {
        let cert = make_cert();
        let classical_client = client_config(
            Arc::new(testing::ring_provider()),
            &[&rustls::version::TLS13],
            &cert.cert,
        );
        let server_cfg = server_config(tls13_provider(), &[&rustls::version::TLS13], &cert);

        let outcome = handshake(classical_client, server_cfg).unwrap();

        assert_eq!(
            outcome
                .server
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::secp384r1
        );
        assert_eq!(
            outcome.server.negotiated_cipher_suite().unwrap().suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
        );
    }

    #[test]
    fn rejects_aes128_gcm_on_tls13_in_both_providers() {
        let cert = make_cert();
        let aes128_only = provider_with_only_suite(ring::cipher_suite::TLS13_AES_128_GCM_SHA256);

        for provider in [tls13_provider(), https_provider()] {
            let client_aes128 =
                client_config(aes128_only.clone(), &[&rustls::version::TLS13], &cert.cert);
            let server_shaman = server_config(provider.clone(), &[&rustls::version::TLS13], &cert);
            assert!(
                handshake(client_aes128, server_shaman).is_err(),
                "server must reject AES-128-GCM-only TLS 1.3 client"
            );

            let client_shaman = client_config(provider, &[&rustls::version::TLS13], &cert.cert);
            let server_aes128 =
                server_config(aes128_only.clone(), &[&rustls::version::TLS13], &cert);
            assert!(
                handshake(client_shaman, server_aes128).is_err(),
                "client must reject AES-128-GCM-only TLS 1.3 server"
            );
        }
    }

    #[test]
    fn accepts_chacha20_poly1305_on_tls13() {
        let cert = make_cert();
        let chacha_only =
            provider_with_only_suite(ring::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256);

        for provider in [tls13_provider(), https_provider()] {
            let client_cfg = client_config(provider, &[&rustls::version::TLS13], &cert.cert);
            let server_cfg = server_config(chacha_only.clone(), &[&rustls::version::TLS13], &cert);
            let outcome = handshake(client_cfg, server_cfg).unwrap();
            assert_eq!(
                outcome.client.negotiated_cipher_suite().unwrap().suite(),
                CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
            );
        }
    }

    #[test]
    fn https_provider_allows_tls12_256bit_and_rejects_tls12_128bit() {
        let cert = make_cert();
        let tls12_128 =
            provider_with_only_suite(ring::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256);
        let tls12_256 =
            provider_with_only_suite(ring::cipher_suite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384);

        let client_shaman = client_config(https_provider(), rustls::ALL_VERSIONS, &cert.cert);
        let server_128 = server_config(tls12_128, &[&rustls::version::TLS12], &cert);
        assert!(
            handshake(client_shaman, server_128).is_err(),
            "https provider must reject 128-bit TLS 1.2 cipher suites"
        );

        let client_shaman = client_config(https_provider(), rustls::ALL_VERSIONS, &cert.cert);
        let server_256 = server_config(tls12_256, &[&rustls::version::TLS12], &cert);
        let outcome = handshake(client_shaman, server_256).unwrap();
        assert_eq!(
            outcome.client.negotiated_cipher_suite().unwrap().suite(),
            CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
        );
        assert_eq!(
            outcome
                .client
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::secp384r1,
            "X25519MLKEM768 must never be selected for TLS 1.2"
        );
    }

    #[test]
    fn tls13_provider_contains_no_tls12_cipher_suites() {
        assert!(
            ClientConfig::builder_with_provider(tls13_provider())
                .with_protocol_versions(&[&rustls::version::TLS12])
                .is_err()
        );
    }

    #[test]
    fn x25519_mlkem768_wire_format_matches_independent_mlkem768_and_x25519() {
        use ::ring::{
            agreement,
            rand::{SecureRandom, SystemRandom},
        };
        use libcrux_ml_kem::mlkem768::{self, MlKem768Ciphertext, MlKem768PublicKey};

        let rng = SystemRandom::new();

        // Direction 1: our client (`start` + `complete`) against an independent server.
        let client_kx = X25519MLKEM768.start().unwrap();
        assert_eq!(client_kx.group(), NamedGroup::X25519MLKEM768);
        assert_eq!(client_kx.pub_key().len(), 1184 + 32);
        let (hybrid_group, hybrid_pk) = client_kx.hybrid_component().unwrap();
        assert_eq!(hybrid_group, NamedGroup::X25519);
        assert_eq!(hybrid_pk, &client_kx.pub_key()[1184..]);

        let (ek_bytes, client_x25519_pk) = client_kx.pub_key().split_at(1184);
        let ek = MlKem768PublicKey::try_from(ek_bytes).unwrap();
        assert!(mlkem768::validate_public_key(&ek));

        let mut encaps_rand = [0u8; 32];
        rng.fill(&mut encaps_rand).unwrap();
        let (ct, expected_pq_ss) = mlkem768::encapsulate(&ek, encaps_rand);

        let server_x25519_sk =
            agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
        let server_x25519_pk = server_x25519_sk.compute_public_key().unwrap();
        let expected_cl_ss = agreement::agree_ephemeral(
            server_x25519_sk,
            &agreement::UnparsedPublicKey::new(&agreement::X25519, client_x25519_pk),
            |bytes| bytes.to_vec(),
        )
        .unwrap();

        let mut server_share = Vec::with_capacity(1088 + 32);
        server_share.extend_from_slice(ct.as_slice());
        server_share.extend_from_slice(server_x25519_pk.as_ref());

        let client_secret = client_kx.complete(&server_share).unwrap();
        let expected_secret = [expected_pq_ss.as_slice(), expected_cl_ss.as_slice()].concat();
        assert_eq!(client_secret.secret_bytes(), expected_secret.as_slice());

        // Direction 2: an independent client against our server (`start_and_complete`).
        let mut keygen_seed = [0u8; 64];
        rng.fill(&mut keygen_seed).unwrap();
        let kp = mlkem768::generate_key_pair(keygen_seed);
        let indep_x25519_sk =
            agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng).unwrap();
        let indep_x25519_pk = indep_x25519_sk.compute_public_key().unwrap();

        let mut client_share = Vec::with_capacity(1184 + 32);
        client_share.extend_from_slice(kp.pk());
        client_share.extend_from_slice(indep_x25519_pk.as_ref());

        let completed = X25519MLKEM768.start_and_complete(&client_share).unwrap();
        assert_eq!(completed.group, NamedGroup::X25519MLKEM768);
        assert_eq!(completed.pub_key.len(), 1088 + 32);

        let (ct_bytes, srv_x25519_pk) = completed.pub_key.split_at(1088);
        let pq_ss = mlkem768::decapsulate(
            kp.private_key(),
            &MlKem768Ciphertext::try_from(ct_bytes).unwrap(),
        );
        let cl_ss = agreement::agree_ephemeral(
            indep_x25519_sk,
            &agreement::UnparsedPublicKey::new(&agreement::X25519, srv_x25519_pk),
            |bytes| bytes.to_vec(),
        )
        .unwrap();
        let expected_server_secret = [pq_ss.as_slice(), cl_ss.as_slice()].concat();
        assert_eq!(
            completed.secret.secret_bytes(),
            expected_server_secret.as_slice()
        );
    }

    #[test]
    fn x25519_mlkem768_rejects_malformed_and_invalid_key_shares() {
        let valid_client = X25519MLKEM768.start().unwrap();
        let valid_client_share = valid_client.pub_key().to_vec();
        let valid_server = X25519MLKEM768
            .start_and_complete(&valid_client_share)
            .unwrap();

        // Client share length checks.
        for bad_len in [0, 32, 1184, 1215, 1217] {
            let err = X25519MLKEM768
                .start_and_complete(&vec![0u8; bad_len])
                .err()
                .expect("invalid client share length must fail");
            assert_eq!(
                err,
                rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare)
            );
        }

        // Non-canonical ML-KEM-768 encapsulation key (12-bit coefficients = 4095 >= q = 3329).
        let mut unreduced_ek = valid_client_share.clone();
        unreduced_ek[..1184].fill(0xFF);
        assert_eq!(
            X25519MLKEM768
                .start_and_complete(&unreduced_ek)
                .err()
                .expect("unreduced encapsulation key must fail"),
            rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare)
        );

        // Low-order (all-zero) X25519 client share.
        let mut zero_x25519 = valid_client_share.clone();
        zero_x25519[1184..].fill(0);
        assert!(X25519MLKEM768.start_and_complete(&zero_x25519).is_err());

        // Server share length checks.
        for bad_len in [0, 32, 1088, 1119, 1121] {
            let kx = X25519MLKEM768.start().unwrap();
            assert_eq!(
                kx.complete(&vec![0u8; bad_len])
                    .err()
                    .expect("invalid server share length must fail"),
                rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::InvalidKeyShare)
            );
        }

        // Low-order (all-zero) X25519 server share.
        let mut zero_server_x25519 = valid_server.pub_key.clone();
        zero_server_x25519[1088..].fill(0);
        assert!(
            X25519MLKEM768
                .start()
                .unwrap()
                .complete(&zero_server_x25519)
                .is_err()
        );

        // Tampered ML-KEM ciphertext yields a different shared secret (implicit rejection).
        let mut tampered_ct = valid_server.pub_key.clone();
        tampered_ct[0] ^= 0x01;
        let client_secret = valid_client.complete(&tampered_ct).unwrap();
        assert_ne!(
            client_secret.secret_bytes(),
            valid_server.secret.secret_bytes()
        );

        // Protocol version gating.
        assert!(X25519MLKEM768.usable_for_version(rustls::ProtocolVersion::TLSv1_3));
        assert!(!X25519MLKEM768.usable_for_version(rustls::ProtocolVersion::TLSv1_2));
    }

    #[test]
    fn strict_x25519_mlkem768_exposes_no_classical_hybrid_component() {
        let active = X25519MLKEM768_STRICT.start().unwrap();
        assert_eq!(active.group(), NamedGroup::X25519MLKEM768);
        assert!(
            active.hybrid_component().is_none(),
            "strict KEM-only key exchange must not send a classical fallback key share"
        );
        assert!(active.complete_hybrid_component(&[0u8; 32]).is_err());
    }

    #[test]
    fn pq_pairing_provider_offers_only_kem_256bit_tls13_and_pq_schemes() {
        let provider = pq_pairing_provider();
        assert_eq!(provider.kx_groups.len(), 1);
        assert_eq!(provider.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
        assert_eq!(provider.cipher_suites.len(), 2);
        assert_eq!(
            provider
                .signature_verification_algorithms
                .supported_schemes(),
            PQ_SIGNATURE_SCHEMES.to_vec()
        );
        // No TLS 1.2 support.
        assert!(
            ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS12])
                .is_err()
        );
    }

    #[test]
    fn pq_relay_https_provider_requires_x25519_mlkem768_with_no_classical_fallback() {
        let cert = make_cert();

        // Both ends on pq_relay_https_provider succeed with X25519MLKEM768.
        let pq_client = client_config(
            pq_relay_https_provider(),
            &[&rustls::version::TLS13],
            &cert.cert,
        );
        let pq_server = server_config(pq_relay_https_provider(), &[&rustls::version::TLS13], &cert);
        let outcome = handshake(pq_client, pq_server).unwrap();
        assert_eq!(outcome.server_flights, 1);
        assert_eq!(
            outcome
                .client
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            outcome
                .server
                .negotiated_key_exchange_group()
                .unwrap()
                .name(),
            NamedGroup::X25519MLKEM768
        );

        // Classical-only server must be rejected by PQ client (no classical fallback/retry).
        let pq_client = client_config(
            pq_relay_https_provider(),
            &[&rustls::version::TLS13],
            &cert.cert,
        );
        let classical_server = server_config(
            Arc::new(testing::ring_provider()),
            &[&rustls::version::TLS13],
            &cert,
        );
        assert!(
            handshake(pq_client, classical_server).is_err(),
            "PQ client must refuse a classical-only server without classical retry"
        );

        // Classical-only client must be rejected by PQ server.
        let classical_client = client_config(
            Arc::new(testing::ring_provider()),
            &[&rustls::version::TLS13],
            &cert.cert,
        );
        let pq_server = server_config(pq_relay_https_provider(), &[&rustls::version::TLS13], &cert);
        assert!(
            handshake(classical_client, pq_server).is_err(),
            "PQ server must refuse a classical-only client"
        );

        // TLS 1.2 is rejected.
        assert!(
            ClientConfig::builder_with_provider(pq_relay_https_provider())
                .with_protocol_versions(&[&rustls::version::TLS12])
                .is_err()
        );
    }

    #[test]
    fn pq_sig_algorithms_verify_all_four_canonical_identity_rows() {
        use shaman_identity::{IdentityKind, PublicKeyMaterial, testing::deterministic_signer};

        let message = b"shaman-tls signature verification smoke check";
        for (i, kind) in IdentityKind::ALL.into_iter().enumerate() {
            let signer = deterministic_signer(kind, [i as u8 + 1; 32]);
            let sig = signer.sign(message).unwrap();
            let raw_pk: Vec<u8> = match signer.identity().public_key_material() {
                PublicKeyMaterial::MlDsa87(pk) => pk.to_vec(),
                PublicKeyMaterial::MlDsa65(pk) => pk.to_vec(),
                PublicKeyMaterial::Composite {
                    ml_dsa_65,
                    p256_uncompressed,
                } => [ml_dsa_65.as_slice(), p256_uncompressed.as_slice()].concat(),
            };
            let scheme = rustls_signature_scheme(signer.tls_scheme());
            let algs = pq_pairing_provider()
                .signature_verification_algorithms
                .mapping
                .iter()
                .find(|(s, _)| *s == scheme)
                .map(|(_, algs)| *algs)
                .expect("PQ scheme must be mapped");
            assert_eq!(algs.len(), 1);
            assert!(
                algs[0].verify_signature(&raw_pk, message, &sig).is_ok(),
                "{kind:?} signature should verify"
            );
            let mut tampered = sig.clone();
            tampered[0] ^= 0x01;
            assert!(
                algs[0]
                    .verify_signature(&raw_pk, message, &tampered)
                    .is_err(),
                "{kind:?} tampered signature must fail"
            );
        }
    }
}
