//! Post-quantum mutual TLS 1.3 signing, certificate verifiers, config builders,
//! and typed authenticated connection extractors (ADR-0108, ADR-0115, ADR-0117).
//!
//! Enforces:
//! - TLS 1.3 only, 256-bit AEAD suites only, `X25519MLKEM768` key exchange only
//!   (no classical fallback or retry).
//! - Mandatory fresh mutual authentication (`client_auth_mandatory = true`,
//!   no resumption, zero TLS 1.3 tickets, zero early data).
//! - Single RFC 9925 unsigned leaf (`<= 4096` DER bytes) on both roles carrying
//!   the mandatory critical Shaman extension.
//! - Client verifies serving pin, `CertificateVerify`, and `Finished` before
//!   sending its leaf or disclosing any enrolment token.
//! - Server checks leaf bounds, identity validity, and peer/revocation/invite
//!   eligibility before expensive client signature verification.

use std::{
    fmt,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, DistinguishedName,
    Error as TlsError, HandshakeKind, NamedGroup, ProtocolVersion, ServerConfig, ServerConnection,
    SignatureAlgorithm, SignatureScheme,
    client::{
        ResolvesClientCert, Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime},
    server::{
        ClientHello, NoServerSessionStorage, ResolvesServerCert,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{CanonicalIdentity, DecodeError, Fingerprint, IdentitySigner, VerifyError};
use shaman_tls::{PQ_SIGNATURE_SCHEMES, pq_pairing_provider, rustls_signature_scheme};

use super::leaf::{LeafError, LeafRole, build_client_leaf, build_server_leaf, parse_unsigned_leaf};
use crate::{MULTIPLEXED, invite_v2::InviteToken};

/// Structured failure class from peer authentication during a PQ mTLS handshake.
///
/// Separates unsupported future/legacy identities, structurally damaged leaves,
/// wrong pins, ineligible peers, and failed cryptographic proofs so diagnostics
/// never conflate unsupported identities with invalid proofs (ADR-0115).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerAuthFailure {
    /// Well-formed leaf declaring an unsupported format, strategy, algorithm, or combination.
    Unsupported(DecodeError),
    /// Oversized, chained, non-RFC-9925, malformed DER, bad extension, or damaged key.
    Damaged(LeafError),
    /// Valid identity whose full 32-byte fingerprint did not match the expected pin.
    WrongPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
    /// Valid identity that is not an enrolled peer, revoked tombstone, or eligible invite presenter.
    NotEligible,
    /// Identity and pin/eligibility matched, but `CertificateVerify` proof failed.
    FailedProof(VerifyError),
}

impl fmt::Display for PeerAuthFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(err) => write!(f, "unsupported peer identity: {err}"),
            Self::Damaged(err) => write!(f, "damaged peer leaf: {err}"),
            Self::WrongPin { expected, actual } => {
                write!(
                    f,
                    "wrong peer identity pin: expected {expected}, got {actual}"
                )
            }
            Self::NotEligible => f.write_str("peer identity is not eligible"),
            Self::FailedProof(err) => write!(f, "peer identity proof failed: {err}"),
        }
    }
}

impl std::error::Error for PeerAuthFailure {}

impl From<LeafError> for PeerAuthFailure {
    fn from(err: LeafError) -> Self {
        match err {
            LeafError::UnsupportedIdentity(decode) => Self::Unsupported(decode),
            other => Self::Damaged(other),
        }
    }
}

fn leaf_error_to_tls(err: LeafError) -> TlsError {
    match err {
        LeafError::UnsupportedIdentity(_) => {
            TlsError::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
        }
        _ => TlsError::InvalidCertificate(CertificateError::BadEncoding),
    }
}

/// Adapts a [`shaman_identity::IdentitySigner`] to `rustls::sign::SigningKey`
/// and `rustls::sign::Signer`, signing exclusively with the single TLS 1.3
/// signature scheme bound to the signer's canonical identity.
#[derive(Clone, Debug)]
struct PqTlsSigningKey(IdentitySigner);

impl rustls::sign::SigningKey for PqTlsSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        let scheme = rustls_signature_scheme(self.0.tls_scheme());
        offered
            .contains(&scheme)
            .then(|| Box::new(self.clone()) as Box<dyn rustls::sign::Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::Unknown(0)
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(self.0.identity().spki_der()))
    }
}

impl rustls::sign::Signer for PqTlsSigningKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, TlsError> {
        self.0
            .sign(message)
            .map_err(|err| TlsError::General(err.to_string()))
    }

    fn scheme(&self) -> SignatureScheme {
        rustls_signature_scheme(self.0.tls_scheme())
    }
}

/// Builds a `rustls` [`CertifiedKey`] carrying a single RFC 9925 unsigned leaf
/// for a Serving Server backed by `signer`.
pub fn certified_server_leaf(signer: &IdentitySigner) -> Arc<CertifiedKey> {
    let leaf = build_server_leaf(signer.identity());
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(PqTlsSigningKey(signer.clone())),
    ))
}

/// Builds a `rustls` [`CertifiedKey`] carrying a single RFC 9925 unsigned leaf
/// for a Peer client backed by `signer` (carrying `enrollment_token` in its
/// CommonName only during enrolment).
pub fn certified_client_leaf(
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
) -> Arc<CertifiedKey> {
    let leaf = build_client_leaf(signer.identity(), enrollment_token);
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(PqTlsSigningKey(signer.clone())),
    ))
}

/// Builds a `rustls` [`CertifiedKey`] from an explicit leaf certificate and
/// `signer`, for negative tests that substitute or tamper with the presented leaf.
#[cfg(any(test, feature = "test-support"))]
pub fn certified_custom_leaf(
    leaf: CertificateDer<'static>,
    signer: &IdentitySigner,
) -> Arc<CertifiedKey> {
    Arc::new(CertifiedKey::new(
        vec![leaf],
        Arc::new(PqTlsSigningKey(signer.clone())),
    ))
}

/// Server certificate resolver that resolves a Serving identity only when the
/// client offered HTTP/2 (`h2`) ALPN, matching carried Relay connection rules.
#[derive(Debug)]
struct MultiplexedServerCert(Arc<CertifiedKey>);

impl ResolvesServerCert for MultiplexedServerCert {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let multiplexed = client_hello
            .alpn()
            .is_some_and(|mut protocols| protocols.any(|protocol| protocol == MULTIPLEXED));
        multiplexed.then(|| self.0.clone())
    }
}

/// Client-side `ServerCertVerifier` pinning a Serving Server's full 32-byte
/// canonical identity fingerprint over RFC 9925 unsigned leaves.
pub struct PqPinnedServerVerifier {
    expected_pin: Fingerprint,
    last_failure: StdMutex<Option<PeerAuthFailure>>,
    wrong_pin_rejections: AtomicU64,
    verified_identity: StdMutex<Option<CanonicalIdentity>>,
    cert_verified_count: AtomicU64,
    sig_verified_count: AtomicU64,
}

impl PqPinnedServerVerifier {
    /// Creates a verifier pinning `expected_pin`.
    pub fn new(expected_pin: Fingerprint) -> Self {
        Self {
            expected_pin,
            last_failure: StdMutex::new(None),
            wrong_pin_rejections: AtomicU64::new(0),
            verified_identity: StdMutex::new(None),
            cert_verified_count: AtomicU64::new(0),
            sig_verified_count: AtomicU64::new(0),
        }
    }

    /// The pinned full 32-byte serving fingerprint.
    pub const fn expected_pin(&self) -> Fingerprint {
        self.expected_pin
    }

    /// The most recent structured authentication failure, if any.
    pub fn last_failure(&self) -> Option<PeerAuthFailure> {
        self.last_failure
            .lock()
            .expect("verifier failure lock is not poisoned")
            .clone()
    }

    /// How many times a server presented a valid identity with a different pin.
    pub fn wrong_pin_rejections(&self) -> u64 {
        self.wrong_pin_rejections.load(Ordering::Acquire)
    }

    /// The verified serving [`CanonicalIdentity`] from the last successful
    /// `CertificateVerify`, if any.
    pub fn verified_identity(&self) -> Option<CanonicalIdentity> {
        self.verified_identity
            .lock()
            .expect("verified identity lock is not poisoned")
            .clone()
    }

    /// How many times `verify_server_cert` succeeded.
    pub fn cert_verified_count(&self) -> u64 {
        self.cert_verified_count.load(Ordering::Acquire)
    }

    /// How many times `verify_tls13_signature` succeeded.
    pub fn sig_verified_count(&self) -> u64 {
        self.sig_verified_count.load(Ordering::Acquire)
    }

    fn record_failure(&self, failure: PeerAuthFailure) {
        *self
            .last_failure
            .lock()
            .expect("verifier failure lock is not poisoned") = Some(failure);
    }
}

impl fmt::Debug for PqPinnedServerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PqPinnedServerVerifier")
            .field("expected_pin", &self.expected_pin)
            .finish()
    }
}

impl ServerCertVerifier for PqPinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let parsed = match parse_unsigned_leaf(end_entity, intermediates, LeafRole::Server) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(&self.expected_pin)
        {
            self.wrong_pin_rejections.fetch_add(1, Ordering::AcqRel);
            self.record_failure(PeerAuthFailure::WrongPin { expected, actual });
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        self.cert_verified_count.fetch_add(1, Ordering::AcqRel);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.3 is required".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let parsed = match parse_unsigned_leaf(cert, &[], LeafRole::Server) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(&self.expected_pin)
        {
            self.wrong_pin_rejections.fetch_add(1, Ordering::AcqRel);
            self.record_failure(PeerAuthFailure::WrongPin { expected, actual });
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        if let Err(err) =
            parsed
                .identity
                .verify_with_tls_scheme(u16::from(dss.scheme), message, dss.signature())
        {
            self.record_failure(PeerAuthFailure::FailedProof(err));
            return Err(TlsError::InvalidCertificate(CertificateError::BadSignature));
        }
        *self
            .verified_identity
            .lock()
            .expect("verified identity lock is not poisoned") = Some(parsed.identity);
        self.sig_verified_count.fetch_add(1, Ordering::AcqRel);
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        PQ_SIGNATURE_SCHEMES.to_vec()
    }
}

/// Server-side pre-proof eligibility policy evaluated during `verify_client_cert`,
/// BEFORE expensive post-quantum client signature verification.
///
/// Eligibility grants nothing on its own; all application access and durable
/// changes remain gated on completed TLS proof and post-handshake checks.
pub trait ClientEligibility: Send + Sync + fmt::Debug {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        enrollment_token: Option<&InviteToken>,
    ) -> bool;
}

/// Server-side `ClientCertVerifier` enforcing mandatory mutual TLS 1.3 with
/// single RFC 9925 unsigned client leaves, pre-proof eligibility checks, and
/// post-quantum `CertificateVerify` verification.
pub struct PqClientVerifier {
    eligibility: Arc<dyn ClientEligibility>,
    last_failure: StdMutex<Option<PeerAuthFailure>>,
    eligibility_checks: AtomicU64,
    signature_verifications: AtomicU64,
}

impl PqClientVerifier {
    pub fn new(eligibility: Arc<dyn ClientEligibility>) -> Self {
        Self {
            eligibility,
            last_failure: StdMutex::new(None),
            eligibility_checks: AtomicU64::new(0),
            signature_verifications: AtomicU64::new(0),
        }
    }

    /// The most recent structured authentication failure, if any.
    pub fn last_failure(&self) -> Option<PeerAuthFailure> {
        self.last_failure
            .lock()
            .expect("verifier failure lock is not poisoned")
            .clone()
    }

    /// How many times `verify_client_cert` checked eligibility.
    pub fn eligibility_checks(&self) -> u64 {
        self.eligibility_checks.load(Ordering::Acquire)
    }

    /// How many times `verify_tls13_signature` ran expensive client verification.
    pub fn signature_verifications(&self) -> u64 {
        self.signature_verifications.load(Ordering::Acquire)
    }

    fn record_failure(&self, failure: PeerAuthFailure) {
        *self
            .last_failure
            .lock()
            .expect("verifier failure lock is not poisoned") = Some(failure);
    }
}

impl fmt::Debug for PqClientVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PqClientVerifier")
            .field("eligibility", &self.eligibility)
            .finish()
    }
}

impl ClientCertVerifier for PqClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        let parsed = match parse_unsigned_leaf(end_entity, intermediates, LeafRole::Client) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        self.eligibility_checks.fetch_add(1, Ordering::AcqRel);
        if !self
            .eligibility
            .is_eligible(&parsed.identity, parsed.enrollment_token.as_ref())
        {
            self.record_failure(PeerAuthFailure::NotEligible);
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.3 is required".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.signature_verifications.fetch_add(1, Ordering::AcqRel);
        let parsed = match parse_unsigned_leaf(cert, &[], LeafRole::Client) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(PeerAuthFailure::from(err));
                return Err(leaf_error_to_tls(err));
            }
        };
        if let Err(err) =
            parsed
                .identity
                .verify_with_tls_scheme(u16::from(dss.scheme), message, dss.signature())
        {
            self.record_failure(PeerAuthFailure::FailedProof(err));
            return Err(TlsError::InvalidCertificate(CertificateError::BadSignature));
        }
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        PQ_SIGNATURE_SCHEMES.to_vec()
    }
}

/// Client-side PQ mTLS configuration paired with its verifier for structured
/// diagnostics.
#[derive(Clone)]
pub struct PqClientTls {
    pub config: Arc<ClientConfig>,
    pub verifier: Arc<PqPinnedServerVerifier>,
}

/// Server-side PQ mTLS configuration paired with its verifier for structured
/// diagnostics.
#[derive(Clone)]
pub struct PqServerTls {
    pub config: Arc<ServerConfig>,
    pub verifier: Arc<PqClientVerifier>,
}

/// Builds a fresh-mTLS TLS 1.3 `ClientConfig` pinning `expected_pin`, using
/// `X25519MLKEM768` alone with resumption, early data, and SNI disabled.
pub fn pq_client_config(
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<PqClientTls> {
    let resolver: Arc<dyn ResolvesClientCert> = Arc::new(SingleCertAndKey::from(
        certified_client_leaf(signer, enrollment_token),
    ));
    pq_client_config_with_resolver(expected_pin, resolver, alpn_protocols)
}

/// Builds a fresh-mTLS TLS 1.3 `ClientConfig` with an explicit
/// [`ResolvesClientCert`], used by tests to observe client certificate
/// resolution (for example, asserting zero token disclosure on wrong pin or
/// `Finished` failure) without duplicating TLS policy.
pub fn pq_client_config_with_resolver(
    expected_pin: Fingerprint,
    resolver: Arc<dyn ResolvesClientCert>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<PqClientTls> {
    let verifier = Arc::new(PqPinnedServerVerifier::new(expected_pin));
    let mut tls = ClientConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("choose PQ pairing client TLS 1.3 version")?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_client_cert_resolver(resolver);
    tls.resumption = Resumption::disabled();
    tls.enable_early_data = false;
    tls.enable_sni = false;
    tls.alpn_protocols = alpn_protocols;
    Ok(PqClientTls {
        config: Arc::new(tls),
        verifier,
    })
}

/// Builds a fresh-mTLS TLS 1.3 `ServerConfig` proving `signer`, requiring
/// mandatory client authentication over `X25519MLKEM768` alone with zero
/// session storage, zero TLS 1.3 tickets, and zero early data (ADR-0108,
/// ADR-0115).
pub fn pq_server_config(
    signer: &IdentitySigner,
    eligibility: Arc<dyn ClientEligibility>,
    alpn_protocols: Vec<Vec<u8>>,
    require_multiplexed_alpn: bool,
) -> Result<PqServerTls> {
    let certified = certified_server_leaf(signer);
    let cert_resolver: Arc<dyn ResolvesServerCert> = if require_multiplexed_alpn {
        Arc::new(MultiplexedServerCert(certified))
    } else {
        Arc::new(SingleCertAndKey::from(certified))
    };
    pq_server_config_with_resolver(cert_resolver, eligibility, alpn_protocols)
}

/// Builds a fresh-mTLS TLS 1.3 `ServerConfig` with an explicit server
/// certificate resolver (for negative leaf/declaration tests).
pub fn pq_server_config_with_resolver(
    cert_resolver: Arc<dyn ResolvesServerCert>,
    eligibility: Arc<dyn ClientEligibility>,
    alpn_protocols: Vec<Vec<u8>>,
) -> Result<PqServerTls> {
    let verifier = Arc::new(PqClientVerifier::new(eligibility));
    let mut tls = ServerConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("choose PQ pairing server TLS 1.3 version")?
        .with_client_cert_verifier(verifier.clone())
        .with_cert_resolver(cert_resolver);
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    tls.max_early_data_size = 0;
    tls.alpn_protocols = alpn_protocols;
    Ok(PqServerTls {
        config: Arc::new(tls),
        verifier,
    })
}

/// Why a completed TLS connection failed post-handshake invariant verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionAuthError {
    HandshakeIncomplete,
    NotTls13,
    NotX25519MlKem768,
    NotFreshHandshake,
    MissingPeerLeaf,
    InvalidPeerLeaf(LeafError),
    WrongServerPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
}

impl fmt::Display for ConnectionAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HandshakeIncomplete => f.write_str("TLS handshake is not complete"),
            Self::NotTls13 => f.write_str("connection did not negotiate TLS 1.3"),
            Self::NotX25519MlKem768 => f.write_str("connection did not negotiate X25519MLKEM768"),
            Self::NotFreshHandshake => {
                f.write_str("connection did not complete a fresh non-resumed handshake")
            }
            Self::MissingPeerLeaf => f.write_str("connection has no peer leaf certificate"),
            Self::InvalidPeerLeaf(err) => write!(f, "invalid peer leaf on connection: {err}"),
            Self::WrongServerPin { expected, actual } => {
                write!(f, "server pin mismatch: expected {expected}, got {actual}")
            }
        }
    }
}

impl std::error::Error for ConnectionAuthError {}

/// Typed, freshly authenticated client connection carried into Serving routes
/// (including `Prepare` and `Commit`).
///
/// Can only be constructed from a completed TLS 1.3 `ServerConnection` that
/// negotiated `X25519MLKEM768` on a full (non-resumed) handshake and proved a
/// single RFC 9925 unsigned client leaf. Carries the ONLY authoritative
/// enrolment token (from the client leaf's CommonName).
#[derive(Clone)]
pub struct AuthenticatedPeerConnection {
    identity: CanonicalIdentity,
    enrollment_token: Option<InviteToken>,
    arrived_via_wsl: bool,
}

impl AuthenticatedPeerConnection {
    /// Extracts the proven peer identity and optional enrolment token from a
    /// completed `ServerConnection`, re-checking every TLS 1.3 / KEM / fresh /
    /// leaf invariant as defense in depth.
    pub fn from_server_connection(
        conn: &ServerConnection,
        arrived_via_wsl: bool,
    ) -> Result<Self, ConnectionAuthError> {
        if conn.is_handshaking() {
            return Err(ConnectionAuthError::HandshakeIncomplete);
        }
        if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
            return Err(ConnectionAuthError::NotTls13);
        }
        if conn.negotiated_key_exchange_group().map(|g| g.name())
            != Some(NamedGroup::X25519MLKEM768)
        {
            return Err(ConnectionAuthError::NotX25519MlKem768);
        }
        if conn.handshake_kind() != Some(HandshakeKind::Full) {
            return Err(ConnectionAuthError::NotFreshHandshake);
        }
        let Some(certs) = conn.peer_certificates() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let Some((leaf, intermediates)) = certs.split_first() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let parsed = parse_unsigned_leaf(leaf, intermediates, LeafRole::Client)
            .map_err(ConnectionAuthError::InvalidPeerLeaf)?;
        Ok(Self {
            identity: parsed.identity,
            enrollment_token: parsed.enrollment_token,
            arrived_via_wsl,
        })
    }

    /// The proven canonical identity of the connected peer.
    pub fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    /// The full 32-byte BLAKE3-256 fingerprint of the proven peer.
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint()
    }

    /// The authoritative enrolment token from the client leaf's CommonName,
    /// if this connection presented an enrolment leaf.
    pub fn enrollment_token(&self) -> Option<&InviteToken> {
        self.enrollment_token.as_ref()
    }

    /// Whether this connection arrived over the host-only WSL transport.
    pub fn arrived_via_wsl(&self) -> bool {
        self.arrived_via_wsl
    }
}

impl fmt::Debug for AuthenticatedPeerConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticatedPeerConnection")
            .field("identity", &self.identity)
            .field("has_enrollment_token", &self.enrollment_token.is_some())
            .field("arrived_via_wsl", &self.arrived_via_wsl)
            .finish()
    }
}

/// Typed, freshly authenticated server connection extracted on the redeeming
/// (client) side after verifying the pinned Serving Server.
#[derive(Clone, Debug)]
pub struct AuthenticatedServerConnection {
    identity: CanonicalIdentity,
}

impl AuthenticatedServerConnection {
    /// Extracts the proven serving identity from a completed `ClientConnection`,
    /// re-checking TLS 1.3, `X25519MLKEM768`, fresh handshake, single RFC 9925
    /// server leaf, and exact 32-byte pin match.
    pub fn from_client_connection(
        conn: &ClientConnection,
        expected_pin: &Fingerprint,
    ) -> Result<Self, ConnectionAuthError> {
        if conn.is_handshaking() {
            return Err(ConnectionAuthError::HandshakeIncomplete);
        }
        if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
            return Err(ConnectionAuthError::NotTls13);
        }
        if conn.negotiated_key_exchange_group().map(|g| g.name())
            != Some(NamedGroup::X25519MLKEM768)
        {
            return Err(ConnectionAuthError::NotX25519MlKem768);
        }
        if conn.handshake_kind() != Some(HandshakeKind::Full) {
            return Err(ConnectionAuthError::NotFreshHandshake);
        }
        let Some(certs) = conn.peer_certificates() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let Some((leaf, intermediates)) = certs.split_first() else {
            return Err(ConnectionAuthError::MissingPeerLeaf);
        };
        let parsed = parse_unsigned_leaf(leaf, intermediates, LeafRole::Server)
            .map_err(ConnectionAuthError::InvalidPeerLeaf)?;
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(expected_pin)
        {
            return Err(ConnectionAuthError::WrongServerPin { expected, actual });
        }
        Ok(Self {
            identity: parsed.identity,
        })
    }

    /// The proven canonical identity of the Serving Server (including its
    /// declared strategy and algorithm for offline details).
    pub fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    /// The full 32-byte BLAKE3-256 fingerprint of the Serving Server.
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity.fingerprint()
    }
}
