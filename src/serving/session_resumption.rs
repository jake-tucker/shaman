//! Every connection the Serving side takes is judged by [`PinnedPeers`] in a
//! full TLS handshake, dialled to its listener or carried by a Relay
//! (ADR-0108): a dialer keeping every session ticket it is given is given
//! none, so no key let in before is let in again on the strength of that.
//!
//! [`PinnedPeers`]: super::PinnedPeers

use std::{
    net::Ipv4Addr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper::client::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::{
    AlertDescription, ClientConfig, DigitallySignedStruct, Error as TlsError, HandshakeKind,
    NamedGroup, SignatureScheme,
    client::{
        ClientSessionMemoryCache, ClientSessionStore, Resumption, Tls12ClientSessionValue,
        Tls13ClientSessionValue,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio::{io::AsyncReadExt as _, net::TcpStream};
use tokio_rustls::{TlsConnector, client::TlsStream};

use super::{IdentityKey, REVOKED_PEERS_FILE, ServingController};
use crate::{
    pairing::{
        ByteStream, EnrollmentPhase, EnrollmentRequest, IdentityMaterial, MULTIPLEXED,
        PAIRING_PROTOCOL_HEADER, PAIRING_WITHDRAWAL_PATH, SERVING_IDENTITY_NAME, crypto_provider,
        fingerprint, parse_invite, public_key_from_certificate,
    },
    protocol::{IssueInviteRequest, PROTOCOL_VERSION, ServingSettings, Way},
};

/// Long enough for anything here to have come, on however loaded a machine.
const DEADLINE: Duration = Duration::from_secs(30);

/// How a connection comes to the Serving side, each kind taken over a TLS
/// configuration of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reached {
    Listener,
    Relay,
}

const EITHER_WAY: [Reached; 2] = [Reached::Listener, Reached::Relay];

/// Keeps every session ticket a Serving Server gives, to resume by, and
/// counts them.
#[derive(Debug)]
struct Tickets {
    kept: ClientSessionMemoryCache,
    given: AtomicUsize,
}

impl ClientSessionStore for Tickets {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        self.kept.set_kx_hint(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.kept.kx_hint(server_name)
    }

    fn set_tls12_session(&self, server_name: ServerName<'static>, value: Tls12ClientSessionValue) {
        self.kept.set_tls12_session(server_name, value);
    }

    fn tls12_session(&self, server_name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        self.kept.tls12_session(server_name)
    }

    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        self.kept.remove_tls12_session(server_name);
    }

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: Tls13ClientSessionValue,
    ) {
        self.given.fetch_add(1, Ordering::AcqRel);
        self.kept.insert_tls13_ticket(server_name, value);
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<Tls13ClientSessionValue> {
        self.kept.take_tls13_ticket(server_name)
    }
}

/// Takes a Serving Server by its key alone, as a redeeming Server does.
#[derive(Debug)]
struct ServingKey(Vec<u8>);

impl ServerCertVerifier for ServingKey {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        assert_eq!(public_key_from_certificate(end_entity)?, self.0);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let algorithms = crypto_provider().signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, &algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let algorithms = crypto_provider().signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, &algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A Server under test, Serving at a loopback listener and taking what a
/// Relay carries.
struct Serving {
    controller: ServingController,
    key: Vec<u8>,
}

impl Serving {
    async fn start(data: &Path) -> Self {
        let controller =
            ServingController::for_tests(data, IdentityKey::new(data), "http://127.0.0.1:9");
        controller
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
            })
            .await
            .unwrap();
        let key = controller.identity_key().public_key().await.unwrap();
        Self { controller, key }
    }

    /// The token of an Invite it issues.
    async fn invites(&self) -> String {
        let invite = self
            .controller
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                self.controller.address().unwrap(),
            )]))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message))
            .invite;
        let parsed = parse_invite(&invite).unwrap_or_else(|failure| panic!("{}", failure.message));
        URL_SAFE_NO_PAD.encode(parsed.token)
    }

    /// Enrolls `identity` by a fresh Invite: the dialer that did, presenting
    /// the Invite's certificate, and the token it spent.
    async fn enrolls(&self, by: Reached, identity: &IdentityMaterial) -> (Dialer<'_>, String) {
        let token = self.invites().await;
        let invited = Dialer::of_invite(self, by, identity, &token);
        assert_eq!(invited.enrolls(&token).await, StatusCode::OK, "{by:?}");
        (invited, token)
    }

    /// A connection to it, before its TLS handshake.
    async fn reached(&self, by: Reached) -> Box<dyn ByteStream> {
        match by {
            Reached::Listener => Box::new(
                TcpStream::connect(self.controller.address().unwrap())
                    .await
                    .unwrap(),
            ),
            Reached::Relay => {
                let (far, near) = tokio::io::duplex(64 * 1024);
                let stretch = self.controller.serving().borrow().number;
                self.controller
                    .accept_carried(near, stretch, "https://relay.example.com");
                Box::new(far)
            }
        }
    }
}

/// A dialer presenting one certificate by one way, over one TLS
/// configuration that keeps whatever tickets it is given from one connection
/// to the next.
struct Dialer<'serving> {
    serving: &'serving Serving,
    by: Reached,
    tls: TlsConnector,
    tickets: Arc<Tickets>,
}

impl<'serving> Dialer<'serving> {
    fn presenting(
        serving: &'serving Serving,
        by: Reached,
        identity: &IdentityMaterial,
        certificate: Vec<u8>,
    ) -> Self {
        let tickets = Arc::new(Tickets {
            kept: ClientSessionMemoryCache::new(32),
            given: AtomicUsize::new(0),
        });
        let mut tls = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ServingKey(serving.key.clone())))
            .with_client_cert_resolver(identity.signer.tls_client_identity(certificate).unwrap());
        tls.alpn_protocols = vec![MULTIPLEXED.to_vec()];
        tls.enable_sni = false;
        tls.resumption = Resumption::store(tickets.clone());
        Self {
            serving,
            by,
            tls: TlsConnector::from(Arc::new(tls)),
            tickets,
        }
    }

    /// One presenting `identity`'s own certificate, as an enrolled Peer does.
    fn of_peer(serving: &'serving Serving, by: Reached, identity: &IdentityMaterial) -> Self {
        Self::presenting(serving, by, identity, identity.certificate.clone())
    }

    /// One presenting the certificate `identity` redeems the Invite of
    /// `token` by.
    fn of_invite(
        serving: &'serving Serving,
        by: Reached,
        identity: &IdentityMaterial,
        token: &str,
    ) -> Self {
        let mut params = rcgen::CertificateParams::new(Vec::new()).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, format!("shaman-invite-{token}"));
        let certificate = identity.signer.self_signed(params).unwrap();
        Self::presenting(serving, by, identity, certificate)
    }

    async fn dial(&self) -> std::io::Result<TlsStream<Box<dyn ByteStream>>> {
        let stream = self.serving.reached(self.by).await;
        let name = ServerName::try_from(SERVING_IDENTITY_NAME).unwrap();
        let stream = tokio::time::timeout(DEADLINE, self.tls.connect(name, stream))
            .await
            .expect("the handshake ends")?;
        assert_eq!(
            stream.get_ref().1.handshake_kind(),
            Some(HandshakeKind::Full),
            "{:?}: no connection resumes another",
            self.by
        );
        Ok(stream)
    }

    /// The status `request` is answered with over a connection of its own,
    /// having been given no ticket by the time it is: a Server gives its
    /// tickets as the handshake ends, ahead of any answer.
    async fn asks(&self, request: Request<Body>) -> StatusCode {
        let stream = self.dial().await.unwrap();
        let (mut sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .unwrap();
        let connection = tokio::spawn(connection);
        let answer = tokio::time::timeout(DEADLINE, sender.send_request(request))
            .await
            .expect("an answer comes")
            .unwrap_or_else(|error| panic!("{:?}: {error:?}", self.by));
        assert_eq!(
            self.tickets.given.load(Ordering::Acquire),
            0,
            "{:?}: the Serving side gives no ticket",
            self.by
        );
        connection.abort();
        answer.status()
    }

    async fn health(&self) -> StatusCode {
        self.asks(request(Method::GET, "/health", Body::empty()))
            .await
    }

    async fn withdraws(&self) -> StatusCode {
        self.asks(request(
            Method::POST,
            PAIRING_WITHDRAWAL_PATH,
            Body::empty(),
        ))
        .await
    }

    async fn enrolls(&self, token: &str) -> StatusCode {
        let body = serde_json::to_vec(&EnrollmentRequest {
            token: token.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            phase: EnrollmentPhase::Commit,
            hostname: Some("laptop".to_owned()),
            offer: None,
        })
        .unwrap();
        self.asks(request(Method::POST, "/v1/pairing/enroll", body.into()))
            .await
    }

    /// Dials, and is refused in the handshake, for the certificate presented.
    /// A TLS 1.3 client has done its part of the handshake by the time that
    /// is judged, so it learns of the refusal as it first reads.
    async fn is_refused_in_the_handshake(&self) {
        let refused = match self.dial().await {
            Ok(mut stream) => tokio::time::timeout(DEADLINE, stream.read_u8())
                .await
                .expect("the Serving side speaks first, or refuses")
                .err()
                .unwrap_or_else(|| panic!("{:?}: the connection was let in", self.by)),
            Err(refused) => refused,
        };
        let alert = refused
            .get_ref()
            .and_then(|error| error.downcast_ref::<TlsError>());
        match alert {
            Some(alert) => assert_eq!(
                *alert,
                TlsError::AlertReceived(AlertDescription::UnknownCA),
                "{:?}",
                self.by
            ),
            // A socket closed on what it had yet to read may be reset, which
            // can overtake the alert sent just before.
            None => assert!(
                self.by == Reached::Listener
                    && matches!(
                        refused.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::BrokenPipe
                    ),
                "{:?}: {refused:?}",
                self.by
            ),
        }
    }
}

fn request(method: Method, path: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(format!("https://{SERVING_IDENTITY_NAME}{path}"))
        .header(PAIRING_PROTOCOL_HEADER, PROTOCOL_VERSION)
        .header("content-type", "application/json")
        .body(body)
        .unwrap()
}

/// Either TLS configuration holds no sessions and gives no tickets. Either
/// setting alone has a Server give none, so what a dialer is given cannot
/// tell that both stand.
#[tokio::test]
async fn neither_serving_tls_configuration_keeps_sessions_or_gives_tickets() {
    let data = tempfile::tempdir().unwrap();
    let controller = ServingController::for_tests(
        data.path(),
        IdentityKey::new(data.path()),
        "http://127.0.0.1:9",
    );

    let tls = controller.serving_tls(IdentityMaterial::fresh()).unwrap();

    for (by, tls) in [
        (Reached::Listener, tls.listener),
        (Reached::Relay, tls.carried),
    ] {
        assert!(!tls.config().session_storage.can_cache(), "{by:?}");
        assert_eq!(tls.config().send_tls13_tickets, 0, "{by:?}");
    }
}

/// A Peer that withdrew is a stranger from then on, refused in the handshake
/// though it kept whatever it was given while it was enrolled.
#[tokio::test]
async fn a_withdrawn_peer_is_refused_in_the_handshake_though_it_keeps_tickets() {
    for by in EITHER_WAY {
        let data = tempfile::tempdir().unwrap();
        let serving = Serving::start(data.path()).await;
        let identity = IdentityMaterial::fresh();
        serving.enrolls(by, &identity).await;

        let peer = Dialer::of_peer(&serving, by, &identity);
        assert_eq!(peer.health().await, StatusCode::OK);
        assert_eq!(peer.withdraws().await, StatusCode::NO_CONTENT);
        assert!(serving.controller.list_peers().is_empty());

        peer.is_refused_in_the_handshake().await;

        serving.controller.shutdown().await;
    }
}

/// The certificate an Invite was redeemed by opens nothing once the Pairing
/// it formed is over, full handshake or not: the key it names spent the
/// token. A machine that comes to the same Invite too late is let in as far
/// as being told it is spent.
#[tokio::test]
async fn a_spent_invites_certificate_is_refused_in_the_handshake_once_its_peer_withdraws() {
    for by in EITHER_WAY {
        let data = tempfile::tempdir().unwrap();
        let serving = Serving::start(data.path()).await;
        let identity = IdentityMaterial::fresh();
        let (invited, token) = serving.enrolls(by, &identity).await;
        assert_eq!(
            invited.health().await,
            StatusCode::OK,
            "its key is an enrolled Peer's, whatever certificate names it"
        );
        let peer = Dialer::of_peer(&serving, by, &identity);
        assert_eq!(peer.withdraws().await, StatusCode::NO_CONTENT);

        invited.is_refused_in_the_handshake().await;

        let late = Dialer::of_invite(&serving, by, &IdentityMaterial::fresh(), &token);
        assert_eq!(late.enrolls(&token).await, StatusCode::GONE);

        serving.controller.shutdown().await;
    }
}

/// Withdrawing leaves nothing against the key: it pairs again by a fresh
/// Invite, and is let in as the Peer it then is.
#[tokio::test]
async fn a_withdrawn_key_pairs_again_by_a_fresh_invite() {
    for by in EITHER_WAY {
        let data = tempfile::tempdir().unwrap();
        let serving = Serving::start(data.path()).await;
        let identity = IdentityMaterial::fresh();
        serving.enrolls(by, &identity).await;
        let peer = Dialer::of_peer(&serving, by, &identity);
        assert_eq!(peer.withdraws().await, StatusCode::NO_CONTENT);
        peer.is_refused_in_the_handshake().await;

        serving.enrolls(by, &identity).await;

        assert_eq!(peer.health().await, StatusCode::OK);
        assert_eq!(serving.controller.list_peers().len(), 1);

        serving.controller.shutdown().await;
    }
}

/// A Peer its Serving Server removed is let through the handshake by its
/// tombstone, to be told it was revoked, in a full handshake of its own.
#[tokio::test]
async fn a_removed_peer_is_told_401_over_a_full_handshake_though_it_keeps_tickets() {
    for by in EITHER_WAY {
        let data = tempfile::tempdir().unwrap();
        let serving = Serving::start(data.path()).await;
        let identity = IdentityMaterial::fresh();
        serving.enrolls(by, &identity).await;
        let peer = Dialer::of_peer(&serving, by, &identity);
        assert_eq!(peer.health().await, StatusCode::OK);

        let id = fingerprint(identity.public_key());
        serving
            .controller
            .remove_peer(&id)
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let revoked = std::fs::read(data.path().join(REVOKED_PEERS_FILE)).unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<String>>(&revoked).unwrap(),
            [id]
        );

        assert_eq!(peer.health().await, StatusCode::UNAUTHORIZED);

        serving.controller.shutdown().await;
    }
}
