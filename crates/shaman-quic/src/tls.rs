//! Fallible QUIC v1 TLS 1.3 configuration builders, validators, and `noq-proto`
//! crypto session implementation under Shaman's mutual TLS policy.

use std::{
    any::Any,
    fmt, io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as TaskContext, Poll},
};

use noq_proto::{
    ConnectError, ConnectionId, Side, TransportError, TransportErrorCode,
    crypto::{self, EncryptionLevel, ExportKeyingMaterialError, KeyPair, Keys, UnsupportedVersion},
    transport_parameters::TransportParameters,
};
use rustls::{
    CipherSuite, ClientConfig as RustlsClientConfig, NamedGroup,
    ServerConfig as RustlsServerConfig,
    client::{ResolvesClientCert, Resumption},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName},
    quic::{
        ClientConnection as RustlsQuicClientConnection, Connection as RustlsQuicConnection,
        KeyChange, Secrets, ServerConnection as RustlsQuicServerConnection, Space, Suite, Version,
    },
    server::{ClientHello, NoServerSessionStorage, ResolvesServerCert},
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{Fingerprint, IdentitySigner, SignContext, SignOrigin};
use shaman_pairing::{
    invite_v2::InviteToken,
    pq::tls::{ClientEligibility, PqClientVerifier, PqPinnedServerVerifier},
};
use shaman_tls::{PQ_SIGNATURE_SCHEMES, pq_pairing_provider};

use crate::{
    facts::{
        CompletedQuicTlsFacts, H3_ALPN, QuicConnectionAuthError, QuicNegotiatedSuite,
        extract_completed_facts_from_rustls_quic,
    },
    initial_retry::{
        derive_initial_keys, interpret_quic_v1, quic_v1_initial_suite, quic_v1_retry_tag,
        verify_quic_v1_retry_tag, wrap_rustls_keys, wrap_rustls_packet_keys,
    },
    signing::{
        QuicSignFailureLatch, certified_quic_leaf_from_parts, prebuilt_client_leaf,
        prebuilt_server_leaf,
    },
};

/// Selects which of Shaman's 256-bit TLS 1.3 AEAD suites are enabled for
/// negotiated QUIC traffic. AES-128 is never selectable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuicCipherSuitePolicy {
    /// Shaman's production default (`shaman_tls::pq_pairing_provider()`):
    /// `TLS13_AES_256_GCM_SHA384` preferred, `TLS13_CHACHA20_POLY1305_SHA256` allowed.
    #[default]
    Standard,
    /// Restricts negotiation strictly to `TLS13_AES_256_GCM_SHA384`.
    Aes256GcmOnly,
    /// Restricts negotiation strictly to `TLS13_CHACHA20_POLY1305_SHA256`.
    ChaCha20Poly1305Only,
}

impl QuicCipherSuitePolicy {
    pub fn single(suite: QuicNegotiatedSuite) -> Self {
        match suite {
            QuicNegotiatedSuite::Aes256GcmSha384 => Self::Aes256GcmOnly,
            QuicNegotiatedSuite::ChaCha20Poly1305Sha256 => Self::ChaCha20Poly1305Only,
        }
    }

    pub fn provider(self) -> Arc<CryptoProvider> {
        let base = pq_pairing_provider();
        match self {
            Self::Standard => base,
            Self::Aes256GcmOnly => filter_pq_provider(&base, CipherSuite::TLS13_AES_256_GCM_SHA384),
            Self::ChaCha20Poly1305Only => {
                filter_pq_provider(&base, CipherSuite::TLS13_CHACHA20_POLY1305_SHA256)
            }
        }
    }
}

fn filter_pq_provider(base: &CryptoProvider, only_suite: CipherSuite) -> Arc<CryptoProvider> {
    let cipher_suites = base
        .cipher_suites
        .iter()
        .copied()
        .filter(|cs| cs.suite() == only_suite)
        .collect::<Vec<_>>();
    assert_eq!(
        cipher_suites.len(),
        1,
        "pq_pairing_provider must contain {only_suite:?}"
    );
    Arc::new(CryptoProvider {
        cipher_suites,
        kx_groups: base.kx_groups.clone(),
        signature_verification_algorithms: base.signature_verification_algorithms,
        secure_random: base.secure_random,
        key_provider: base.key_provider,
    })
}

/// Fallible validation failure when constructing a Shaman QUIC TLS config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuicTlsConfigError {
    /// `rustls` rejected the QUIC configuration or separate Initial suite.
    RustlsValidation(String),
    /// Negotiated `CryptoProvider::cipher_suites` was empty.
    EmptyCipherSuites,
    /// Negotiated `CryptoProvider::cipher_suites` illegally enabled AES-128.
    Aes128EnabledForNegotiation,
    /// Negotiated `CryptoProvider::cipher_suites` contained a non-256-bit or TLS 1.2 suite.
    DisallowedCipherSuite(CipherSuite),
    /// Key exchange groups were not strictly `[X25519MLKEM768]`.
    DisallowedKeyExchangeGroups(Vec<NamedGroup>),
    /// `X25519MLKEM768` group exposed a classical hybrid fallback component.
    ClassicalKeyShareFallbackEnabled,
    /// Signature verification schemes did not match Shaman's PQ-only scheme set.
    DisallowedSignatureSchemes,
    /// ALPN protocols were not strictly `[b"h3"]`.
    InvalidAlpnProtocols(Vec<Vec<u8>>),
    /// Early data (0-RTT) was enabled.
    EarlyDataEnabled,
    /// Client certificate resolver reports no client certificates for mandatory mutual TLS.
    MissingClientAuthCert,
    /// Server TLS 1.3 resumption tickets were enabled (`send_tls13_tickets != 0`).
    ResumptionTicketsEnabled { count: usize },
    /// Server session storage allows caching/resumption (`session_storage.can_cache()`).
    SessionStorageEnabled,
    /// Client SNI was enabled (Shaman pairing disables SNI).
    SniEnabled,
    /// Initial suite was not RFC 9001 `TLS13_AES_128_GCM_SHA256`.
    InvalidInitialSuite(CipherSuite),
}

impl fmt::Display for QuicTlsConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RustlsValidation(err) => write!(f, "rustls QUIC validation failed: {err}"),
            Self::EmptyCipherSuites => f.write_str("QUIC cipher suite list is empty"),
            Self::Aes128EnabledForNegotiation => {
                f.write_str("AES-128 must never be enabled for negotiated QUIC traffic")
            }
            Self::DisallowedCipherSuite(suite) => {
                write!(f, "disallowed negotiated QUIC cipher suite: {suite:?}")
            }
            Self::DisallowedKeyExchangeGroups(groups) => {
                write!(
                    f,
                    "QUIC key exchange groups must be strictly [X25519MLKEM768], got {groups:?}"
                )
            }
            Self::ClassicalKeyShareFallbackEnabled => {
                f.write_str("QUIC X25519MLKEM768 group must not emit a classical fallback share")
            }
            Self::DisallowedSignatureSchemes => {
                f.write_str("QUIC signature verification schemes must be Shaman PQ-only schemes")
            }
            Self::InvalidAlpnProtocols(alpns) => {
                write!(
                    f,
                    "QUIC ALPN protocols must be strictly [\"h3\"], got {alpns:?}"
                )
            }
            Self::EarlyDataEnabled => f.write_str("QUIC early data (0-RTT) must be disabled"),
            Self::MissingClientAuthCert => {
                f.write_str("QUIC client config must provide a client identity leaf for mTLS")
            }
            Self::ResumptionTicketsEnabled { count } => {
                write!(
                    f,
                    "QUIC server TLS 1.3 resumption tickets must be 0, got {count}"
                )
            }
            Self::SessionStorageEnabled => {
                f.write_str("QUIC server session storage must disable caching/resumption")
            }
            Self::SniEnabled => f.write_str("QUIC client SNI must be disabled"),
            Self::InvalidInitialSuite(suite) => {
                write!(
                    f,
                    "QUIC v1 Initial suite must be TLS13_AES_128_GCM_SHA256, got {suite:?}"
                )
            }
        }
    }
}

impl std::error::Error for QuicTlsConfigError {}

fn validate_shared_provider(
    provider: &CryptoProvider,
    alpn_protocols: &[Vec<u8>],
    initial: Suite,
) -> Result<(), QuicTlsConfigError> {
    if initial.suite.common.suite != CipherSuite::TLS13_AES_128_GCM_SHA256 {
        return Err(QuicTlsConfigError::InvalidInitialSuite(
            initial.suite.common.suite,
        ));
    }

    if provider.cipher_suites.is_empty() {
        return Err(QuicTlsConfigError::EmptyCipherSuites);
    }
    for cs in &provider.cipher_suites {
        let suite = cs.suite();
        if matches!(
            suite,
            CipherSuite::TLS13_AES_128_GCM_SHA256
                | CipherSuite::TLS13_AES_128_CCM_SHA256
                | CipherSuite::TLS13_AES_128_CCM_8_SHA256
                | CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
                | CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
        ) {
            return Err(QuicTlsConfigError::Aes128EnabledForNegotiation);
        }
        if QuicNegotiatedSuite::from_rustls(suite).is_none() {
            return Err(QuicTlsConfigError::DisallowedCipherSuite(suite));
        }
    }

    let kx_names: Vec<NamedGroup> = provider.kx_groups.iter().map(|g| g.name()).collect();
    if kx_names != [NamedGroup::X25519MLKEM768] {
        return Err(QuicTlsConfigError::DisallowedKeyExchangeGroups(kx_names));
    }
    let started = provider.kx_groups[0]
        .start()
        .map_err(|err| QuicTlsConfigError::RustlsValidation(err.to_string()))?;
    if started.hybrid_component().is_some() {
        return Err(QuicTlsConfigError::ClassicalKeyShareFallbackEnabled);
    }

    if provider
        .signature_verification_algorithms
        .supported_schemes()
        != PQ_SIGNATURE_SCHEMES
    {
        return Err(QuicTlsConfigError::DisallowedSignatureSchemes);
    }

    if alpn_protocols != [H3_ALPN] {
        return Err(QuicTlsConfigError::InvalidAlpnProtocols(
            alpn_protocols.to_vec(),
        ));
    }

    Ok(())
}

/// Fallibly validates a `rustls::ClientConfig` + separate QUIC v1 Initial suite
/// against Shaman's QUIC mutual TLS 1.3 policy without enabling AES-128 for
/// negotiated traffic.
pub fn validate_client_rustls_config(
    config: &RustlsClientConfig,
    initial: Suite,
) -> Result<(), QuicTlsConfigError> {
    validate_shared_provider(config.crypto_provider(), &config.alpn_protocols, initial)?;
    if !config.client_auth_cert_resolver.has_certs() {
        return Err(QuicTlsConfigError::MissingClientAuthCert);
    }
    if config.enable_early_data {
        return Err(QuicTlsConfigError::EarlyDataEnabled);
    }
    if config.enable_sni {
        return Err(QuicTlsConfigError::SniEnabled);
    }
    config
        .check_quic_with_initial(initial)
        .map_err(|err| QuicTlsConfigError::RustlsValidation(err.to_string()))?;
    Ok(())
}

/// Fallibly validates a `rustls::ServerConfig` + separate QUIC v1 Initial suite
/// against Shaman's QUIC mutual TLS 1.3 policy without enabling AES-128 for
/// negotiated traffic.
pub fn validate_server_rustls_config(
    config: &RustlsServerConfig,
    initial: Suite,
) -> Result<(), QuicTlsConfigError> {
    validate_shared_provider(config.crypto_provider(), &config.alpn_protocols, initial)?;
    if config.max_early_data_size != 0 {
        return Err(QuicTlsConfigError::EarlyDataEnabled);
    }
    if config.send_tls13_tickets != 0 {
        return Err(QuicTlsConfigError::ResumptionTicketsEnabled {
            count: config.send_tls13_tickets,
        });
    }
    if config.session_storage.can_cache() {
        return Err(QuicTlsConfigError::SessionStorageEnabled);
    }
    config
        .check_quic_with_initial(initial)
        .map_err(|err| QuicTlsConfigError::RustlsValidation(err.to_string()))?;
    Ok(())
}

/// Handshake metadata exposed through `noq::Connection::handshake_data()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuicHandshakeData {
    pub protocol: Option<Vec<u8>>,
    pub negotiated_key_exchange_group: Option<NamedGroup>,
}

#[derive(Clone)]
enum ClientCertSource {
    Signer {
        signer: IdentitySigner,
        leaf: CertificateDer<'static>,
    },
    CustomResolver(Arc<dyn ResolvesClientCert>),
}

/// Controls standards-compatible RFC 9000 §18.1 reserved transport parameter
/// padding (`31 * N + 27`) on client QUIC Initial flights so Shaman's
/// post-quantum server flight fits within the server's 3× pre-validation
/// anti-amplification budget without extra round trips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuicOpeningFlightPadding {
    /// Target three separate 1,200-byte opening Initial datagrams (3,600
    /// eligible inner bytes -> 10,800-byte server pre-validation budget),
    /// both without Retry and with a Retry token.
    #[default]
    TargetThreeDatagrams,
    /// Emit no extra opening-flight padding (the unpadded post-quantum
    /// `ClientHello` spans two 1,200-byte Initial datagrams -> 7,200-byte
    /// server pre-validation budget, allowing extra round trips).
    Disabled,
}

/// Target encoded byte length for client QUIC transport parameters when
/// [`QuicOpeningFlightPadding::TargetThreeDatagrams`] is active.
///
/// With Shaman's `X25519MLKEM768` `ClientHello` (~1,350 bytes excluding
/// transport parameters), 1,200 bytes of encoded transport parameters yields
/// a ~2,550-byte `ClientHello` that consistently spans exactly three 1,200-byte
/// QUIC Initial datagrams both with and without an IPv4/IPv6 Retry token.
const TARGET_CLIENT_TRANSPORT_PARAMS_LEN: usize = 1_200;

/// Reusable client policy factory that constructs an isolated, per-attempt
/// [`QuicTlsClientAttempt`] with its own fresh [`PqPinnedServerVerifier`] and
/// explicit per-job [`SignContext`].
///
/// Mirrors `shaman_pairing::PinnedTls::for_attempt`: no verifier is shared
/// across dial attempts, resumption is unconditionally disabled, and client
/// authentication is mandatory.
#[derive(Clone)]
pub struct QuicPinnedClient {
    expected_pin: Fingerprint,
    cert_source: ClientCertSource,
    suite_policy: QuicCipherSuitePolicy,
    initial: Suite,
    opening_padding: QuicOpeningFlightPadding,
}

impl QuicPinnedClient {
    /// Creates a validated client factory pinning `expected_pin`, proving
    /// `signer`, and carrying `enrollment_token` only during enrolment.
    pub fn new(
        expected_pin: Fingerprint,
        signer: &IdentitySigner,
        enrollment_token: Option<&InviteToken>,
        suite_policy: QuicCipherSuitePolicy,
    ) -> Result<Self, QuicTlsConfigError> {
        let leaf = prebuilt_client_leaf(signer, enrollment_token);
        let factory = Self {
            expected_pin,
            cert_source: ClientCertSource::Signer {
                signer: signer.clone(),
                leaf,
            },
            suite_policy,
            initial: quic_v1_initial_suite(),
            opening_padding: QuicOpeningFlightPadding::TargetThreeDatagrams,
        };
        // Validate fallibly right away so bad policies fail at construction.
        let _ = factory.for_attempt()?;
        Ok(factory)
    }

    /// Creates a validated client factory with an explicit client certificate
    /// resolver (used by tests observing client certificate disclosure).
    pub fn with_resolver(
        expected_pin: Fingerprint,
        resolver: Arc<dyn ResolvesClientCert>,
        suite_policy: QuicCipherSuitePolicy,
    ) -> Result<Self, QuicTlsConfigError> {
        let factory = Self {
            expected_pin,
            cert_source: ClientCertSource::CustomResolver(resolver),
            suite_policy,
            initial: quic_v1_initial_suite(),
            opening_padding: QuicOpeningFlightPadding::TargetThreeDatagrams,
        };
        // Validate fallibly right away so bad policies fail at construction.
        let _ = factory.for_attempt()?;
        Ok(factory)
    }

    /// Configures standards-compatible opening-flight transport parameter
    /// padding for this client factory.
    pub fn with_opening_flight_padding(mut self, padding: QuicOpeningFlightPadding) -> Self {
        self.opening_padding = padding;
        self
    }

    /// Returns the configured opening-flight padding policy.
    pub const fn opening_flight_padding(&self) -> QuicOpeningFlightPadding {
        self.opening_padding
    }

    /// Builds a fresh, single-attempt QUIC TLS client config with a brand-new
    /// per-attempt [`PqPinnedServerVerifier`] and default [`SignOrigin::Local`]
    /// signing context.
    pub fn for_attempt(&self) -> Result<QuicTlsClientAttempt, QuicTlsConfigError> {
        self.for_attempt_with_context(SignContext::local())
    }

    /// Builds a fresh, single-attempt QUIC TLS client config with an explicit
    /// per-job [`SignContext`] (origin, carried deadline, and cancellation token)
    /// wired directly to Shaman's non-blocking signing scheduler.
    ///
    /// Pass [`SignOrigin::Inbound`] when dialling out to accept a relay-requested
    /// join so relay requests never claim local signing priority.
    pub fn for_attempt_with_context(
        &self,
        sign_context: SignContext,
    ) -> Result<QuicTlsClientAttempt, QuicTlsConfigError> {
        let verifier = Arc::new(PqPinnedServerVerifier::new(self.expected_pin));
        let failure_latch = QuicSignFailureLatch::new();
        let resolver: Arc<dyn ResolvesClientCert> = match &self.cert_source {
            ClientCertSource::Signer { signer, leaf } => {
                Arc::new(SingleCertAndKey::from(certified_quic_leaf_from_parts(
                    leaf.clone(),
                    signer.clone(),
                    sign_context,
                    failure_latch.clone(),
                )))
            }
            ClientCertSource::CustomResolver(resolver) => resolver.clone(),
        };
        let mut tls = RustlsClientConfig::builder_with_provider(self.suite_policy.provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|err| QuicTlsConfigError::RustlsValidation(err.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier.clone())
            .with_client_cert_resolver(resolver);
        tls.resumption = Resumption::disabled();
        tls.enable_early_data = false;
        tls.enable_sni = false;
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];

        validate_client_rustls_config(&tls, self.initial)?;
        let inner = Arc::new(tls);

        Ok(QuicTlsClientAttempt {
            config: Arc::new(QuicTlsClientConfig {
                inner,
                initial: self.initial,
                expected_pin: self.expected_pin,
                opening_padding: self.opening_padding,
                started: AtomicBool::new(false),
            }),
            verifier,
            failure_latch,
        })
    }
}

/// A single-attempt QUIC TLS client configuration paired with its own
/// unshared [`PqPinnedServerVerifier`] for structured per-attempt diagnostics.
pub struct QuicTlsClientAttempt {
    pub config: Arc<QuicTlsClientConfig>,
    pub verifier: Arc<PqPinnedServerVerifier>,
    pub(crate) failure_latch: QuicSignFailureLatch,
}

impl QuicTlsClientAttempt {
    /// Wraps this attempt's validated TLS configuration into a `noq::ClientConfig`.
    pub fn into_noq_client_config(self) -> (noq::ClientConfig, Arc<PqPinnedServerVerifier>) {
        (noq::ClientConfig::new(self.config), self.verifier)
    }

    /// Wraps this attempt's validated TLS configuration into a `noq::ClientConfig`
    /// with an optional custom [`noq::TransportConfig`].
    pub fn into_noq_client_config_with_transport(
        self,
        transport: Option<Arc<noq::TransportConfig>>,
    ) -> (noq::ClientConfig, Arc<PqPinnedServerVerifier>) {
        let mut cfg = noq::ClientConfig::new(self.config);
        if let Some(transport) = transport {
            cfg.transport_config(transport);
        }
        (cfg, self.verifier)
    }
}

/// Validated, single-attempt QUIC v1 client TLS configuration implementing
/// [`noq_proto::crypto::ClientConfig`].
///
/// Can only be constructed via [`QuicPinnedClient::for_attempt`] or
/// [`QuicPinnedClient::for_attempt_with_context`], ensuring
/// `Resumption::disabled()`, a fresh per-attempt [`PqPinnedServerVerifier`],
/// and mandatory client authentication.
pub struct QuicTlsClientConfig {
    inner: Arc<RustlsClientConfig>,
    initial: Suite,
    expected_pin: Fingerprint,
    opening_padding: QuicOpeningFlightPadding,
    started: AtomicBool,
}

impl QuicTlsClientConfig {
    pub fn rustls_config(&self) -> &Arc<RustlsClientConfig> {
        &self.inner
    }

    pub const fn expected_pin(&self) -> Fingerprint {
        self.expected_pin
    }
}

impl crypto::ClientConfig for QuicTlsClientConfig {
    fn start_session(
        &self,
        version: u32,
        server_name: &str,
        params: &TransportParameters,
    ) -> Result<Box<dyn crypto::Session>, ConnectError> {
        let quic_version = interpret_quic_v1(version)?;
        // Enforce one-attempt-per-verifier so a single-attempt config cannot be
        // accidentally reused across multiple connection attempts.
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(ConnectError::EndpointStopping);
        }
        let server_name = ServerName::try_from(server_name)
            .map_err(|_| ConnectError::InvalidServerName(server_name.into()))?
            .to_owned();
        let conn = RustlsQuicClientConnection::new_with_initial(
            self.inner.clone(),
            quic_version,
            server_name,
            encode_client_transport_parameters(params, self.opening_padding),
            self.initial,
        )
        .map_err(|_| ConnectError::EndpointStopping)?;

        Ok(Box::new(ShamanQuicTlsSession::new_client(
            conn,
            self.initial,
            self.expected_pin,
        )))
    }
}

/// Default per-connection server certificate resolver that assigns each
/// incoming QUIC handshake its own independent [`SignOrigin::Inbound`]
/// [`SignContext`] when accepted without an explicit [`HandshakeSlot`].
#[derive(Debug)]
struct PerIncomingInboundCertResolver {
    signer: IdentitySigner,
    leaf: CertificateDer<'static>,
}

impl ResolvesServerCert for PerIncomingInboundCertResolver {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(certified_quic_leaf_from_parts(
            self.leaf.clone(),
            self.signer.clone(),
            SignContext::new(SignOrigin::Inbound),
            QuicSignFailureLatch::new(),
        ))
    }
}

#[derive(Clone)]
enum ServerCertSource {
    Signer {
        signer: IdentitySigner,
        leaf: CertificateDer<'static>,
    },
    CustomResolver(Arc<dyn ResolvesServerCert>),
}

/// Validated QUIC v1 server TLS configuration implementing
/// [`noq_proto::crypto::ServerConfig`].
#[derive(Clone)]
pub struct QuicTlsServerConfig {
    inner: Arc<RustlsServerConfig>,
    initial: Suite,
    verifier: Arc<PqClientVerifier>,
    suite_policy: QuicCipherSuitePolicy,
    cert_source: ServerCertSource,
    failure_latch: QuicSignFailureLatch,
}

impl QuicTlsServerConfig {
    /// Builds and fallibly validates a fresh-mTLS QUIC v1 server TLS config
    /// proving `signer` and enforcing mandatory client authentication.
    pub fn new(
        signer: &IdentitySigner,
        eligibility: Arc<dyn ClientEligibility>,
        suite_policy: QuicCipherSuitePolicy,
    ) -> Result<Self, QuicTlsConfigError> {
        let leaf = prebuilt_server_leaf(signer);
        let resolver: Arc<dyn ResolvesServerCert> = Arc::new(PerIncomingInboundCertResolver {
            signer: signer.clone(),
            leaf: leaf.clone(),
        });
        Self::build(
            resolver,
            ServerCertSource::Signer {
                signer: signer.clone(),
                leaf,
            },
            Arc::new(PqClientVerifier::new(eligibility)),
            suite_policy,
            QuicSignFailureLatch::new(),
            true,
        )
    }

    /// Builds and fallibly validates a QUIC v1 server TLS config with an
    /// explicit server certificate resolver (for negative leaf/declaration tests).
    pub fn with_resolver(
        cert_resolver: Arc<dyn ResolvesServerCert>,
        eligibility: Arc<dyn ClientEligibility>,
        suite_policy: QuicCipherSuitePolicy,
    ) -> Result<Self, QuicTlsConfigError> {
        Self::build(
            cert_resolver.clone(),
            ServerCertSource::CustomResolver(cert_resolver),
            Arc::new(PqClientVerifier::new(eligibility)),
            suite_policy,
            QuicSignFailureLatch::new(),
            true,
        )
    }

    fn build(
        cert_resolver: Arc<dyn ResolvesServerCert>,
        cert_source: ServerCertSource,
        verifier: Arc<PqClientVerifier>,
        suite_policy: QuicCipherSuitePolicy,
        failure_latch: QuicSignFailureLatch,
        dry_run: bool,
    ) -> Result<Self, QuicTlsConfigError> {
        let initial = quic_v1_initial_suite();
        let mut tls = RustlsServerConfig::builder_with_provider(suite_policy.provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|err| QuicTlsConfigError::RustlsValidation(err.to_string()))?
            .with_client_cert_verifier(verifier.clone())
            .with_cert_resolver(cert_resolver);
        tls.session_storage = Arc::new(NoServerSessionStorage {});
        tls.send_tls13_tickets = 0;
        tls.max_early_data_size = 0;
        tls.alpn_protocols = vec![H3_ALPN.to_vec()];

        validate_server_rustls_config(&tls, initial)?;
        let inner = Arc::new(tls);

        if dry_run {
            // Dry-run session initialization fallibly at config creation time so
            // `crypto::ServerConfig::start_session` cannot fail on QUIC v1.
            RustlsQuicServerConnection::new_with_initial(
                inner.clone(),
                Version::V1,
                Vec::new(),
                initial,
            )
            .map_err(|err| QuicTlsConfigError::RustlsValidation(err.to_string()))?;
        }

        Ok(Self {
            inner,
            initial,
            verifier,
            suite_policy,
            cert_source,
            failure_latch,
        })
    }

    /// Derives a per-incoming [`QuicTlsServerConfig`] binding `sign_context`
    /// (origin, carried deadline, and cancellation token) directly to that
    /// handshake's non-blocking signing job.
    pub fn for_sign_context(&self, sign_context: SignContext) -> Result<Self, QuicTlsConfigError> {
        let failure_latch = QuicSignFailureLatch::new();
        let cert_resolver: Arc<dyn ResolvesServerCert> = match &self.cert_source {
            ServerCertSource::Signer { signer, leaf } => {
                Arc::new(SingleCertAndKey::from(certified_quic_leaf_from_parts(
                    leaf.clone(),
                    signer.clone(),
                    sign_context,
                    failure_latch.clone(),
                )))
            }
            ServerCertSource::CustomResolver(resolver) => resolver.clone(),
        };
        Self::build(
            cert_resolver,
            self.cert_source.clone(),
            self.verifier.clone(),
            self.suite_policy,
            failure_latch,
            false,
        )
    }

    pub(crate) fn failure_latch(&self) -> QuicSignFailureLatch {
        self.failure_latch.clone()
    }

    pub fn rustls_config(&self) -> &Arc<RustlsServerConfig> {
        &self.inner
    }

    /// Returns the server's `PqClientVerifier` for aggregate metrics only.
    /// Per-connection authentication facts must ALWAYS be extracted via
    /// [`crate::extract_completed_peer_facts`], never from this shared verifier.
    pub fn verifier(&self) -> &Arc<PqClientVerifier> {
        &self.verifier
    }

    /// Wraps this validated TLS configuration into a `noq::ServerConfig`.
    pub fn into_noq_server_config(self) -> noq::ServerConfig {
        noq::ServerConfig::with_crypto(Arc::new(self))
    }

    /// Wraps this validated TLS configuration into a `noq::ServerConfig` with
    /// an optional custom [`noq::TransportConfig`].
    pub fn into_noq_server_config_with_transport(
        self,
        transport: Option<Arc<noq::TransportConfig>>,
    ) -> noq::ServerConfig {
        let mut cfg = noq::ServerConfig::with_crypto(Arc::new(self));
        if let Some(transport) = transport {
            cfg.transport_config(transport);
        }
        cfg
    }
}

impl crypto::ServerConfig for QuicTlsServerConfig {
    fn initial_keys(
        &self,
        version: u32,
        dst_cid: ConnectionId,
    ) -> Result<Keys, UnsupportedVersion> {
        let _ = interpret_quic_v1(version)?;
        Ok(derive_initial_keys(dst_cid, Side::Server, &self.initial))
    }

    fn retry_tag(&self, version: u32, orig_dst_cid: ConnectionId, packet: &[u8]) -> [u8; 16] {
        let _ = interpret_quic_v1(version)
            .expect("noq-proto never calls retry_tag if initial_keys rejected version");
        quic_v1_retry_tag(&orig_dst_cid, packet)
    }

    fn start_session(
        &self,
        version: u32,
        params: &TransportParameters,
    ) -> Box<dyn crypto::Session> {
        let quic_version = interpret_quic_v1(version)
            .expect("noq-proto never calls start_session if initial_keys rejected version");
        let conn = RustlsQuicServerConnection::new_with_initial(
            self.inner.clone(),
            quic_version,
            encode_transport_parameters(params),
            self.initial,
        )
        .expect("QuicTlsServerConfig validated server QUIC session creation at construction time");
        Box::new(ShamanQuicTlsSession::new_server(conn, self.initial))
    }
}

/// Per-connection QUIC v1 TLS 1.3 session implementing
/// [`noq_proto::crypto::Session`].
///
/// Enforces:
/// - Explicit encryption level tracking and per-TLS-message forwarding to
///   `rustls::quic::Connection::read_hs_in_space`, advancing immediately from
///   `Initial` to `Handshake` once handshake key exchange completes (before
///   `write_handshake()` runs) and rejecting any message arriving at an
///   incorrect encryption level across frames or concatenated within one frame.
/// - Non-blocking TLS 1.3 signing suspension and wakeup via `poll_handshake`
///   and immediate cancellation on close or drop via `cancel_handshake`.
/// - Zero early data (`early_crypto() == None`).
/// - Immutable completed connection facts extracted directly from `self.inner`.
pub struct ShamanQuicTlsSession {
    got_handshake_data: bool,
    handshake_keys_emitted: bool,
    hs_header_buf: [u8; 4],
    hs_header_len: usize,
    hs_body_remaining: usize,
    next_secrets: Option<Secrets>,
    inner: RustlsQuicConnection,
    initial: Suite,
    expected_server_pin: Option<Fingerprint>,
}

impl ShamanQuicTlsSession {
    pub(crate) fn new_client(
        conn: RustlsQuicClientConnection,
        initial: Suite,
        expected_pin: Fingerprint,
    ) -> Self {
        Self {
            got_handshake_data: false,
            handshake_keys_emitted: false,
            hs_header_buf: [0u8; 4],
            hs_header_len: 0,
            hs_body_remaining: 0,
            next_secrets: None,
            inner: RustlsQuicConnection::Client(conn),
            initial,
            expected_server_pin: Some(expected_pin),
        }
    }

    pub(crate) fn new_server(conn: RustlsQuicServerConnection, initial: Suite) -> Self {
        Self {
            got_handshake_data: false,
            handshake_keys_emitted: false,
            hs_header_buf: [0u8; 4],
            hs_header_len: 0,
            hs_body_remaining: 0,
            next_secrets: None,
            inner: RustlsQuicConnection::Server(conn),
            initial,
            expected_server_pin: None,
        }
    }

    /// Returns `true` while this TLS session is suspended awaiting an
    /// asynchronous signing job.
    pub fn is_awaiting_signing(&self) -> bool {
        self.inner.is_awaiting_signing()
    }

    fn tls_error_to_transport(&self, err: rustls::Error) -> TransportError {
        if let Some(alert) = self.inner.alert() {
            let mut transport_err =
                TransportError::new(TransportErrorCode::crypto(alert.into()), err.to_string());
            transport_err.crypto = Some(Arc::new(err));
            transport_err
        } else {
            TransportError::new(
                TransportErrorCode::PROTOCOL_VIOLATION,
                format!("TLS error: {err}"),
            )
        }
    }

    fn side(&self) -> Side {
        match self.inner {
            RustlsQuicConnection::Client(_) => Side::Client,
            RustlsQuicConnection::Server(_) => Side::Server,
        }
    }

    fn handshake_keys_ready(&self) -> bool {
        self.handshake_keys_emitted
            || self.inner.negotiated_key_exchange_group().is_some()
            || self.inner.negotiated_cipher_suite().is_some()
    }

    /// Returns the sole QUIC encryption level legally permitted for incoming
    /// TLS handshake data at this point in the RFC 9001 state machine.
    ///
    /// Transitions from `Initial` to `Handshake` immediately once `ClientHello`
    /// (server) or `ServerHello` (client) completes key exchange—even before
    /// `write_handshake()` drains the handshake keys—preventing handshake-level
    /// messages from being accepted in a subsequent `CRYPTO` frame or
    /// concatenated inside the same `Initial` packet.
    pub fn expected_read_level(&self) -> EncryptionLevel {
        if !self.handshake_keys_ready() {
            EncryptionLevel::Initial
        } else if self.inner.is_handshaking() {
            EncryptionLevel::Handshake
        } else {
            EncryptionLevel::ApplicationData
        }
    }

    /// Extracts immutable completed connection facts directly from this
    /// session's own `rustls::quic::Connection`.
    pub fn extract_completed_facts(
        &self,
    ) -> Result<CompletedQuicTlsFacts, QuicConnectionAuthError> {
        extract_completed_facts_from_rustls_quic(&self.inner, self.expected_server_pin.as_ref())
    }

    /// Takes the next slice belonging to the current TLS 1.3 handshake message
    /// (stopping at exact message boundaries so `expected_read_level()` is
    /// re-checked between concatenated messages inside a single `CRYPTO` frame).
    fn next_handshake_slice<'a>(&mut self, rest: &'a [u8]) -> (&'a [u8], &'a [u8]) {
        if self.hs_body_remaining > 0 {
            let take = rest.len().min(self.hs_body_remaining);
            self.hs_body_remaining -= take;
            return rest.split_at(take);
        }

        let need_hdr = 4 - self.hs_header_len;
        if rest.len() < need_hdr {
            self.hs_header_buf[self.hs_header_len..self.hs_header_len + rest.len()]
                .copy_from_slice(rest);
            self.hs_header_len += rest.len();
            return (rest, &[]);
        }

        self.hs_header_buf[self.hs_header_len..4].copy_from_slice(&rest[..need_hdr]);
        self.hs_header_len = 0;
        let msg_len = u32::from_be_bytes([
            0,
            self.hs_header_buf[1],
            self.hs_header_buf[2],
            self.hs_header_buf[3],
        ]) as usize;
        let after_hdr = rest.len() - need_hdr;
        let body_take = after_hdr.min(msg_len);
        self.hs_body_remaining = msg_len - body_take;
        rest.split_at(need_hdr + body_take)
    }
}

impl crypto::Session for ShamanQuicTlsSession {
    fn initial_keys(&self, dst_cid: ConnectionId, side: Side) -> Keys {
        derive_initial_keys(dst_cid, side, &self.initial)
    }

    fn handshake_data(&self) -> Option<Box<dyn Any>> {
        if !self.got_handshake_data {
            return None;
        }
        Some(Box::new(QuicHandshakeData {
            protocol: self.inner.alpn_protocol().map(<[u8]>::to_vec),
            negotiated_key_exchange_group: self
                .inner
                .negotiated_key_exchange_group()
                .map(|kx| kx.name()),
        }))
    }

    fn peer_identity(&self) -> Option<Box<dyn Any>> {
        Some(Box::new(self.extract_completed_facts()))
    }

    fn early_crypto(&self) -> Option<(Box<dyn crypto::HeaderKey>, Box<dyn crypto::PacketKey>)> {
        // 0-RTT / early data is unconditionally forbidden by Shaman policy.
        None
    }

    fn early_data_accepted(&self) -> Option<bool> {
        match self.inner {
            RustlsQuicConnection::Client(ref conn) => Some(conn.is_early_data_accepted()),
            RustlsQuicConnection::Server(_) => None,
        }
    }

    fn is_handshaking(&self) -> bool {
        self.inner.is_handshaking()
    }

    fn read_handshake(&mut self, _buf: &[u8]) -> Result<bool, TransportError> {
        Err(TransportError::new(
            TransportErrorCode::PROTOCOL_VIOLATION,
            "CRYPTO handshake read requires explicit QUIC encryption level".to_owned(),
        ))
    }

    fn read_handshake_in_space(
        &mut self,
        buf: &[u8],
        level: EncryptionLevel,
    ) -> Result<bool, TransportError> {
        let space = match level {
            EncryptionLevel::Initial => Space::Initial,
            EncryptionLevel::Handshake => Space::Handshake,
            EncryptionLevel::ApplicationData => Space::ApplicationData,
        };

        let expected = self.expected_read_level();
        if level != expected {
            return Err(TransportError::new(
                TransportErrorCode::PROTOCOL_VIOLATION,
                format!(
                    "CRYPTO data at unexpected encryption level {level:?} (expected {expected:?})"
                ),
            ));
        }

        let mut rest = buf;
        while !rest.is_empty() {
            let expected = self.expected_read_level();
            if level != expected {
                return Err(TransportError::new(
                    TransportErrorCode::PROTOCOL_VIOLATION,
                    format!(
                        "CRYPTO data at unexpected encryption level {level:?} (expected {expected:?})"
                    ),
                ));
            }

            let (chunk, remaining) = self.next_handshake_slice(rest);
            rest = remaining;

            self.inner
                .read_hs_in_space(chunk, space)
                .map_err(|err| self.tls_error_to_transport(err))?;
        }

        if !self.got_handshake_data
            && (self.inner.alpn_protocol().is_some() || !self.inner.is_handshaking())
        {
            self.got_handshake_data = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn transport_parameters(&self) -> Result<Option<TransportParameters>, TransportError> {
        match self.inner.quic_transport_parameters() {
            None => Ok(None),
            Some(buf) => match TransportParameters::read(self.side(), &mut io::Cursor::new(buf)) {
                Ok(params) => Ok(Some(params)),
                Err(err) => Err(err.into()),
            },
        }
    }

    fn write_handshake(&mut self, buf: &mut Vec<u8>) -> Option<Keys> {
        let keys = match self.inner.write_hs(buf)? {
            KeyChange::Handshake { keys } => {
                self.handshake_keys_emitted = true;
                keys
            }
            KeyChange::OneRtt { keys, next } => {
                self.next_secrets = Some(next);
                keys
            }
        };
        Some(wrap_rustls_keys(keys))
    }

    fn poll_handshake(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<bool, TransportError>> {
        match self.inner.poll_signing(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(progressed)) => Poll::Ready(Ok(progressed)),
            Poll::Ready(Err(err)) => Poll::Ready(Err(self.tls_error_to_transport(err))),
        }
    }

    fn cancel_handshake(&mut self) {
        self.inner.cancel_signing();
    }

    fn next_1rtt_keys(&mut self) -> Option<KeyPair<Box<dyn crypto::PacketKey>>> {
        let secrets = self.next_secrets.as_mut()?;
        Some(wrap_rustls_packet_keys(secrets.next_packet_keys()))
    }

    fn is_valid_retry(&self, orig_dst_cid: ConnectionId, header: &[u8], payload: &[u8]) -> bool {
        verify_quic_v1_retry_tag(&orig_dst_cid, header, payload)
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

impl Drop for ShamanQuicTlsSession {
    fn drop(&mut self) {
        self.inner.cancel_signing();
    }
}

fn encode_transport_parameters(params: &TransportParameters) -> Vec<u8> {
    let mut bytes = Vec::new();
    params.write(&mut bytes);
    bytes
}

fn encode_client_transport_parameters(
    params: &TransportParameters,
    padding: QuicOpeningFlightPadding,
) -> Vec<u8> {
    let mut bytes = encode_transport_parameters(params);
    if padding == QuicOpeningFlightPadding::TargetThreeDatagrams {
        append_reserved_padding_parameter(&mut bytes, TARGET_CLIENT_TRANSPORT_PARAMS_LEN);
    }
    bytes
}

/// Appends a single standards-compatible RFC 9000 §18.1 reserved transport
/// parameter (`id = 31 * N + 27`) that does not collide with any existing
/// parameter ID in `encoded`, expanding `encoded` up to `target_len` bytes.
fn append_reserved_padding_parameter(encoded: &mut Vec<u8>, target_len: usize) {
    let existing_ids = collect_transport_parameter_ids(encoded);
    let mut n = 100u64;
    let id = loop {
        let candidate = 31 * n + 27;
        if !existing_ids.contains(&candidate) {
            break candidate;
        }
        n += 1;
    };

    let id_size = quic_varint_len(id);
    let min_overhead = id_size + 1;
    if encoded.len() + min_overhead >= target_len {
        return;
    }

    let remaining = target_len - encoded.len() - id_size;
    let payload_len = {
        let mut candidate = remaining.saturating_sub(1);
        loop {
            if quic_varint_len(candidate as u64) + candidate <= remaining {
                break candidate;
            }
            if candidate == 0 {
                return;
            }
            candidate -= 1;
        }
    };

    write_quic_varint(encoded, id);
    write_quic_varint(encoded, payload_len as u64);
    encoded.resize(encoded.len() + payload_len, 0);
}

const fn quic_varint_len(value: u64) -> usize {
    if value < (1 << 6) {
        1
    } else if value < (1 << 14) {
        2
    } else if value < (1 << 30) {
        4
    } else {
        8
    }
}

fn write_quic_varint(out: &mut Vec<u8>, value: u64) {
    if value < (1 << 6) {
        out.push(value as u8);
    } else if value < (1 << 14) {
        out.extend_from_slice(&((value as u16) | 0x4000).to_be_bytes());
    } else if value < (1 << 30) {
        out.extend_from_slice(&((value as u32) | 0x8000_0000).to_be_bytes());
    } else {
        out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes());
    }
}

fn read_quic_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let first = *buf.get(*pos)?;
    let len = 1usize << (first >> 6);
    let slice = buf.get(*pos..*pos + len)?;
    *pos += len;
    let mut val = u64::from(first & 0x3f);
    for &b in &slice[1..] {
        val = (val << 8) | u64::from(b);
    }
    Some(val)
}

fn collect_transport_parameter_ids(encoded: &[u8]) -> Vec<u64> {
    let mut ids = Vec::new();
    let mut pos = 0;
    while pos < encoded.len() {
        let Some(id) = read_quic_varint(encoded, &mut pos) else {
            break;
        };
        let Some(len) = read_quic_varint(encoded, &mut pos) else {
            break;
        };
        ids.push(id);
        let Ok(len) = usize::try_from(len) else {
            break;
        };
        if encoded.len() - pos < len {
            break;
        }
        pos += len;
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_padding_parameter_is_rfc9000_compliant_and_deduplicated() {
        // Seed an encoded buffer with 31 * 100 + 27 already present to verify collision avoidance.
        let mut encoded = Vec::new();
        let colliding_id = 31 * 100 + 27;
        write_quic_varint(&mut encoded, colliding_id);
        write_quic_varint(&mut encoded, 4);
        encoded.extend_from_slice(&[1, 2, 3, 4]);

        append_reserved_padding_parameter(&mut encoded, TARGET_CLIENT_TRANSPORT_PARAMS_LEN);
        assert_eq!(encoded.len(), TARGET_CLIENT_TRANSPORT_PARAMS_LEN);

        let ids = collect_transport_parameter_ids(&encoded);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], colliding_id);
        assert_ne!(ids[1], colliding_id);
        assert_eq!(
            ids[1] % 31,
            27,
            "reserved transport parameter must be 31*N+27"
        );

        // Must be accepted and ignored cleanly by noq-proto's TransportParameters parser.
        let parsed = TransportParameters::read(Side::Server, &mut io::Cursor::new(&encoded))
            .expect("standards-compatible reserved transport parameter must decode cleanly");
        let _ = parsed;
    }
}
