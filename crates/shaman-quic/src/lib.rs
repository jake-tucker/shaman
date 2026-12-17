//! Production QUIC v1 mutual TLS 1.3 boundary for `noq` under Shaman's existing
//! post-quantum identity, cipher-suite, and fresh-handshake policy
//! (ADRs 0108, 0115–0118, 0121; #1181).
//!
//! Kept isolated from shipping binaries until direct HTTP/3 integration.

mod facts;
mod initial_retry;
mod tls;

pub use facts::{
    CompletedQuicPeerFacts, CompletedQuicServerFacts, CompletedQuicTlsFacts, H3_ALPN, QuicAlpn,
    QuicConnectionAuthError, QuicNegotiatedSuite, extract_completed_facts_from_rustls_quic,
    extract_completed_peer_facts, extract_completed_server_facts,
};
pub use initial_retry::{
    QUIC_V1_VERSION, interpret_quic_v1, quic_v1_initial_suite, quic_v1_retry_tag,
    verify_quic_v1_retry_tag,
};
pub use tls::{
    QuicCipherSuitePolicy, QuicHandshakeData, QuicPinnedClient, QuicTlsClientAttempt,
    QuicTlsClientConfig, QuicTlsConfigError, QuicTlsServerConfig, ShamanQuicTlsSession,
    validate_client_rustls_config, validate_server_rustls_config,
};
