//! Isolated mutual TLS 1.3 verification channel for `shaman-interactive/1`
//! (ADR-0115, ADR-0118, #1126, #1143).
//!
//! Enforces strict channel isolation:
//! - Dedicated ALPN `shaman-interactive/1` alone (no `h2`, no `http/1.1`, no
//!   application routes, no enrolment, no multiplexing).
//! - Fresh mutual TLS 1.3 with `X25519MLKEM768` and 256-bit AEAD suites alone
//!   (no resumption, tickets, PSK, early data, SNI, or post-handshake auth).
//! - Single RFC 9925 unsigned leaf on each side with NO enrolment token in
//!   either leaf.
//! - Rejects self-pairing (`D_pin == L_pin`) on both sides before signature
//!   verification and post-handshake.
//! - Exports one 32-byte RFC 9266 `EXPORTER-Channel-Binding` (empty context)
//!   per completed handshake.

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
    SignatureScheme,
    client::{ResolvesClientCert, Resumption},
    pki_types::{CertificateDer, UnixTime},
    server::{
        ClientHello, NoServerSessionStorage, ResolvesServerCert,
        danger::{ClientCertVerified, ClientCertVerifier},
    },
    sign::{CertifiedKey, SingleCertAndKey},
};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentitySigner};
use shaman_tls::{PQ_SIGNATURE_SCHEMES, pq_pairing_provider};

use super::codec::{ChannelBinding, EXPORTER_LABEL, EXPORTER_LEN, INTERACTIVE_ALPN};
use crate::pq::{
    LeafError, LeafRole, PeerAuthFailure, PqPinnedServerVerifier, certified_client_leaf,
    certified_server_leaf, parse_unsigned_leaf,
};

/// Pre-proof handshake admission decision on `D` (evaluated during
/// `verify_client_cert` BEFORE expensive post-quantum signature verification,
/// without spending any attempt).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InteractiveAdmission {
    /// Admit to `CertificateVerify`; atomic attempt claim happens only after
    /// mutual proof and `Finished` complete.
    Admit,
    /// Local `interactive_pairing` setting is disabled.
    FeatureDisabled,
    /// No unclaimed attempt is currently open for this offered relay.
    NoLiveAttempt,
}

/// Server-side pre-proof policy checked before expensive client PQ signature
/// verification on the `shaman-interactive/1` channel.
pub trait InteractivePreProofPolicy: Send + Sync + fmt::Debug {
    fn check_admission(&self, client_identity: &CanonicalIdentity) -> InteractiveAdmission;
}

/// Structured failure recorded by [`InteractiveClientVerifier`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InteractiveAuthFailure {
    /// Underlying leaf/identity/signature authentication failure.
    Peer(PeerAuthFailure),
    /// Client leaf carried an enrolment token, which is forbidden on
    /// `shaman-interactive/1`.
    EnrollmentTokenNotAllowed,
    /// Client presented the Serving Server's own identity (`D_pin == L_pin`).
    SelfPairingNotAllowed,
    /// Local `interactive_pairing` setting is off.
    FeatureDisabled,
    /// No unclaimed interactive attempt is open for this offered relay.
    NoLiveAttempt,
}

impl fmt::Display for InteractiveAuthFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Peer(err) => fmt::Display::fmt(err, f),
            Self::EnrollmentTokenNotAllowed => {
                f.write_str("enrolment token is not allowed on the interactive channel")
            }
            Self::SelfPairingNotAllowed => {
                f.write_str("self-pairing is not allowed on the interactive channel")
            }
            Self::FeatureDisabled => f.write_str("interactive pairing is disabled locally"),
            Self::NoLiveAttempt => {
                f.write_str("no live interactive pairing attempt is open for this relay")
            }
        }
    }
}

impl std::error::Error for InteractiveAuthFailure {}

/// Server certificate resolver that resolves the serving identity ONLY when the
/// client offered the dedicated `shaman-interactive/1` ALPN.
#[derive(Debug)]
struct InteractiveServerCert(Arc<CertifiedKey>);

impl ResolvesServerCert for InteractiveServerCert {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let interactive = client_hello
            .alpn()
            .is_some_and(|mut protocols| protocols.any(|protocol| protocol == INTERACTIVE_ALPN));
        interactive.then(|| self.0.clone())
    }
}

/// Server-side `ClientCertVerifier` dedicated to `shaman-interactive/1`.
///
/// Rejects enrolment tokens in client leaves, self-pairing, disabled local
/// gates, and absent attempts BEFORE running expensive post-quantum signature
/// verification, and never spends an attempt during handshake verification.
pub struct InteractiveClientVerifier {
    server_pin: Fingerprint,
    policy: Arc<dyn InteractivePreProofPolicy>,
    last_failure: StdMutex<Option<InteractiveAuthFailure>>,
    admission_checks: AtomicU64,
    signature_verifications: AtomicU64,
}

impl InteractiveClientVerifier {
    pub fn new(server_pin: Fingerprint, policy: Arc<dyn InteractivePreProofPolicy>) -> Self {
        Self {
            server_pin,
            policy,
            last_failure: StdMutex::new(None),
            admission_checks: AtomicU64::new(0),
            signature_verifications: AtomicU64::new(0),
        }
    }

    pub fn last_failure(&self) -> Option<InteractiveAuthFailure> {
        self.last_failure
            .lock()
            .expect("interactive verifier failure lock is not poisoned")
            .clone()
    }

    pub fn admission_checks(&self) -> u64 {
        self.admission_checks.load(Ordering::Acquire)
    }

    pub fn signature_verifications(&self) -> u64 {
        self.signature_verifications.load(Ordering::Acquire)
    }

    fn record_failure(&self, failure: InteractiveAuthFailure) {
        *self
            .last_failure
            .lock()
            .expect("interactive verifier failure lock is not poisoned") = Some(failure);
    }
}

impl fmt::Debug for InteractiveClientVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractiveClientVerifier")
            .field("server_pin", &self.server_pin)
            .field("policy", &self.policy)
            .finish()
    }
}

fn leaf_err_to_tls(err: LeafError) -> TlsError {
    match err {
        LeafError::UnsupportedIdentity(_) => {
            TlsError::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
        }
        _ => TlsError::InvalidCertificate(CertificateError::BadEncoding),
    }
}

impl ClientCertVerifier for InteractiveClientVerifier {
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
                self.record_failure(InteractiveAuthFailure::Peer(PeerAuthFailure::from(err)));
                return Err(leaf_err_to_tls(err));
            }
        };
        if parsed.enrollment_token.is_some() {
            self.record_failure(InteractiveAuthFailure::EnrollmentTokenNotAllowed);
            return Err(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        if parsed.identity.fingerprint() == self.server_pin {
            self.record_failure(InteractiveAuthFailure::SelfPairingNotAllowed);
            return Err(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        self.admission_checks.fetch_add(1, Ordering::AcqRel);
        match self.policy.check_admission(&parsed.identity) {
            InteractiveAdmission::Admit => Ok(ClientCertVerified::assertion()),
            InteractiveAdmission::FeatureDisabled => {
                self.record_failure(InteractiveAuthFailure::FeatureDisabled);
                Err(TlsError::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure,
                ))
            }
            InteractiveAdmission::NoLiveAttempt => {
                self.record_failure(InteractiveAuthFailure::NoLiveAttempt);
                Err(TlsError::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure,
                ))
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.3 is required".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, TlsError> {
        self.signature_verifications.fetch_add(1, Ordering::AcqRel);
        let parsed = match parse_unsigned_leaf(cert, &[], LeafRole::Client) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.record_failure(InteractiveAuthFailure::Peer(PeerAuthFailure::from(err)));
                return Err(leaf_err_to_tls(err));
            }
        };
        if parsed.enrollment_token.is_some() {
            self.record_failure(InteractiveAuthFailure::EnrollmentTokenNotAllowed);
            return Err(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        if parsed.identity.fingerprint() == self.server_pin {
            self.record_failure(InteractiveAuthFailure::SelfPairingNotAllowed);
            return Err(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        if let Err(err) =
            parsed
                .identity
                .verify_with_tls_scheme(u16::from(dss.scheme), message, dss.signature())
        {
            self.record_failure(InteractiveAuthFailure::Peer(PeerAuthFailure::FailedProof(
                err,
            )));
            return Err(TlsError::InvalidCertificate(CertificateError::BadSignature));
        }
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        PQ_SIGNATURE_SCHEMES.to_vec()
    }
}

/// Server-side `shaman-interactive/1` TLS config paired with its verifier.
#[derive(Clone)]
pub struct InteractiveServerTls {
    pub config: Arc<ServerConfig>,
    pub verifier: Arc<InteractiveClientVerifier>,
}

/// Client-side `shaman-interactive/1` TLS config paired with its pinned server verifier.
#[derive(Clone)]
pub struct InteractiveClientTls {
    pub config: Arc<ClientConfig>,
    pub verifier: Arc<PqPinnedServerVerifier>,
}

/// Builds an isolated `shaman-interactive/1` server TLS 1.3 config requiring
/// `X25519MLKEM768`, fresh mandatory mutual auth, unsigned leaves without
/// enrolment tokens, and zero tickets/resumption/early data.
pub fn interactive_server_config(
    signer: &IdentitySigner,
    policy: Arc<dyn InteractivePreProofPolicy>,
) -> Result<InteractiveServerTls> {
    let certified = certified_server_leaf(signer);
    let cert_resolver: Arc<dyn ResolvesServerCert> = Arc::new(InteractiveServerCert(certified));
    let verifier = Arc::new(InteractiveClientVerifier::new(signer.fingerprint(), policy));
    let mut tls = ServerConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .context("choose interactive pairing server TLS 1.3 version")?
        .with_client_cert_verifier(verifier.clone())
        .with_cert_resolver(cert_resolver);
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    tls.max_early_data_size = 0;
    tls.alpn_protocols = vec![INTERACTIVE_ALPN.to_vec()];
    Ok(InteractiveServerTls {
        config: Arc::new(tls),
        verifier,
    })
}

/// Builds an isolated `shaman-interactive/1` client TLS 1.3 config pinning
/// `expected_serving_pin`, rejecting self-pairing before dialing, and
/// presenting an unsigned client leaf with NO enrolment token.
pub fn interactive_client_config(
    expected_serving_pin: Fingerprint,
    signer: &IdentitySigner,
) -> Result<InteractiveClientTls, InteractiveChannelError> {
    if expected_serving_pin == signer.fingerprint() {
        return Err(InteractiveChannelError::SelfPairingNotAllowed);
    }
    let resolver: Arc<dyn ResolvesClientCert> =
        Arc::new(SingleCertAndKey::from(certified_client_leaf(signer, None)));
    interactive_client_config_with_resolver(expected_serving_pin, resolver)
}

/// Builds an isolated `shaman-interactive/1` client TLS 1.3 config with a
/// caller-supplied `ResolvesClientCert` (used by tests to inject negative
/// client leaves such as token-bearing leaves or custom ALPNs).
pub fn interactive_client_config_with_resolver(
    expected_serving_pin: Fingerprint,
    resolver: Arc<dyn ResolvesClientCert>,
) -> Result<InteractiveClientTls, InteractiveChannelError> {
    let verifier = Arc::new(PqPinnedServerVerifier::new(expected_serving_pin));
    let mut tls = ClientConfig::builder_with_provider(pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| InteractiveChannelError::TlsConfigFailed)?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_client_cert_resolver(resolver);
    tls.resumption = Resumption::disabled();
    tls.enable_early_data = false;
    tls.enable_sni = false;
    tls.alpn_protocols = vec![INTERACTIVE_ALPN.to_vec()];
    Ok(InteractiveClientTls {
        config: Arc::new(tls),
        verifier,
    })
}

/// Post-handshake validation failure on an interactive TLS channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InteractiveChannelError {
    TlsConfigFailed,
    HandshakeIncomplete,
    NotTls13,
    NotX25519MlKem768,
    NotFreshHandshake,
    WrongAlpn,
    MissingPeerLeaf,
    InvalidPeerLeaf(LeafError),
    EnrollmentTokenNotAllowed,
    SelfPairingNotAllowed,
    WrongServerPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
    ExporterFailed,
}

impl fmt::Display for InteractiveChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TlsConfigFailed => f.write_str("failed to build interactive TLS configuration"),
            Self::HandshakeIncomplete => f.write_str("interactive TLS handshake is not complete"),
            Self::NotTls13 => f.write_str("interactive connection did not negotiate TLS 1.3"),
            Self::NotX25519MlKem768 => {
                f.write_str("interactive connection did not negotiate X25519MLKEM768")
            }
            Self::NotFreshHandshake => {
                f.write_str("interactive connection did not complete a fresh full handshake")
            }
            Self::WrongAlpn => {
                f.write_str("interactive connection did not negotiate ALPN shaman-interactive/1")
            }
            Self::MissingPeerLeaf => f.write_str("interactive connection has no peer leaf"),
            Self::InvalidPeerLeaf(err) => {
                write!(f, "invalid peer leaf on interactive channel: {err}")
            }
            Self::EnrollmentTokenNotAllowed => {
                f.write_str("enrolment token is not allowed on the interactive channel")
            }
            Self::SelfPairingNotAllowed => {
                f.write_str("self-pairing is not allowed on the interactive channel")
            }
            Self::WrongServerPin { expected, actual } => {
                write!(f, "server pin mismatch: expected {expected}, got {actual}")
            }
            Self::ExporterFailed => {
                f.write_str("failed to export RFC 9266 channel binding from TLS 1.3 connection")
            }
        }
    }
}

impl std::error::Error for InteractiveChannelError {}

/// Verified server-side (`D`) interactive channel metadata extracted after
/// completed fresh PQ mTLS 1.3 over `shaman-interactive/1`.
///
/// Proving possession leaves the client untrusted; this channel permits ONLY
/// the four-frame interactive verification exchange and nothing else.
#[derive(Clone)]
pub struct InteractiveServerChannel {
    desktop_pin: Fingerprint,
    laptop_identity: CanonicalIdentity,
    binding: ChannelBinding,
}

impl InteractiveServerChannel {
    /// Extracts and re-verifies every TLS 1.3 / `X25519MLKEM768` / fresh /
    /// ALPN / no-token / non-self invariant and exports the single 32-byte
    /// RFC 9266 channel binding `B`.
    pub fn from_server_connection(
        conn: &ServerConnection,
        desktop_pin: Fingerprint,
    ) -> Result<Self, InteractiveChannelError> {
        if conn.is_handshaking() {
            return Err(InteractiveChannelError::HandshakeIncomplete);
        }
        if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
            return Err(InteractiveChannelError::NotTls13);
        }
        if conn.negotiated_key_exchange_group().map(|g| g.name())
            != Some(NamedGroup::X25519MLKEM768)
        {
            return Err(InteractiveChannelError::NotX25519MlKem768);
        }
        if conn.handshake_kind() != Some(HandshakeKind::Full) {
            return Err(InteractiveChannelError::NotFreshHandshake);
        }
        if conn.alpn_protocol() != Some(INTERACTIVE_ALPN) {
            return Err(InteractiveChannelError::WrongAlpn);
        }
        let Some(certs) = conn.peer_certificates() else {
            return Err(InteractiveChannelError::MissingPeerLeaf);
        };
        let Some((leaf, intermediates)) = certs.split_first() else {
            return Err(InteractiveChannelError::MissingPeerLeaf);
        };
        let parsed = parse_unsigned_leaf(leaf, intermediates, LeafRole::Client)
            .map_err(InteractiveChannelError::InvalidPeerLeaf)?;
        if parsed.enrollment_token.is_some() {
            return Err(InteractiveChannelError::EnrollmentTokenNotAllowed);
        }
        if parsed.identity.fingerprint() == desktop_pin {
            return Err(InteractiveChannelError::SelfPairingNotAllowed);
        }
        let exported = conn
            .export_keying_material([0_u8; EXPORTER_LEN], EXPORTER_LABEL, Some(&[]))
            .map_err(|_| InteractiveChannelError::ExporterFailed)?;
        Ok(Self {
            desktop_pin,
            laptop_identity: parsed.identity,
            binding: ChannelBinding::from_bytes(exported),
        })
    }

    /// Constructs a synthetic server channel for protocol state-machine tests
    /// that inject a fixed channel binding and stream without a live TLS layer.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        desktop_pin: Fingerprint,
        laptop_identity: CanonicalIdentity,
        binding: ChannelBinding,
    ) -> Result<Self, InteractiveChannelError> {
        if laptop_identity.fingerprint() == desktop_pin {
            return Err(InteractiveChannelError::SelfPairingNotAllowed);
        }
        Ok(Self {
            desktop_pin,
            laptop_identity,
            binding,
        })
    }

    pub const fn desktop_pin(&self) -> Fingerprint {
        self.desktop_pin
    }

    pub fn laptop_identity(&self) -> &CanonicalIdentity {
        &self.laptop_identity
    }

    pub fn laptop_pin(&self) -> Fingerprint {
        self.laptop_identity.fingerprint()
    }

    pub const fn binding(&self) -> &ChannelBinding {
        &self.binding
    }
}

impl fmt::Debug for InteractiveServerChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractiveServerChannel")
            .field("desktop_pin", &self.desktop_pin)
            .field("laptop_pin", &self.laptop_identity.fingerprint())
            .field("binding", &self.binding)
            .finish()
    }
}

/// Verified client-side (`L`) interactive channel metadata extracted after
/// completed fresh PQ mTLS 1.3 over `shaman-interactive/1`.
#[derive(Clone)]
pub struct InteractiveClientChannel {
    desktop_identity: CanonicalIdentity,
    laptop_pin: Fingerprint,
    binding: ChannelBinding,
}

impl InteractiveClientChannel {
    /// Extracts and re-verifies every TLS 1.3 / `X25519MLKEM768` / fresh /
    /// ALPN / pinned server / non-self invariant and exports the single 32-byte
    /// RFC 9266 channel binding `B`.
    pub fn from_client_connection(
        conn: &ClientConnection,
        expected_desktop_pin: Fingerprint,
        laptop_pin: Fingerprint,
    ) -> Result<Self, InteractiveChannelError> {
        if expected_desktop_pin == laptop_pin {
            return Err(InteractiveChannelError::SelfPairingNotAllowed);
        }
        if conn.is_handshaking() {
            return Err(InteractiveChannelError::HandshakeIncomplete);
        }
        if conn.protocol_version() != Some(ProtocolVersion::TLSv1_3) {
            return Err(InteractiveChannelError::NotTls13);
        }
        if conn.negotiated_key_exchange_group().map(|g| g.name())
            != Some(NamedGroup::X25519MLKEM768)
        {
            return Err(InteractiveChannelError::NotX25519MlKem768);
        }
        if conn.handshake_kind() != Some(HandshakeKind::Full) {
            return Err(InteractiveChannelError::NotFreshHandshake);
        }
        if conn.alpn_protocol() != Some(INTERACTIVE_ALPN) {
            return Err(InteractiveChannelError::WrongAlpn);
        }
        let Some(certs) = conn.peer_certificates() else {
            return Err(InteractiveChannelError::MissingPeerLeaf);
        };
        let Some((leaf, intermediates)) = certs.split_first() else {
            return Err(InteractiveChannelError::MissingPeerLeaf);
        };
        let parsed = parse_unsigned_leaf(leaf, intermediates, LeafRole::Server)
            .map_err(InteractiveChannelError::InvalidPeerLeaf)?;
        if let Err(shaman_identity::AuthError::WrongPin { expected, actual }) =
            parsed.identity.check_pin(&expected_desktop_pin)
        {
            return Err(InteractiveChannelError::WrongServerPin { expected, actual });
        }
        let exported = conn
            .export_keying_material([0_u8; EXPORTER_LEN], EXPORTER_LABEL, Some(&[]))
            .map_err(|_| InteractiveChannelError::ExporterFailed)?;
        Ok(Self {
            desktop_identity: parsed.identity,
            laptop_pin,
            binding: ChannelBinding::from_bytes(exported),
        })
    }

    /// Constructs a synthetic client channel for protocol state-machine tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        desktop_identity: CanonicalIdentity,
        laptop_pin: Fingerprint,
        binding: ChannelBinding,
    ) -> Result<Self, InteractiveChannelError> {
        if desktop_identity.fingerprint() == laptop_pin {
            return Err(InteractiveChannelError::SelfPairingNotAllowed);
        }
        Ok(Self {
            desktop_identity,
            laptop_pin,
            binding,
        })
    }

    pub fn desktop_identity(&self) -> &CanonicalIdentity {
        &self.desktop_identity
    }

    pub fn desktop_pin(&self) -> Fingerprint {
        self.desktop_identity.fingerprint()
    }

    pub const fn laptop_pin(&self) -> Fingerprint {
        self.laptop_pin
    }

    pub const fn binding(&self) -> &ChannelBinding {
        &self.binding
    }
}

impl fmt::Debug for InteractiveClientChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractiveClientChannel")
            .field("desktop_pin", &self.desktop_identity.fingerprint())
            .field("laptop_pin", &self.laptop_pin)
            .field("binding", &self.binding)
            .finish()
    }
}
