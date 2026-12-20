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
    MultipathError, MultipathEvent, MultipathSnapshot, MultipathTimings, ObservedMultipathPaths,
    PathRole, PolicyCut, PolicyCutOutcome, PromotionReason, RESERVED_REPLACEMENT_PATHS,
    RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy, RoutePreference,
    ServerMultipathCoordinator, ServerMultipathDriver, ServerMultipathHandle, ServerRouteRegistry,
    StaleRelayGeneration,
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
