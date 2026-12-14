//! A connection to a Serving Server spoken by the test with the post-quantum
//! identity of a Server paired with it, or of one that is not: the Pairing's
//! pinned-key PQ mTLS 1.3, and HTTP/2 over it, for what no real Server would
//! ask or present.

use std::{path::PathBuf, sync::Arc};

use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode, body::Bytes, client::conn::http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use shaman::protocol::PROTOCOL_VERSION;
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentitySigner, ML_DSA_SEED_LEN, SoftwareMlDsa87Signer,
};
use shaman_pairing::{
    invite_v2::InviteToken,
    pq::{
        leaf::{LeafRole, parse_unsigned_leaf},
        tls::{PqPinnedServerVerifier, pq_client_config},
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::timeout,
};

use super::PROGRESS_DEADLINE;

/// Path to the software seed file referenced by `data/server-identity.json`.
pub fn identity_seed_path_in(data: &std::path::Path) -> PathBuf {
    let raw = std::fs::read(data.join("server-identity.json"))
        .expect("read the Server's identity marker");
    let parsed: serde_json::Value =
        serde_json::from_slice(&raw).expect("parse the Server's identity marker");
    let file_name = parsed["storage"]["file_name"]
        .as_str()
        .expect("software_file storage in test server-identity.json");
    data.join(file_name)
}

/// The full 32-byte BLAKE3-256 fingerprint pin of the Server keeping its data
/// in `data`, once it has Served or redeemed an Invite.
pub fn identity_pin_in(data: &std::path::Path) -> Fingerprint {
    let raw = std::fs::read(data.join("server-identity.json"))
        .expect("read the Server's identity marker");
    let parsed: serde_json::Value =
        serde_json::from_slice(&raw).expect("parse the Server's identity marker");
    let hex = parsed["fingerprint"]
        .as_str()
        .expect("fingerprint in server-identity.json");
    Fingerprint::from_hex(hex).expect("valid 64-hex fingerprint")
}

/// The post-quantum identity signer of the Server keeping its data in `data`,
/// once it has Served or redeemed an Invite.
pub fn identity_in(data: &std::path::Path) -> IdentitySigner {
    let seed_bytes =
        std::fs::read(identity_seed_path_in(data)).expect("read the Server's identity seed");
    let seed: [u8; ML_DSA_SEED_LEN] = seed_bytes
        .try_into()
        .expect("32-byte ML-DSA-87 seed in software file");
    IdentitySigner::new(SoftwareMlDsa87Signer::from_seed(&seed))
}

/// Generates a fresh software ML-DSA-87 identity signer for tests.
pub fn fresh_identity() -> IdentitySigner {
    shaman_identity::testing::fresh_signer(shaman_identity::IdentityKind::SoftwareMlDsa87)
}

/// Extracts the canonical PQ identity from an RFC 9925 unsigned leaf.
pub fn identity_from_certificate(certificate: &[u8]) -> CanonicalIdentity {
    parse_unsigned_leaf(
        &rustls::pki_types::CertificateDer::from(certificate),
        &[],
        LeafRole::Server,
    )
    .expect("parse Serving RFC 9925 unsigned leaf")
    .identity
}

/// Extracts the full 32-byte BLAKE3-256 fingerprint pin from an RFC 9925 leaf.
pub fn fingerprint_from_certificate(certificate: &[u8]) -> Fingerprint {
    identity_from_certificate(certificate).fingerprint()
}

/// Verifier pinning a Serving Server's PQ identity fingerprint.
pub fn pinned_server_verifier(expected_pin: Fingerprint) -> Arc<PqPinnedServerVerifier> {
    Arc::new(PqPinnedServerVerifier::new(expected_pin))
}

/// The Pairing's PQ mTLS 1.3 client config for `key`, optionally presenting
/// `enrollment_token` in its RFC 9925 unsigned leaf CN, pinning `server`, and
/// offering `protocols` via ALPN.
pub fn pinned_tls_config(
    key: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    server: Fingerprint,
    protocols: &[&[u8]],
) -> Arc<rustls::ClientConfig> {
    pq_client_config(
        server,
        key,
        enrollment_token,
        protocols.iter().map(|protocol| protocol.to_vec()).collect(),
    )
    .expect("build PQ pairing client TLS config")
    .config
}

/// The PQ mTLS 1.3 config of the Server whose identity is `key`, pinning
/// `server`'s fingerprint and asking to speak HTTP/2 over it.
pub fn paired_tls_config(
    key: &IdentitySigner,
    server: &IdentitySigner,
) -> Arc<rustls::ClientConfig> {
    pinned_tls_config(key, None, server.fingerprint(), &[b"h2"])
}

/// Runs [`pinned_tls_config`] over `stream`.
pub async fn pinned_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    key: &IdentitySigner,
    enrollment_token: Option<&InviteToken>,
    server: Fingerprint,
    protocols: &[&[u8]],
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    let tls = pinned_tls_config(key, enrollment_token, server, protocols);
    connected(stream, tls).await
}

/// Runs a custom `rustls::ClientConfig` over `stream` (for negative TLS tests
/// such as classical TLS 1.2 or legacy P-256 rejection).
pub async fn connect_raw_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    tls: Arc<rustls::ClientConfig>,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    connected(stream, tls).await
}

async fn connected<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    tls: Arc<rustls::ClientConfig>,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    tokio_rustls::TlsConnector::from(tls)
        .connect(
            rustls::pki_types::ServerName::try_from("localhost").unwrap(),
            stream,
        )
        .await
}

/// Runs the TLS of [`paired_tls_config`] over `stream`.
pub async fn paired_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    key: &IdentitySigner,
    server: &IdentitySigner,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    connected(stream, paired_tls_config(key, server)).await
}

/// A request of `method` for `path`, with no body, stating the protocol this
/// build speaks, as everything a Peer asks does.
pub fn stated(method: Method, path: &str) -> Request<Full<Bytes>> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("x-shaman-protocol-version", PROTOCOL_VERSION)
        .body(Full::default())
        .unwrap()
}

/// `method` `path` of the Serving Server's Session API, as a Peer asks it over
/// its Pairing.
pub fn proxied(method: Method, path: &str) -> Request<Full<Bytes>> {
    stated(method, &format!("/v1/pairing/proxy{path}"))
}

/// A paired Server's HTTP/2 connection to a Serving Server, over the pinned
/// PQ mTLS a join carries, as a Relay way's connection is.
pub struct Multiplexed {
    sender: http2::SendRequest<Full<Bytes>>,
    running: tokio::task::JoinHandle<()>,
}

impl Multiplexed {
    /// Speaks HTTP/2 over `tls`.
    pub async fn over<S>(tls: S) -> std::io::Result<Self>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let (sender, connection) = http2::Builder::new(TokioExecutor::new())
            .handshake(TokioIo::new(tls))
            .await
            .map_err(std::io::Error::other)?;
        let running = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self { sender, running })
    }

    /// Asks `request` of the Serving Server, answering what it goes on saying
    /// for as long as it does.
    pub async fn open(&mut self, request: Request<Full<Bytes>>) -> hyper::body::Incoming {
        let asking = async {
            self.sender.ready().await.unwrap();
            self.sender.send_request(request).await.unwrap()
        };
        let answer = timeout(PROGRESS_DEADLINE, asking)
            .await
            .expect("the Serving Server answers in time");
        assert_eq!(answer.status(), StatusCode::OK);
        answer.into_body()
    }

    /// Asks `request` of the Serving Server: the status it answers, and the
    /// first line of what it goes on saying.
    pub async fn ask_first_line(&mut self, request: Request<Full<Bytes>>) -> (StatusCode, Vec<u8>) {
        let asking = async {
            self.sender.ready().await.unwrap();
            let answer = self.sender.send_request(request).await.unwrap();
            let status = answer.status();
            let mut body = answer.into_body();
            let mut said = Vec::new();
            while let Some(frame) = body.frame().await {
                if let Ok(data) = frame.unwrap().into_data() {
                    said.extend_from_slice(&data);
                }
                if let Some(end) = said.iter().position(|byte| *byte == b'\n') {
                    said.truncate(end);
                    break;
                }
            }
            (status, said)
        };
        timeout(PROGRESS_DEADLINE, asking)
            .await
            .expect("the Serving Server says something in time")
    }

    /// Asks `request` of the Serving Server: the status it answers, and what
    /// it says.
    pub async fn ask(
        &mut self,
        request: Request<Full<Bytes>>,
    ) -> std::io::Result<(StatusCode, Bytes)> {
        let asking = async {
            self.sender.ready().await.map_err(std::io::Error::other)?;
            let answer = self
                .sender
                .send_request(request)
                .await
                .map_err(std::io::Error::other)?;
            let status = answer.status();
            let said = answer
                .into_body()
                .collect()
                .await
                .map_err(std::io::Error::other)?
                .to_bytes();
            Ok((status, said))
        };
        timeout(PROGRESS_DEADLINE, asking)
            .await
            .expect("the Serving Server settles the request in time")
    }

    /// Asks the Serving Server for its health, as a paired Server does: the
    /// status it answers.
    pub async fn health(&mut self) -> std::io::Result<StatusCode> {
        Ok(self.ask(stated(Method::GET, "/health")).await?.0)
    }

    /// Takes the enrollment `phase` to the Serving Server, as a redeeming
    /// Server does (the enrollment token travels in the RFC 9925 client leaf
    /// CN, never in the HTTP request body).
    pub async fn enroll(&mut self, phase: &str) {
        let enrollment = serde_json::to_vec(&serde_json::json!({
            "protocol_version": PROTOCOL_VERSION,
            "phase": phase,
        }))
        .unwrap();
        let enrollment = Request::post("https://localhost/v1/pairing/enroll")
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .body(Full::new(enrollment.into()))
            .unwrap();
        let (status, said) = self.ask(enrollment).await.expect("enroll");
        assert_eq!(
            status,
            StatusCode::OK,
            "enrollment phase failed: {}",
            String::from_utf8_lossy(&said)
        );
    }

    /// Whether the connection has ended, before the deadline.
    pub async fn ended(&mut self) -> bool {
        timeout(PROGRESS_DEADLINE, &mut self.running).await.is_ok()
    }
}
