//! Staged v2 enrolment wire types (no HTTP token), authenticated full-pin
//! Remote store, and direct fresh-mTLS client helpers (ADR-0115, ADR-0117).
//!
//! Pending the coordinated cutover (#1146), this module stages the tokenless
//! `EnrollmentRequestV2`, full-pin Remote lookups, and direct Prepare/Commit
//! client flow behind internal interfaces.

use std::{
    fmt,
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::client::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::ServerName;
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityAlgorithm, IdentitySigner, IdentityStrategy,
    SignContext,
};
use shaman_protocol::{PeerGrant, SessionError, SessionErrorCode, Way};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_rustls::{TlsConnector, client::TlsStream};
use uuid::Uuid;

use super::tls::{
    AuthenticatedServerConnection, ConnectionAuthError, PeerAuthFailure, PqClientTls,
    pq_client_config, pq_tls_connect_with_context,
};
use crate::{
    EnrollmentPhase, EnrollmentResponse, MULTIPLEXED, PAIRING_ANSWER_BUDGET,
    PAIRING_WITHDRAWAL_PATH, PairingFailure, PairingHealth, PairingProtocol, SERVING_IDENTITY_NAME,
    invite_v2::{InviteToken, InviteV2},
    relay::v2::{CarriedStream, PqDialer, Stop},
    small_answer,
};

/// Path for the pairing enrolment endpoint.
pub const ENROLL_PATH: &str = "/v1/pairing/enroll";

/// Alias to the canonical post-cutover tokenless [`crate::EnrollmentRequest`]
/// (ADR-0115, ADR-0117).
///
/// The ONLY authoritative enrolment token is extracted server-side from the
/// freshly authenticated mutual TLS 1.3 client leaf CommonName
/// (`shaman-invite-<43 base64url chars>`).
pub type EnrollmentRequestV2 = crate::EnrollmentRequest;

/// A Remote record keyed by the full 32-byte serving identity [`Fingerprint`],
/// storing the declared strategy and algorithm learned from successful
/// authentication for offline details (ADR-0115).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PqStoredRemote {
    pub fingerprint: Fingerprint,
    pub strategy: IdentityStrategy,
    pub algorithm: IdentityAlgorithm,
    pub name: String,
    pub ways: Vec<Way>,
    pub grant: PeerGrant,
}

impl PqStoredRemote {
    /// Converts this authenticated remote's declared strategy and algorithm
    /// into protocol [`shaman_protocol::SavedIdentityDetails`].
    pub const fn saved_identity_details(&self) -> shaman_protocol::SavedIdentityDetails {
        shaman_protocol::SavedIdentityDetails {
            strategy: match self.strategy {
                IdentityStrategy::Hardware => shaman_protocol::IdentityStrategyTag::Hardware,
                IdentityStrategy::Hybrid => shaman_protocol::IdentityStrategyTag::Hybrid,
                IdentityStrategy::Software => shaman_protocol::IdentityStrategyTag::Software,
            },
            algorithm: match self.algorithm {
                IdentityAlgorithm::MlDsa87 => shaman_protocol::IdentityAlgorithmTag::MlDsa87,
                IdentityAlgorithm::MlDsa65 => shaman_protocol::IdentityAlgorithmTag::MlDsa65,
                IdentityAlgorithm::MlDsa65EcdsaP256Sha512 => {
                    shaman_protocol::IdentityAlgorithmTag::MlDsa65EcdsaP256Sha512
                }
            },
            unknown_attempt: false,
        }
    }

    /// Projects this authenticated remote into a client-facing [`shaman_protocol::Remote`]
    /// carrying its full 64-hex fingerprint and saved identity details for offline display.
    pub fn to_protocol_remote(
        &self,
        status: shaman_protocol::RemoteStatus,
    ) -> shaman_protocol::Remote {
        let mut remote = shaman_protocol::Remote {
            edit_revision: Default::default(),
            name: self.name.clone(),
            fingerprint: self.fingerprint.to_hex(),
            ways: self.ways.clone(),
            status,
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: Some(self.saved_identity_details()),
            network_sharing: shaman_protocol::NetworkSharingState::default(),
        };
        remote.hear_grant(Some(self.grant.clone()));
        remote
    }
}

/// Authenticated full-pin Remote store keyed by [`Fingerprint`].
///
/// Lookups compare full 32-byte fingerprints in constant time, and updates
/// require an [`AuthenticatedServerConnection`] so failed authentication
/// attempts can never alter stored remote identity details.
#[derive(Clone, Default)]
pub struct PqRemoteStore {
    remotes: Arc<RwLock<Vec<PqStoredRemote>>>,
}

impl PqRemoteStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks up a Remote by its authenticated serving connection's full pin.
    pub fn find_by_authenticated_server(
        &self,
        server: &AuthenticatedServerConnection,
    ) -> Option<PqStoredRemote> {
        self.find_by_pin(&server.fingerprint())
    }

    /// Looks up a Remote by its full 32-byte [`Fingerprint`] (constant-time).
    pub fn find_by_pin(&self, pin: &Fingerprint) -> Option<PqStoredRemote> {
        self.remotes
            .read()
            .expect("PQ remote store lock is not poisoned")
            .iter()
            .find(|remote| remote.fingerprint == *pin)
            .cloned()
    }

    /// Returns whether a Remote with full pin `pin` is held.
    pub fn holds_pin(&self, pin: &Fingerprint) -> bool {
        self.find_by_pin(pin).is_some()
    }

    /// Lists all stored Remotes.
    pub fn list(&self) -> Vec<PqStoredRemote> {
        self.remotes
            .read()
            .expect("PQ remote store lock is not poisoned")
            .clone()
    }

    /// Records or replaces a Remote ONLY from a proven
    /// [`AuthenticatedServerConnection`], preserving the server's verified
    /// strategy and algorithm for offline details.
    pub fn upsert_authenticated(
        &self,
        server: &AuthenticatedServerConnection,
        name: String,
        ways: Vec<Way>,
        grant: PeerGrant,
    ) -> PqStoredRemote {
        let identity = server.identity();
        let entry = PqStoredRemote {
            fingerprint: identity.fingerprint(),
            strategy: identity.strategy(),
            algorithm: identity.algorithm(),
            name,
            ways,
            grant,
        };
        let mut remotes = self
            .remotes
            .write()
            .expect("PQ remote store lock is not poisoned");
        match remotes
            .iter_mut()
            .find(|existing| existing.fingerprint == entry.fingerprint)
        {
            Some(existing) => *existing = entry.clone(),
            None => remotes.push(entry.clone()),
        }
        entry
    }

    /// Removes the Remote with full pin `pin`, returning it if present.
    pub fn remove_by_pin(&self, pin: &Fingerprint) -> Option<PqStoredRemote> {
        let mut remotes = self
            .remotes
            .write()
            .expect("PQ remote store lock is not poisoned");
        let idx = remotes.iter().position(|r| r.fingerprint == *pin)?;
        Some(remotes.remove(idx))
    }

    /// Clears every stored Remote record (used when replacing or resetting the
    /// local identity). Returns the number of records removed.
    pub fn clear(&self) -> usize {
        let mut remotes = self
            .remotes
            .write()
            .expect("PQ remote store lock is not poisoned");
        let count = remotes.len();
        remotes.clear();
        count
    }
}

/// Result of a completed direct-TLS v2 HTTP response alongside the verified
/// server identity from that connection's fresh handshake.
pub struct PqHttpOutcome {
    pub status: StatusCode,
    pub body: Bytes,
    pub server: AuthenticatedServerConnection,
}

impl PqHttpOutcome {
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).context("decode PQ pairing JSON response")
    }
}

/// Result of a full two-phase (Prepare + Commit) direct-TLS v2 redemption.
pub struct PqRedemptionOutcome {
    pub prepare: EnrollmentResponse,
    pub commit: EnrollmentResponse,
    pub server_identity: CanonicalIdentity,
}

/// Structured failure from opening a fresh direct PQ mTLS 1.3 connection or
/// exchanging an HTTP/2 request over it.
///
/// Preserves [`PeerAuthFailure`] recorded by [`super::tls::PqPinnedServerVerifier`]
/// instead of collapsing handshake rejections into an undifferentiated
/// transport error (ADR-0115).
#[derive(Debug)]
pub enum PqDialError {
    /// Server identity leaf, pin, eligibility, or cryptographic proof failed.
    Auth {
        failure: PeerAuthFailure,
        source: anyhow::Error,
    },
    /// TCP, TLS transport, HTTP/2 framing, or response body budget error.
    Transport(anyhow::Error),
}

impl PqDialError {
    /// Returns the structured peer authentication failure when the connection
    /// was rejected during peer authentication.
    pub fn auth_failure(&self) -> Option<&PeerAuthFailure> {
        match self {
            Self::Auth { failure, .. } => Some(failure),
            Self::Transport(_) => None,
        }
    }
}

impl fmt::Display for PqDialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth { failure, .. } => write!(f, "peer authentication failed: {failure}"),
            Self::Transport(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for PqDialError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Auth { source, .. } | Self::Transport(source) => Some(source.as_ref()),
        }
    }
}

/// Opens a fresh direct TCP + PQ mTLS 1.3 connection pinning `expected_pin`,
/// verifying all post-handshake invariants before returning the stream and
/// typed [`AuthenticatedServerConnection`].
///
/// Initiating pairing or connecting to a remote counts as [`shaman_identity::SignOrigin::Local`].
pub async fn dial_direct_pq_tls(
    addr: SocketAddr,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
) -> std::result::Result<
    (
        TlsStream<TcpStream>,
        AuthenticatedServerConnection,
        PqClientTls,
    ),
    PqDialError,
> {
    dial_direct_pq_tls_with_context(
        addr,
        expected_pin,
        signer,
        enrollment_token,
        SignContext::local(),
    )
    .await
}

/// Opens a fresh direct TCP + PQ mTLS 1.3 connection pinning `expected_pin`
/// while threading an explicit [`SignContext`] (origin, enclosing deadline, and
/// cancellation token) through synchronous `rustls` signing.
pub async fn dial_direct_pq_tls_with_context(
    addr: SocketAddr,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    sign_context: SignContext,
) -> std::result::Result<
    (
        TlsStream<TcpStream>,
        AuthenticatedServerConnection,
        PqClientTls,
    ),
    PqDialError,
> {
    let tcp = TcpStream::connect(addr)
        .await
        .with_context(|| format!("connect TCP to {addr}"))
        .map_err(PqDialError::Transport)?;
    connect_pq_tls_over_stream(tcp, expected_pin, signer, enrollment_token, sign_context).await
}

/// Opens a fresh `unstable-3` carried connection through `relay_address` and
/// completes end-to-end PQ mTLS 1.3 pinning `expected_pin`.
pub async fn dial_carried_pq_tls(
    dialer: &PqDialer,
    relay_address: &str,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    answer_timeout: Duration,
    stop: Arc<Stop>,
) -> std::result::Result<
    (
        TlsStream<CarriedStream>,
        AuthenticatedServerConnection,
        PqClientTls,
    ),
    PqDialError,
> {
    dial_carried_pq_tls_with_context(
        dialer,
        relay_address,
        expected_pin,
        signer,
        enrollment_token,
        answer_timeout,
        stop,
        SignContext::local(),
    )
    .await
}

/// Opens a fresh `unstable-3` carried connection through `relay_address` and
/// completes end-to-end PQ mTLS 1.3 with an explicit [`SignContext`].
#[allow(clippy::too_many_arguments)]
pub async fn dial_carried_pq_tls_with_context(
    dialer: &PqDialer,
    relay_address: &str,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    answer_timeout: Duration,
    stop: Arc<Stop>,
    sign_context: SignContext,
) -> std::result::Result<
    (
        TlsStream<CarriedStream>,
        AuthenticatedServerConnection,
        PqClientTls,
    ),
    PqDialError,
> {
    let carried = dialer
        .join_with_context(
            relay_address,
            signer,
            expected_pin,
            answer_timeout,
            stop,
            sign_context.clone(),
        )
        .await
        .map_err(|err| {
            PqDialError::Transport(anyhow::anyhow!(
                "carried relay join via {relay_address} failed: {err:?}"
            ))
        })?;
    connect_pq_tls_over_stream(
        carried,
        expected_pin,
        signer,
        enrollment_token,
        sign_context,
    )
    .await
}

async fn connect_pq_tls_over_stream<S>(
    transport: S,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    sign_context: SignContext,
) -> std::result::Result<(TlsStream<S>, AuthenticatedServerConnection, PqClientTls), PqDialError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let client_tls = pq_client_config(
        expected_pin,
        signer,
        enrollment_token,
        vec![MULTIPLEXED.to_vec()],
    )
    .map_err(PqDialError::Transport)?;
    let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)
        .expect("SERVING_IDENTITY_NAME is a valid TLS server name");
    let connector = TlsConnector::from(client_tls.config.clone());
    let stream =
        match pq_tls_connect_with_context(&connector, server_name, transport, sign_context).await {
            Ok(stream) => stream,
            Err(err) => {
                let source = anyhow::Error::new(err).context("PQ mTLS 1.3 handshake failed");
                return Err(match client_tls.verifier.last_failure() {
                    Some(failure) => PqDialError::Auth { failure, source },
                    None => PqDialError::Transport(source),
                });
            }
        };
    let authenticated =
        AuthenticatedServerConnection::from_client_connection(stream.get_ref().1, &expected_pin)
            .map_err(|err| {
                let auth = client_tls.verifier.last_failure().or(match &err {
                    ConnectionAuthError::InvalidPeerLeaf(leaf_err) => {
                        Some(PeerAuthFailure::from(*leaf_err))
                    }
                    ConnectionAuthError::WrongServerPin { expected, actual } => {
                        Some(PeerAuthFailure::WrongPin {
                            expected: *expected,
                            actual: *actual,
                        })
                    }
                    _ => None,
                });
                let source = anyhow::Error::new(err)
                    .context("verify post-handshake PQ server connection invariants");
                match auth {
                    Some(failure) => PqDialError::Auth { failure, source },
                    None => PqDialError::Transport(source),
                }
            })?;
    Ok((stream, authenticated, client_tls))
}

/// Target address, expected serving pin, local signer, and optional enrolment
/// token for a fresh direct PQ mTLS 1.3 connection.
pub struct PqDirectTarget<'a> {
    pub addr: SocketAddr,
    pub expected_pin: Fingerprint,
    pub signer: &'a IdentitySigner,
    pub enrollment_token: Option<&'a InviteToken>,
}

/// Relay dialler, canonical relay address, expected serving pin, local signer,
/// and optional enrolment token for a fresh carried PQ mTLS 1.3 connection.
pub struct PqCarriedTarget<'a> {
    pub dialer: &'a PqDialer,
    pub relay_address: &'a str,
    pub expected_pin: Fingerprint,
    pub signer: &'a IdentitySigner,
    pub enrollment_token: Option<&'a InviteToken>,
    pub answer_timeout: Duration,
    pub stop: Arc<Stop>,
}

/// Sends a single HTTP/2 request over a brand-new direct PQ mTLS 1.3
/// connection, bounding the response body to [`PAIRING_ANSWER_BUDGET`] before
/// buffering, then closes the connection.
pub async fn send_fresh_direct_request(
    target: PqDirectTarget<'_>,
    protocol: PairingProtocol,
    method: Method,
    path: &str,
    body: Bytes,
) -> std::result::Result<PqHttpOutcome, PqDialError> {
    let (stream, server, _tls) = dial_direct_pq_tls(
        target.addr,
        target.expected_pin,
        target.signer,
        target.enrollment_token,
    )
    .await?;
    send_fresh_pq_http2_request(stream, server, protocol, method, path, body).await
}

/// Sends a single HTTP/2 request over a brand-new carried (`unstable-3` relay)
/// PQ mTLS 1.3 connection, bounding the response body to
/// [`PAIRING_ANSWER_BUDGET`] before buffering, then closes the connection.
pub async fn send_fresh_carried_request(
    target: PqCarriedTarget<'_>,
    protocol: PairingProtocol,
    method: Method,
    path: &str,
    body: Bytes,
) -> std::result::Result<PqHttpOutcome, PqDialError> {
    let (stream, server, _tls) = dial_carried_pq_tls(
        target.dialer,
        target.relay_address,
        target.expected_pin,
        target.signer,
        target.enrollment_token,
        target.answer_timeout,
        target.stop,
    )
    .await?;
    send_fresh_pq_http2_request(stream, server, protocol, method, path, body).await
}

async fn send_fresh_pq_http2_request<S>(
    stream: TlsStream<S>,
    server: AuthenticatedServerConnection,
    protocol: PairingProtocol,
    method: Method,
    path: &str,
    body: Bytes,
) -> std::result::Result<PqHttpOutcome, PqDialError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
        .await
        .context("HTTP/2 handshake over PQ mTLS")
        .map_err(PqDialError::Transport)?;
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("https://{SERVING_IDENTITY_NAME}{path}"))
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in protocol.stated() {
        if let Some(name) = name {
            builder = builder.header(name, value);
        }
    }
    let request = builder
        .body(Full::new(body))
        .context("build PQ pairing HTTP/2 request")
        .map_err(PqDialError::Transport)?;
    let response = sender
        .send_request(request)
        .await
        .context("send PQ pairing HTTP/2 request")
        .map_err(PqDialError::Transport)?;
    let status = response.status();
    let collected = Limited::new(response.into_body(), PAIRING_ANSWER_BUDGET)
        .collect()
        .await
        .map_err(|err| {
            driver.abort();
            PqDialError::Transport(anyhow::anyhow!(
                "read PQ pairing HTTP/2 response body within {PAIRING_ANSWER_BUDGET}-byte budget: {err}"
            ))
        })?
        .to_bytes();
    driver.abort();
    Ok(PqHttpOutcome {
        status,
        body: collected,
        server,
    })
}

/// Sends a single `Prepare` request on its own fresh mTLS 1.3 connection.
pub async fn dial_enroll_prepare_direct(
    addr: SocketAddr,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    let req = EnrollmentRequestV2 {
        protocol_version: protocol.version,
        phase: EnrollmentPhase::Prepare,
        hostname: None,
        offer: None,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    send_enrollment_phase_direct(addr, invite, signer, protocol, &req).await
}

/// Sends a single `Commit` request on its own fresh mTLS 1.3 connection.
pub async fn dial_enroll_commit_direct(
    addr: SocketAddr,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    hostname: Option<String>,
    offer: Option<Uuid>,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    let req = EnrollmentRequestV2 {
        protocol_version: protocol.version,
        phase: EnrollmentPhase::Commit,
        hostname,
        offer,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    send_enrollment_phase_direct(addr, invite, signer, protocol, &req).await
}

/// Performs full v2 Prepare + Commit over two separate freshly authenticated
/// direct mTLS 1.3 connections, taking the token exclusively via the client
/// leaf CN (no HTTP token).
pub async fn redeem_invite_v2_direct(
    addr: SocketAddr,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    peer_name: Option<String>,
    offer: Option<Uuid>,
) -> std::result::Result<PqRedemptionOutcome, PairingFailure> {
    let (prepare, prepare_server) =
        dial_enroll_prepare_direct(addr, invite, signer, protocol).await?;
    let (commit, commit_server) =
        dial_enroll_commit_direct(addr, invite, signer, protocol, peer_name, offer).await?;
    debug_assert_eq!(prepare_server.fingerprint(), commit_server.fingerprint());
    Ok(PqRedemptionOutcome {
        prepare,
        commit,
        server_identity: commit_server.identity().clone(),
    })
}

/// Sends `GET /health` over a fresh non-enrolment direct PQ mTLS 1.3 connection.
pub async fn dial_health_direct(
    addr: SocketAddr,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
) -> std::result::Result<
    (
        StatusCode,
        Option<PairingHealth>,
        AuthenticatedServerConnection,
    ),
    PqDialError,
> {
    let outcome = send_fresh_direct_request(
        PqDirectTarget {
            addr,
            expected_pin,
            signer,
            enrollment_token: None,
        },
        protocol,
        Method::GET,
        "/health",
        Bytes::new(),
    )
    .await?;
    let health = if outcome.status.is_success() {
        serde_json::from_slice(&outcome.body).ok()
    } else {
        None
    };
    Ok((outcome.status, health, outcome.server))
}

/// Sends a single `Prepare` request over a fresh carried (`unstable-3` relay)
/// PQ mTLS 1.3 connection.
#[allow(clippy::too_many_arguments)]
pub async fn dial_enroll_prepare_carried(
    dialer: &PqDialer,
    relay_address: &str,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    answer_timeout: Duration,
    stop: Arc<Stop>,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    let req = EnrollmentRequestV2 {
        protocol_version: protocol.version,
        phase: EnrollmentPhase::Prepare,
        hostname: None,
        offer: None,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    send_enrollment_phase_carried(
        dialer,
        relay_address,
        invite,
        signer,
        protocol,
        answer_timeout,
        stop,
        &req,
    )
    .await
}

/// Sends a single `Commit` request over a fresh carried (`unstable-3` relay)
/// PQ mTLS 1.3 connection.
#[allow(clippy::too_many_arguments)]
pub async fn dial_enroll_commit_carried(
    dialer: &PqDialer,
    relay_address: &str,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    hostname: Option<String>,
    offer: Option<Uuid>,
    answer_timeout: Duration,
    stop: Arc<Stop>,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    let req = EnrollmentRequestV2 {
        protocol_version: protocol.version,
        phase: EnrollmentPhase::Commit,
        hostname,
        offer,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };
    send_enrollment_phase_carried(
        dialer,
        relay_address,
        invite,
        signer,
        protocol,
        answer_timeout,
        stop,
        &req,
    )
    .await
}

/// Performs full v2 Prepare + Commit over two separate freshly authenticated
/// carried (`unstable-3` relay) PQ mTLS 1.3 connections, taking the token
/// exclusively via the client leaf CN (no HTTP token).
#[allow(clippy::too_many_arguments)]
pub async fn redeem_invite_v2_carried(
    dialer: &PqDialer,
    relay_address: &str,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    peer_name: Option<String>,
    offer: Option<Uuid>,
    answer_timeout: Duration,
    stop: Arc<Stop>,
) -> std::result::Result<PqRedemptionOutcome, PairingFailure> {
    let (prepare, prepare_server) = dial_enroll_prepare_carried(
        dialer,
        relay_address,
        invite,
        signer,
        protocol,
        answer_timeout,
        Arc::clone(&stop),
    )
    .await?;
    let (commit, commit_server) = dial_enroll_commit_carried(
        dialer,
        relay_address,
        invite,
        signer,
        protocol,
        peer_name,
        offer,
        answer_timeout,
        stop,
    )
    .await?;
    debug_assert_eq!(prepare_server.fingerprint(), commit_server.fingerprint());
    Ok(PqRedemptionOutcome {
        prepare,
        commit,
        server_identity: commit_server.identity().clone(),
    })
}

/// Sends `GET /health` over a fresh non-enrolment carried (`unstable-3` relay)
/// PQ mTLS 1.3 connection.
#[allow(clippy::too_many_arguments)]
pub async fn dial_health_carried(
    dialer: &PqDialer,
    relay_address: &str,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    answer_timeout: Duration,
    stop: Arc<Stop>,
) -> std::result::Result<
    (
        StatusCode,
        Option<PairingHealth>,
        AuthenticatedServerConnection,
    ),
    PqDialError,
> {
    let outcome = send_fresh_carried_request(
        PqCarriedTarget {
            dialer,
            relay_address,
            expected_pin,
            signer,
            enrollment_token: None,
            answer_timeout,
            stop,
        },
        protocol,
        Method::GET,
        "/health",
        Bytes::new(),
    )
    .await?;
    let health = if outcome.status.is_success() {
        serde_json::from_slice(&outcome.body).ok()
    } else {
        None
    };
    Ok((outcome.status, health, outcome.server))
}

/// Sends `POST /v1/pairing/withdrawal` over a fresh non-enrolment direct PQ
/// mTLS 1.3 connection.
pub async fn dial_withdrawal_direct(
    addr: SocketAddr,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
) -> std::result::Result<(StatusCode, AuthenticatedServerConnection), PqDialError> {
    let outcome = send_fresh_direct_request(
        PqDirectTarget {
            addr,
            expected_pin,
            signer,
            enrollment_token: None,
        },
        protocol,
        Method::POST,
        PAIRING_WITHDRAWAL_PATH,
        Bytes::new(),
    )
    .await?;
    Ok((outcome.status, outcome.server))
}

async fn send_enrollment_phase_direct(
    addr: SocketAddr,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    request: &EnrollmentRequestV2,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    let body = Bytes::from(serde_json::to_vec(request).expect("EnrollmentRequestV2 encodes"));
    let outcome = send_fresh_direct_request(
        PqDirectTarget {
            addr,
            expected_pin: invite.serving_pin,
            signer,
            enrollment_token: Some(&invite.token),
        },
        protocol,
        Method::POST,
        ENROLL_PATH,
        body,
    )
    .await
    .map_err(map_dial_error_to_pairing_failure)?;
    decode_enrollment_http_outcome(outcome).await
}

#[allow(clippy::too_many_arguments)]
async fn send_enrollment_phase_carried(
    dialer: &PqDialer,
    relay_address: &str,
    invite: &InviteV2,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
    answer_timeout: Duration,
    stop: Arc<Stop>,
    request: &EnrollmentRequestV2,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    let body = Bytes::from(serde_json::to_vec(request).expect("EnrollmentRequestV2 encodes"));
    let outcome = send_fresh_carried_request(
        PqCarriedTarget {
            dialer,
            relay_address,
            expected_pin: invite.serving_pin,
            signer,
            enrollment_token: Some(&invite.token),
            answer_timeout,
            stop,
        },
        protocol,
        Method::POST,
        ENROLL_PATH,
        body,
    )
    .await
    .map_err(map_dial_error_to_pairing_failure)?;
    decode_enrollment_http_outcome(outcome).await
}

fn map_dial_error_to_pairing_failure(err: PqDialError) -> PairingFailure {
    match err {
        PqDialError::Auth { failure, .. } => match failure {
            PeerAuthFailure::Unsupported(_) => PairingFailure::new(
                SessionErrorCode::PairingPeerBehind,
                "Update Shaman on this machine to recognise this identity.",
            ),
            PeerAuthFailure::WrongPin { .. } => PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Serving server identity pin did not match the invite",
            ),
            PeerAuthFailure::FailedProof(_) => PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Serving server identity proof failed",
            ),
            PeerAuthFailure::Damaged(_) => PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Serving server presented a damaged identity leaf",
            ),
            PeerAuthFailure::NotEligible => PairingFailure::new(
                SessionErrorCode::PairingAuthenticationFailed,
                "Peer identity is not eligible for enrolment",
            ),
        },
        PqDialError::Transport(_) => PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "Could not complete post-quantum enrolment request",
        ),
    }
}

async fn decode_enrollment_http_outcome(
    outcome: PqHttpOutcome,
) -> std::result::Result<(EnrollmentResponse, AuthenticatedServerConnection), PairingFailure> {
    if outcome.status.is_success() {
        let response = http::Response::builder()
            .status(outcome.status)
            .body(Full::new(outcome.body))
            .expect("build response");
        let enrolled = small_answer::<EnrollmentResponse>(response)
            .await
            .ok_or_else(|| {
                PairingFailure::new(
                    SessionErrorCode::PairingConnectionFailed,
                    "Serving server returned an invalid enrollment response",
                )
            })?;
        Ok((enrolled, outcome.server))
    } else {
        let status = outcome.status;
        let response = http::Response::builder()
            .status(status)
            .body(Full::new(outcome.body))
            .expect("build error response");
        let failure = match small_answer::<SessionError>(response).await {
            Some(err) => PairingFailure::said_by_the_other(err.code, err.message),
            None => PairingFailure::said_by_the_other(
                SessionErrorCode::PairingConnectionFailed,
                format!("Serving server refused enrollment with HTTP {status}"),
            ),
        };
        Err(failure)
    }
}
