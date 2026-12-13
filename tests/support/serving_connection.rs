//! A connection to a Serving Server spoken by the test with the identity key
//! of a Server paired with it, or of one that is not: the Pairing's pinned-key
//! TLS, and HTTP/2 over it, for what no real Server would ask or present.

use std::sync::Arc;

use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode, body::Bytes, client::conn::http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rcgen::{KeyPair, PublicKeyData as _};
use shaman::protocol::PROTOCOL_VERSION;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::timeout,
};

use super::PROGRESS_DEADLINE;

/// The identity key of the Server keeping its data in `data`, once it has
/// Served or redeemed an Invite.
pub fn identity_in(data: &std::path::Path) -> KeyPair {
    let key =
        std::fs::read(data.join("server-identity.pk8")).expect("read the Server's identity key");
    KeyPair::try_from(key.as_slice()).expect("decode the identity key")
}

/// Takes a Serving Server by its identity key alone.
#[derive(Debug)]
pub struct PinnedTestServerCertificate {
    pub expected_public_key: Vec<u8>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedTestServerCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if public_key_from_certificate(end_entity.as_ref()) != self.expected_public_key {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ));
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        shaman_tls::testing::ring_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The public key `certificate` is of.
pub fn public_key_from_certificate(certificate: &[u8]) -> Vec<u8> {
    let (_, certificate) = x509_parser::parse_x509_certificate(certificate)
        .expect("parse Serving identity certificate");
    certificate.public_key().raw.to_vec()
}

/// A certificate naming `name`, for a Server's identity key to sign.
pub fn client_certificate(name: &str) -> rcgen::CertificateParams {
    rcgen::CertificateParams::new(vec![name.to_owned()]).unwrap()
}

/// The Pairing's TLS in `versions` alone, as the Server whose identity key is
/// `key` presenting a certificate of `certificate`, pinning the Serving
/// Server's identity key `server`, and asking to speak one of `protocols`
/// over it.
pub fn pinned_tls_config(
    key: &KeyPair,
    certificate: rcgen::CertificateParams,
    server: Vec<u8>,
    versions: &[&'static rustls::SupportedProtocolVersion],
    protocols: &[&[u8]],
) -> rustls::ClientConfig {
    let certificate = certificate.self_signed(key).unwrap();
    let mut tls =
        rustls::ClientConfig::builder_with_provider(Arc::new(shaman_tls::testing::ring_provider()))
            .with_protocol_versions(versions)
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedTestServerCertificate {
                expected_public_key: server,
            }))
            .with_client_auth_cert(
                vec![certificate.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(
                    rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()),
                ),
            )
            .unwrap();
    tls.alpn_protocols = protocols.iter().map(|protocol| protocol.to_vec()).collect();
    tls
}

/// The TLS of the Server whose identity key is `key`, pinning `server`'s, as a
/// Relay way's connection runs it: in TLS 1.3 alone, as Shaman does, and
/// asking to speak HTTP/2 over it.
pub fn paired_tls_config(key: &KeyPair, server: &KeyPair) -> rustls::ClientConfig {
    pinned_tls_config(
        key,
        client_certificate("paired-test-client"),
        server.subject_public_key_info(),
        &[&rustls::version::TLS13],
        &[b"h2"],
    )
}

/// Runs the TLS of [`pinned_tls_config`] over `stream`.
pub async fn pinned_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    key: &KeyPair,
    certificate: rcgen::CertificateParams,
    server: Vec<u8>,
    versions: &[&'static rustls::SupportedProtocolVersion],
    protocols: &[&[u8]],
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    let tls = pinned_tls_config(key, certificate, server, versions, protocols);
    connected(stream, tls).await
}

async fn connected<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    tls: rustls::ClientConfig,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    tokio_rustls::TlsConnector::from(Arc::new(tls))
        .connect(
            rustls::pki_types::ServerName::try_from("localhost").unwrap(),
            stream,
        )
        .await
}

/// Runs the TLS of [`paired_tls_config`] over `stream`.
pub async fn paired_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    key: &KeyPair,
    server: &KeyPair,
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
/// TLS a join carries, as a Relay way's connection is.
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

    /// Takes the enrollment `phase` of the Invite whose token is `token` to
    /// the Serving Server, as a redeeming Server does.
    pub async fn enroll(&mut self, token: &str, phase: &str) {
        let enrollment = serde_json::to_vec(&serde_json::json!({
            "token": token,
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
