//! Staged v2 enrolment wire types (no HTTP token), authenticated full-pin
//! Remote store, and direct fresh-mTLS client helpers (ADR-0115, ADR-0117).
//!
//! Pending the coordinated cutover (#1146), this module stages the tokenless
//! `EnrollmentRequestV2`, full-pin Remote lookups, and direct Prepare/Commit
//! client flow behind internal interfaces.

use std::{
    net::SocketAddr,
    sync::{Arc, RwLock},
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityAlgorithm, IdentitySigner, IdentityStrategy,
};
use shaman_protocol::{PeerGrant, SessionError, SessionErrorCode, Way};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream};
use uuid::Uuid;

use super::tls::{AuthenticatedServerConnection, PqClientTls, pq_client_config};
use crate::{
    EnrollmentPhase, EnrollmentResponse, MULTIPLEXED, PAIRING_WITHDRAWAL_PATH, PairingFailure,
    PairingHealth, PairingProtocol, SERVING_IDENTITY_NAME,
    invite_v2::{InviteToken, InviteV2},
    small_answer,
};

/// Path for the pairing enrolment endpoint.
pub const ENROLL_PATH: &str = "/v1/pairing/enroll";

/// Staged version 2 enrolment request carrying NO HTTP token (ADR-0115,
/// ADR-0117).
///
/// The ONLY authoritative enrolment token is extracted server-side from the
/// freshly authenticated mutual TLS 1.3 client leaf CommonName
/// (`shaman-invite-<43 base64url chars>`).
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub struct EnrollmentRequestV2 {
    pub protocol_version: u32,
    pub phase: EnrollmentPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Uuid>,
}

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

/// Opens a fresh direct TCP + PQ mTLS 1.3 connection pinning `expected_pin`,
/// verifying all post-handshake invariants before returning the stream and
/// typed [`AuthenticatedServerConnection`].
pub async fn dial_direct_pq_tls(
    addr: SocketAddr,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
) -> Result<(
    TlsStream<TcpStream>,
    AuthenticatedServerConnection,
    PqClientTls,
)> {
    let client_tls = pq_client_config(
        expected_pin,
        signer,
        enrollment_token,
        vec![MULTIPLEXED.to_vec()],
    )?;
    let tcp = TcpStream::connect(addr)
        .await
        .with_context(|| format!("connect TCP to {addr}"))?;
    let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)
        .expect("SERVING_IDENTITY_NAME is a valid TLS server name");
    let connector = TlsConnector::from(client_tls.config.clone());
    let stream = connector
        .connect(server_name, tcp)
        .await
        .context("PQ mTLS 1.3 handshake failed")?;
    let authenticated =
        AuthenticatedServerConnection::from_client_connection(stream.get_ref().1, &expected_pin)
            .context("verify post-handshake PQ server connection invariants")?;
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

/// Sends a single HTTP/2 request over a brand-new direct PQ mTLS 1.3
/// connection, then closes the connection.
pub async fn send_fresh_direct_request(
    target: PqDirectTarget<'_>,
    protocol: PairingProtocol,
    method: Method,
    path: &str,
    body: Bytes,
) -> Result<PqHttpOutcome> {
    let (stream, server, _tls) = dial_direct_pq_tls(
        target.addr,
        target.expected_pin,
        target.signer,
        target.enrollment_token,
    )
    .await?;
    let (mut sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
        .await
        .context("HTTP/2 handshake over PQ mTLS")?;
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
        .context("build PQ pairing HTTP/2 request")?;
    let response = sender
        .send_request(request)
        .await
        .context("send PQ pairing HTTP/2 request")?;
    let status = response.status();
    let collected = response
        .into_body()
        .collect()
        .await
        .context("read PQ pairing HTTP/2 response body")?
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
) -> Result<(
    StatusCode,
    Option<PairingHealth>,
    AuthenticatedServerConnection,
)> {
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

/// Sends `POST /v1/pairing/withdrawal` over a fresh non-enrolment direct PQ
/// mTLS 1.3 connection.
pub async fn dial_withdrawal_direct(
    addr: SocketAddr,
    expected_pin: Fingerprint,
    signer: &IdentitySigner,
    protocol: PairingProtocol,
) -> Result<(StatusCode, AuthenticatedServerConnection)> {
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
    .map_err(|_| {
        PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "could not complete PQ enrolment request",
        )
    })?;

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
                    "Serving Server returned an invalid enrollment response",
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
                format!("Serving Server refused enrollment with HTTP {status}"),
            ),
        };
        Err(failure)
    }
}
