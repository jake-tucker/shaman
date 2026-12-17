//! Immutable completed QUIC mutual TLS 1.3 connection facts extracted directly
//! from a connection's own completed `rustls::quic::Connection`.
//!
//! No facts are read from shared verifier state, and `arrived_via_wsl()` is
//! unconditionally `false` on QUIC (ADRs 0108, 0115, 0121).

use std::fmt;

use rustls::{
    CipherSuite, HandshakeKind, NamedGroup, ProtocolVersion, SignatureScheme,
    pki_types::CertificateDer, quic::Connection as RustlsQuicConnection,
};
use shaman_identity::{AuthError, CanonicalIdentity, Fingerprint};
use shaman_pairing::{
    invite_v2::InviteToken,
    pq::leaf::{LeafError, LeafRole, parse_unsigned_leaf},
};
use shaman_tls::{PQ_SIGNATURE_SCHEMES, rustls_signature_scheme};

/// The sole ALPN protocol permitted on Shaman QUIC pairing connections.
pub const H3_ALPN: &[u8] = b"h3";

/// Negotiated ALPN protocol on a completed Shaman QUIC connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuicAlpn {
    H3,
}

impl QuicAlpn {
    pub const fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::H3 => H3_ALPN,
        }
    }
}

/// Negotiated 256-bit TLS 1.3 AEAD cipher suite on a completed Shaman QUIC
/// connection. AES-128 is never representable here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuicNegotiatedSuite {
    Aes256GcmSha384,
    ChaCha20Poly1305Sha256,
}

impl QuicNegotiatedSuite {
    pub const ALL: [Self; 2] = [Self::Aes256GcmSha384, Self::ChaCha20Poly1305Sha256];

    pub const fn to_rustls(self) -> CipherSuite {
        match self {
            Self::Aes256GcmSha384 => CipherSuite::TLS13_AES_256_GCM_SHA384,
            Self::ChaCha20Poly1305Sha256 => CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
        }
    }

    pub fn from_rustls(suite: CipherSuite) -> Option<Self> {
        match suite {
            CipherSuite::TLS13_AES_256_GCM_SHA384 => Some(Self::Aes256GcmSha384),
            CipherSuite::TLS13_CHACHA20_POLY1305_SHA256 => Some(Self::ChaCha20Poly1305Sha256),
            _ => None,
        }
    }
}

/// Why a QUIC connection failed completed-handshake fact extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuicConnectionAuthError {
    /// Connection did not expose Shaman's QUIC TLS session identity payload.
    MissingSessionFacts,
    /// TLS handshake has not yet completed (`is_handshaking() == true`).
    HandshakeIncomplete,
    /// Connection did not negotiate TLS 1.3.
    NotTls13,
    /// Connection did not complete a fresh, non-resumed full handshake.
    NotFreshHandshake,
    /// Early data / 0-RTT keys or acceptance were present on the connection.
    EarlyDataActive,
    /// Client received one or more TLS 1.3 resumption tickets.
    UnexpectedResumptionTicket { count: u32 },
    /// Connection did not negotiate `X25519MLKEM768`.
    NotX25519MlKem768,
    /// Connection negotiated a cipher suite outside Shaman's 256-bit TLS 1.3 set.
    DisallowedCipherSuite(Option<CipherSuite>),
    /// Connection did not negotiate `h3` ALPN.
    InvalidAlpn(Option<Vec<u8>>),
    /// Peer role on the completed connection did not match the expected role.
    UnexpectedPeerRole {
        expected: LeafRole,
        actual: LeafRole,
    },
    /// Completed connection carried no peer leaf certificate.
    MissingPeerLeaf,
    /// Peer leaf violated Shaman's single unsigned RFC 9925 leaf profile.
    InvalidPeerLeaf(LeafError),
    /// Server leaf illegally carried an enrolment token.
    ServerLeafCarriedEnrollmentToken,
    /// Peer identity's proof scheme is not in Shaman's PQ signature scheme set.
    UnsupportedProofScheme(u16),
    /// Server leaf fingerprint did not match the expected full 32-byte pin.
    WrongServerPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
}

impl fmt::Display for QuicConnectionAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSessionFacts => {
                f.write_str("QUIC connection did not provide Shaman TLS session facts")
            }
            Self::HandshakeIncomplete => f.write_str("QUIC TLS handshake is not complete"),
            Self::NotTls13 => f.write_str("QUIC connection did not negotiate TLS 1.3"),
            Self::NotFreshHandshake => {
                f.write_str("QUIC connection did not complete a fresh full handshake")
            }
            Self::EarlyDataActive => f.write_str("QUIC early data (0-RTT) is forbidden"),
            Self::UnexpectedResumptionTicket { count } => {
                write!(
                    f,
                    "QUIC connection received {count} unexpected TLS 1.3 resumption ticket(s)"
                )
            }
            Self::NotX25519MlKem768 => {
                f.write_str("QUIC connection did not negotiate X25519MLKEM768")
            }
            Self::DisallowedCipherSuite(suite) => {
                write!(
                    f,
                    "QUIC connection negotiated disallowed cipher suite: {suite:?}"
                )
            }
            Self::InvalidAlpn(alpn) => {
                write!(f, "QUIC connection did not negotiate h3 ALPN: {alpn:?}")
            }
            Self::UnexpectedPeerRole { expected, actual } => {
                write!(
                    f,
                    "QUIC connection peer role mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::MissingPeerLeaf => f.write_str("QUIC connection has no peer leaf certificate"),
            Self::InvalidPeerLeaf(err) => write!(f, "invalid peer leaf on QUIC connection: {err}"),
            Self::ServerLeafCarriedEnrollmentToken => {
                f.write_str("server leaf illegally carried an enrolment token")
            }
            Self::UnsupportedProofScheme(scheme) => {
                write!(f, "unsupported TLS 1.3 proof scheme: 0x{scheme:04x}")
            }
            Self::WrongServerPin { expected, actual } => {
                write!(
                    f,
                    "QUIC server pin mismatch: expected {expected}, got {actual}"
                )
            }
        }
    }
}

impl std::error::Error for QuicConnectionAuthError {}

/// Immutable completed mutual TLS 1.3 facts extracted directly from one
/// completed `rustls::quic::Connection`.
///
/// All fields are private and immutable once extracted; `Debug` redacts any
/// enrolment token.
#[derive(Clone, PartialEq)]
pub struct CompletedQuicTlsFacts {
    protocol_version: ProtocolVersion,
    handshake_kind: HandshakeKind,
    key_exchange_group: NamedGroup,
    cipher_suite: QuicNegotiatedSuite,
    alpn: QuicAlpn,
    peer_role: LeafRole,
    peer_leaf_der: CertificateDer<'static>,
    peer_identity: CanonicalIdentity,
    proof_scheme: SignatureScheme,
    enrollment_token: Option<InviteToken>,
}

impl CompletedQuicTlsFacts {
    /// Negotiated TLS protocol version (always `ProtocolVersion::TLSv1_3`).
    pub const fn protocol_version(&self) -> ProtocolVersion {
        self.protocol_version
    }

    /// Handshake kind (always `HandshakeKind::Full`).
    pub const fn handshake_kind(&self) -> HandshakeKind {
        self.handshake_kind
    }

    /// Negotiated key exchange group (always `NamedGroup::X25519MLKEM768`).
    pub const fn key_exchange_group(&self) -> NamedGroup {
        self.key_exchange_group
    }

    /// Negotiated 256-bit TLS 1.3 AEAD cipher suite.
    pub const fn cipher_suite(&self) -> QuicNegotiatedSuite {
        self.cipher_suite
    }

    /// Negotiated ALPN protocol (always `QuicAlpn::H3`).
    pub const fn alpn(&self) -> QuicAlpn {
        self.alpn
    }

    /// Authenticated peer role (`LeafRole::Server` on client, `LeafRole::Client` on server).
    pub const fn peer_role(&self) -> LeafRole {
        self.peer_role
    }

    /// The exact single unsigned RFC 9925 leaf certificate presented by the peer.
    pub fn peer_leaf_der(&self) -> &CertificateDer<'static> {
        &self.peer_leaf_der
    }

    /// The peer's proven canonical identity (format, strategy, algorithm, SPKI).
    pub fn peer_identity(&self) -> &CanonicalIdentity {
        &self.peer_identity
    }

    /// The full 32-byte BLAKE3-256 canonical identity fingerprint of the peer.
    pub fn peer_fingerprint(&self) -> Fingerprint {
        self.peer_identity.fingerprint()
    }

    /// The TLS 1.3 `CertificateVerify` signature scheme bound to `peer_identity`
    /// and proven during this completed full handshake.
    pub const fn proof_scheme(&self) -> SignatureScheme {
        self.proof_scheme
    }

    /// Authoritative enrolment token from the client leaf's `CommonName`, if
    /// present. Always `None` when `peer_role() == LeafRole::Server`.
    pub fn enrollment_token(&self) -> Option<&InviteToken> {
        self.enrollment_token.as_ref()
    }

    /// QUIC connections never carry a host-only WSL assertion.
    pub const fn arrived_via_wsl(&self) -> bool {
        false
    }

    /// Early data / 0-RTT is always disabled on Shaman QUIC connections.
    pub const fn zero_rtt_used(&self) -> bool {
        false
    }

    /// Resumption tickets are always zero on Shaman QUIC connections.
    pub const fn tickets_received(&self) -> u32 {
        0
    }
}

impl fmt::Debug for CompletedQuicTlsFacts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletedQuicTlsFacts")
            .field("protocol_version", &self.protocol_version)
            .field("handshake_kind", &self.handshake_kind)
            .field("key_exchange_group", &self.key_exchange_group)
            .field("cipher_suite", &self.cipher_suite)
            .field("alpn", &self.alpn)
            .field("peer_role", &self.peer_role)
            .field("peer_fingerprint", &self.peer_identity.fingerprint())
            .field("peer_kind", &self.peer_identity.kind())
            .field("proof_scheme", &self.proof_scheme)
            .field("has_enrollment_token", &self.enrollment_token.is_some())
            .field("arrived_via_wsl", &self.arrived_via_wsl())
            .finish()
    }
}

/// Client-side immutable completed facts for an authenticated Serving Server
/// whose full 32-byte canonical pin matched.
#[derive(Clone, Debug, PartialEq)]
pub struct CompletedQuicServerFacts(CompletedQuicTlsFacts);

impl CompletedQuicServerFacts {
    pub fn facts(&self) -> &CompletedQuicTlsFacts {
        &self.0
    }

    pub fn identity(&self) -> &CanonicalIdentity {
        self.0.peer_identity()
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.0.peer_fingerprint()
    }

    pub const fn cipher_suite(&self) -> QuicNegotiatedSuite {
        self.0.cipher_suite()
    }

    pub const fn key_exchange_group(&self) -> NamedGroup {
        self.0.key_exchange_group()
    }

    pub const fn protocol_version(&self) -> ProtocolVersion {
        self.0.protocol_version()
    }

    pub const fn handshake_kind(&self) -> HandshakeKind {
        self.0.handshake_kind()
    }

    pub const fn alpn(&self) -> QuicAlpn {
        self.0.alpn()
    }

    pub const fn proof_scheme(&self) -> SignatureScheme {
        self.0.proof_scheme()
    }

    pub fn leaf_der(&self) -> &CertificateDer<'static> {
        self.0.peer_leaf_der()
    }

    pub const fn arrived_via_wsl(&self) -> bool {
        false
    }
}

/// Server-side immutable completed facts for an authenticated Peer client.
#[derive(Clone, Debug, PartialEq)]
pub struct CompletedQuicPeerFacts(CompletedQuicTlsFacts);

impl CompletedQuicPeerFacts {
    pub fn facts(&self) -> &CompletedQuicTlsFacts {
        &self.0
    }

    pub fn identity(&self) -> &CanonicalIdentity {
        self.0.peer_identity()
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.0.peer_fingerprint()
    }

    pub fn enrollment_token(&self) -> Option<&InviteToken> {
        self.0.enrollment_token()
    }

    pub const fn cipher_suite(&self) -> QuicNegotiatedSuite {
        self.0.cipher_suite()
    }

    pub const fn key_exchange_group(&self) -> NamedGroup {
        self.0.key_exchange_group()
    }

    pub const fn protocol_version(&self) -> ProtocolVersion {
        self.0.protocol_version()
    }

    pub const fn handshake_kind(&self) -> HandshakeKind {
        self.0.handshake_kind()
    }

    pub const fn alpn(&self) -> QuicAlpn {
        self.0.alpn()
    }

    pub const fn proof_scheme(&self) -> SignatureScheme {
        self.0.proof_scheme()
    }

    pub fn leaf_der(&self) -> &CertificateDer<'static> {
        self.0.peer_leaf_der()
    }

    pub const fn arrived_via_wsl(&self) -> bool {
        false
    }
}

/// Extracts and validates immutable completed connection facts directly from
/// THIS `rustls::quic::Connection`, without reading any shared verifier state.
pub fn extract_completed_facts_from_rustls_quic(
    conn: &RustlsQuicConnection,
    expected_server_pin: Option<&Fingerprint>,
) -> Result<CompletedQuicTlsFacts, QuicConnectionAuthError> {
    if conn.is_handshaking() {
        return Err(QuicConnectionAuthError::HandshakeIncomplete);
    }
    if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
        return Err(QuicConnectionAuthError::NotTls13);
    }
    if conn.handshake_kind() != Some(HandshakeKind::Full) {
        return Err(QuicConnectionAuthError::NotFreshHandshake);
    }
    if conn.zero_rtt_keys().is_some() {
        return Err(QuicConnectionAuthError::EarlyDataActive);
    }
    let peer_role = match conn {
        RustlsQuicConnection::Client(client) => {
            if client.is_early_data_accepted() {
                return Err(QuicConnectionAuthError::EarlyDataActive);
            }
            let tickets = client.tls13_tickets_received();
            if tickets != 0 {
                return Err(QuicConnectionAuthError::UnexpectedResumptionTicket { count: tickets });
            }
            LeafRole::Server
        }
        RustlsQuicConnection::Server(_) => LeafRole::Client,
    };

    if conn.negotiated_key_exchange_group().map(|g| g.name()) != Some(NamedGroup::X25519MLKEM768) {
        return Err(QuicConnectionAuthError::NotX25519MlKem768);
    }

    let raw_suite = conn.negotiated_cipher_suite().map(|cs| cs.suite());
    let cipher_suite = raw_suite
        .and_then(QuicNegotiatedSuite::from_rustls)
        .ok_or(QuicConnectionAuthError::DisallowedCipherSuite(raw_suite))?;

    let alpn = match conn.alpn_protocol() {
        Some(H3_ALPN) => QuicAlpn::H3,
        other => {
            return Err(QuicConnectionAuthError::InvalidAlpn(
                other.map(<[u8]>::to_vec),
            ));
        }
    };

    let Some(certs) = conn.peer_certificates() else {
        return Err(QuicConnectionAuthError::MissingPeerLeaf);
    };
    let Some((leaf, intermediates)) = certs.split_first() else {
        return Err(QuicConnectionAuthError::MissingPeerLeaf);
    };
    let parsed = parse_unsigned_leaf(leaf, intermediates, peer_role)
        .map_err(QuicConnectionAuthError::InvalidPeerLeaf)?;

    if peer_role == LeafRole::Server {
        if parsed.enrollment_token.is_some() {
            return Err(QuicConnectionAuthError::ServerLeafCarriedEnrollmentToken);
        }
        if let Some(expected_pin) = expected_server_pin
            && let Err(AuthError::WrongPin { expected, actual }) =
                parsed.identity.check_pin(expected_pin)
        {
            return Err(QuicConnectionAuthError::WrongServerPin { expected, actual });
        }
    }

    let raw_scheme = parsed.identity.tls_scheme();
    let proof_scheme = rustls_signature_scheme(raw_scheme);
    if !PQ_SIGNATURE_SCHEMES.contains(&proof_scheme) {
        return Err(QuicConnectionAuthError::UnsupportedProofScheme(
            raw_scheme.to_u16(),
        ));
    }

    Ok(CompletedQuicTlsFacts {
        protocol_version: ProtocolVersion::TLSv1_3,
        handshake_kind: HandshakeKind::Full,
        key_exchange_group: NamedGroup::X25519MLKEM768,
        cipher_suite,
        alpn,
        peer_role,
        peer_leaf_der: leaf.clone().into_owned(),
        peer_identity: parsed.identity,
        proof_scheme,
        enrollment_token: parsed.enrollment_token,
    })
}

/// Extracts immutable completed facts for an authenticated Serving Server from
/// a completed `noq::Connection`, re-checking role, whole 32-byte pin, and
/// token absence.
pub fn extract_completed_server_facts(
    conn: &noq::Connection,
    expected_pin: &Fingerprint,
) -> Result<CompletedQuicServerFacts, QuicConnectionAuthError> {
    let raw = conn
        .peer_identity()
        .ok_or(QuicConnectionAuthError::MissingSessionFacts)?;
    let facts = *raw
        .downcast::<Result<CompletedQuicTlsFacts, QuicConnectionAuthError>>()
        .map_err(|_| QuicConnectionAuthError::MissingSessionFacts)?;
    let facts = facts?;
    if facts.peer_role() != LeafRole::Server {
        return Err(QuicConnectionAuthError::UnexpectedPeerRole {
            expected: LeafRole::Server,
            actual: facts.peer_role(),
        });
    }
    if facts.enrollment_token().is_some() {
        return Err(QuicConnectionAuthError::ServerLeafCarriedEnrollmentToken);
    }
    if let Err(AuthError::WrongPin { expected, actual }) =
        facts.peer_identity().check_pin(expected_pin)
    {
        return Err(QuicConnectionAuthError::WrongServerPin { expected, actual });
    }
    Ok(CompletedQuicServerFacts(facts))
}

/// Extracts immutable completed facts for an authenticated Peer client from a
/// completed `noq::Connection` on the Serving Server.
pub fn extract_completed_peer_facts(
    conn: &noq::Connection,
) -> Result<CompletedQuicPeerFacts, QuicConnectionAuthError> {
    let raw = conn
        .peer_identity()
        .ok_or(QuicConnectionAuthError::MissingSessionFacts)?;
    let facts = *raw
        .downcast::<Result<CompletedQuicTlsFacts, QuicConnectionAuthError>>()
        .map_err(|_| QuicConnectionAuthError::MissingSessionFacts)?;
    let facts = facts?;
    if facts.peer_role() != LeafRole::Client {
        return Err(QuicConnectionAuthError::UnexpectedPeerRole {
            expected: LeafRole::Client,
            actual: facts.peer_role(),
        });
    }
    Ok(CompletedQuicPeerFacts(facts))
}
