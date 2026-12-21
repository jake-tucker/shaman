//! Serving through a Relay: a Server whose user chooses to waits there
//! to be reached, and a Server paired with it under the same Account that
//! asks for it is joined to it there, the two seeing only each other's keys
//! through it. The asking side is spoken by the test with that Server's own
//! identity key, so it can say what no real Server would; a real Server
//! asking is covered in [`super::pairing`].

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use hyper::StatusCode;
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, ManagedEvent},
    protocol::{
        IssueInviteRequest, ListenerState, PROTOCOL_VERSION, RedeemInviteRequest, Relay,
        RelayLoginOutcome, RemoteStatus, SessionErrorCode, SettingMutation, SettingsSnapshot, Way,
    },
    server::ServerTimings,
};
use shaman_identity::{Fingerprint, IdentitySigner};
use shaman_pairing::invite_v2::{InviteToken, parse_invite_v2};
use shaman_relay_protocol::{Bytes, Refusal, RelayMessage, ServerMessage};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
    sync::{Notify, oneshot},
    time::timeout,
};

use super::{TestRelay, TestServer, account, greet, heard, scripted_relay, tell};
use crate::support::{
    PROGRESS_DEADLINE,
    relay_voice::{RelayVoice, carried},
    serving_connection::{
        connect_raw_tls, fresh_identity, identity_in, identity_seed_path_in, pinned_tls,
    },
};

pub(super) use crate::support::serving_connection::{Multiplexed, paired_tls};

impl TestRelay {
    /// The Relay as the test speaks to it as a Server.
    pub(super) fn voice(&self) -> RelayVoice {
        RelayVoice {
            at: self.route.address,
            known_as: self.address(),
        }
    }
}

impl TestServer {
    /// Turns Serving on, at the loopback address the test dials and a port
    /// of the operating system's choosing.
    pub(super) async fn serve(&self) {
        for mutation in [
            SettingMutation::ServingPort { value: Some(0) },
            SettingMutation::ServingBindAddress {
                value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            },
            SettingMutation::ServingEnabled { value: Some(true) },
        ] {
            self.client
                .mutate_setting(mutation)
                .await
                .expect("turn Serving on");
        }
    }

    pub(super) async fn stop_serving(&self) {
        self.client
            .mutate_setting(SettingMutation::ServingEnabled { value: Some(false) })
            .await
            .expect("turn Serving off");
    }

    pub(super) fn serving_address(&self) -> SocketAddr {
        self.listening_at().expect("the Server is Serving")
    }

    /// Where the Serving listener listens, if anywhere.
    pub(super) fn listening_at(&self) -> Option<SocketAddr> {
        self.server
            .as_ref()
            .expect("the Server is running")
            .serving_address()
    }

    /// Waits until this Server tells its Client, unasked, that its Serving
    /// listener stands as `reached` says, answering how it stands.
    pub(super) async fn told_listener(
        &mut self,
        reached: impl Fn(&ListenerState) -> bool,
    ) -> ListenerState {
        let telling = timeout(PROGRESS_DEADLINE, async {
            loop {
                match self.client.next().await {
                    Some(ManagedEvent::ServingListener(state, _)) if reached(&state) => {
                        return state;
                    }
                    Some(_) => {}
                    None => panic!("the Client stopped hearing from its Server"),
                }
            }
        });
        telling
            .await
            .unwrap_or_else(|_| panic!("the Client was never told the listener stood as expected"))
    }

    /// Turns the Serving listener on or off, as `on` says, answering the
    /// Settings then in force or why the listener could not follow them.
    pub(super) async fn listen(&self, on: bool) -> anyhow::Result<SettingsSnapshot> {
        self.client
            .mutate_setting(SettingMutation::ServingListener { value: Some(on) })
            .await
    }

    /// The identity key this Server pairs and proves itself by.
    pub(super) fn identity(&self) -> IdentitySigner {
        identity_in(self.config.data_dir())
    }

    pub(super) async fn serve_through(&self, relay: &TestRelay, serve_through: bool) -> Relay {
        self.client
            .set_relay_serve_through(&relay.address(), serve_through)
            .await
            .expect("choose whether the Server Serves through the Relay")
    }

    /// Pairs `redeeming` with this Serving Server by an Invite offering its
    /// listener, `redeeming` naming its Remote `workstation`.
    async fn pair(&self, redeeming: &TestServer) {
        let invite = self
            .client
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                self.serving_address(),
            )]))
            .await
            .expect("issue an Invite");
        redeeming
            .client
            .redeem_invite(RedeemInviteRequest {
                invite: invite.invite,
                name: Some("workstation".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .expect("form a Pairing");
    }
}

/// A Serving Server and a Server paired with it, both logged in at a Relay
/// under one Account, the Serving one Serving through it.
struct ServingThrough {
    relay: TestRelay,
    workstation: TestServer,
    laptop: TestServer,
}

impl ServingThrough {
    async fn start(channel: &str) -> Self {
        Self::with_timings(channel, super::relay_timings()).await
    }

    /// The two Servers so, the workstation running by `timings`.
    async fn with_timings(channel: &str, timings: ServerTimings) -> Self {
        let relay = TestRelay::start().await;
        let workstation =
            TestServer::with_timings(&format!("{channel}-workstation"), timings).await;
        let laptop = TestServer::start(&format!("{channel}-laptop")).await;
        workstation.serve().await;
        workstation.pair(&laptop).await;
        for server in [&workstation, &laptop] {
            server.log_in(&relay, "583231", "octocat").await;
        }
        workstation.serve_through(&relay, true).await;
        Self {
            relay,
            workstation,
            laptop,
        }
    }

    /// Asks the Relay, as the laptop, to be joined to the workstation, until
    /// the workstation waits there and takes the join up.
    async fn join(&self) -> DuplexStream {
        self.relay
            .voice()
            .joined(
                &self.laptop.identity(),
                self.workstation.identity().fingerprint(),
            )
            .await
    }

    async fn shutdown(self) {
        self.laptop.shutdown().await;
        self.workstation.shutdown().await;
    }
}

/// The same, asking to speak nothing in particular, as a direct way's
/// connection does.
async fn direct_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    key: &IdentitySigner,
    server: &IdentitySigner,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>> {
    pinned_tls(stream, key, None, server.fingerprint(), &[]).await
}

/// Asks the Serving Server at the far end of `stream` for its health over
/// HTTP/1.1, as the listener still answers a connection agreeing nothing: the status line it
/// answered, or why it answered nothing.
async fn health<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S) -> std::io::Result<String> {
    stream
        .write_all(
            format!(
                "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\
                 x-shaman-protocol-version: {PROTOCOL_VERSION}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await?;
    let mut response = vec![0_u8; 4096];
    let read = timeout(PROGRESS_DEADLINE, stream.read(&mut response))
        .await
        .expect("the Serving Server settles the request in time")?;
    if read == 0 {
        return Err(std::io::ErrorKind::ConnectionAborted.into());
    }
    Ok(String::from_utf8_lossy(&response[..read])
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned())
}

/// Whether the Serving Server refused, in the TLS handshake, a connection
/// over `stream`: the handshake failing, or — TLS 1.3 finishing the client's
/// side of it before the Serving side has judged its key — the connection
/// ending at once, unanswered in whichever protocol the handshake agreed.
async fn refused_in_handshake<S: AsyncRead + AsyncWrite + Send + Unpin + 'static>(
    tls: std::io::Result<tokio_rustls::client::TlsStream<S>>,
) -> bool {
    let Ok(mut stream) = tls else {
        return true;
    };
    if stream.get_ref().1.alpn_protocol() != Some(b"h2") {
        return health(&mut stream).await.is_err();
    }
    match Multiplexed::over(stream).await {
        Ok(mut multiplexed) => multiplexed.health().await.is_err(),
        Err(_) => true,
    }
}

/// That nothing listens at `address`: a connection there is refused, and its
/// port is free for anything else to take.
pub(super) async fn nothing_listens_at(address: SocketAddr) {
    tokio::net::TcpStream::connect(address)
        .await
        .expect_err("nothing listens there");
    drop(
        tokio::net::TcpListener::bind(address)
            .await
            .unwrap_or_else(|error| panic!("nothing holds {address}: {error}")),
    );
}

/// Whether the connection `stream` stands for has ended.
async fn ended<S: AsyncRead + Unpin>(stream: &mut S) -> bool {
    let mut byte = [0_u8];
    matches!(
        timeout(PROGRESS_DEADLINE, stream.read(&mut byte)).await,
        Ok(Ok(0) | Err(_))
    )
}

#[tokio::test]
async fn serving_through_a_relay_is_off_until_chosen_and_holding_a_login_opens_nothing() {
    let mut relay = TestRelay::start().await;
    let mut workstation = TestServer::start("relay-serve-through-workstation").await;
    let laptop = TestServer::start("relay-serve-through-laptop").await;
    workstation.serve().await;
    workstation.pair(&laptop).await;
    for server in [&workstation, &laptop] {
        server.log_in(&relay, "583231", "octocat").await;
    }
    let address = relay.address();
    let (key, server) = (laptop.identity(), workstation.identity());

    let listed = workstation
        .wait_for_state(&address, shaman::protocol::RelayState::LoggedIn)
        .await;
    assert!(
        !listed.serve_through,
        "Serving through a Relay is off at first"
    );
    relay.route.wait_for_connections(2).await;
    assert_eq!(
        relay.voice().join(&key, server.fingerprint()).await.err(),
        Some(Refusal::NotWaiting),
        "a Serving Server holding a Login at a Relay does not wait there for that alone"
    );

    let chosen = workstation.serve_through(&relay, true).await;
    assert!(chosen.serve_through);
    assert_eq!(chosen.account, Some(account("octocat")));
    assert!(workstation.relay(&address).await.unwrap().serve_through);
    let stored: serde_json::Value = serde_json::from_slice(
        &std::fs::read(workstation.config.data_dir().join("relays.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        stored,
        serde_json::json!([{ "address": address, "logged_in": true, "login_needed": false, "serve_through": true }]),
        "the choice is kept with the Relay's entry"
    );
    let mut stream = Multiplexed::over(
        paired_tls(
            relay.voice().joined(&key, server.fingerprint()).await,
            &key,
            &server,
        )
        .await
        .expect("a paired key opens the pinned TLS through the Relay"),
    )
    .await
    .unwrap();
    assert_eq!(stream.health().await.unwrap(), StatusCode::OK);

    workstation.serve_through(&relay, false).await;
    relay
        .voice()
        .no_longer_waiting(&key, server.fingerprint())
        .await;
    workstation.serve_through(&relay, true).await;
    relay.voice().joined(&key, server.fingerprint()).await;

    workstation.stop_serving().await;
    relay
        .voice()
        .no_longer_waiting(&key, server.fingerprint())
        .await;
    workstation.serve().await;
    relay.voice().joined(&key, server.fingerprint()).await;

    workstation.restart().await;
    workstation.serve().await;
    assert!(
        workstation.relay(&address).await.unwrap().serve_through,
        "the choice outlasts a restart"
    );
    let mut stream = Multiplexed::over(
        paired_tls(
            relay.voice().joined(&key, server.fingerprint()).await,
            &key,
            &server,
        )
        .await
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(stream.health().await.unwrap(), StatusCode::OK);

    let refused = workstation
        .client
        .set_relay_serve_through("https://elsewhere.example.com", true)
        .await
        .expect_err("a Relay the Server holds no entry for");
    assert_eq!(
        super::error_code(&refused),
        shaman::protocol::SessionErrorCode::RelayNotFound
    );

    laptop.shutdown().await;
    workstation.shutdown().await;
}

#[tokio::test]
async fn a_paired_key_completes_a_health_check_through_the_relay_and_an_unknown_key_is_refused() {
    let serving = ServingThrough::start("relay-carried-health").await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());

    // The Relay only carries bytes: the pinned TLS runs end to end inside
    // the join, the Serving Server presenting its own key and judging the
    // laptop's.
    let mut stream = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .expect("the Serving Server presents its own pinned key through the Relay"),
    )
    .await
    .unwrap();
    let status = stream.health().await.expect("a paired key is answered");
    assert_eq!(status, StatusCode::OK);
    let status = stream.health().await.expect("the connection is kept");
    assert_eq!(status, StatusCode::OK);

    let stranger = fresh_identity();
    serving
        .relay
        .voice()
        .log_in(&serving.relay.provider, &stranger, "583231", "octocat")
        .await;
    let carried = serving
        .relay
        .voice()
        .joined(&stranger, workstation.fingerprint())
        .await;
    assert!(
        refused_in_handshake(paired_tls(carried, &stranger, &workstation).await).await,
        "a key no Pairing pins is refused through the Relay as on the listener, \
         whatever Account it is logged in under"
    );

    let other_account = TestServer::start("relay-carried-health-other-account").await;
    other_account
        .log_in(&serving.relay, "99", "someone-else")
        .await;
    assert_eq!(
        serving
            .relay
            .voice()
            .join(&other_account.identity(), workstation.fingerprint())
            .await
            .err(),
        Some(Refusal::DifferentAccounts)
    );
    assert_eq!(
        serving
            .relay
            .voice()
            .join(&laptop, fresh_identity().fingerprint())
            .await
            .err(),
        Some(Refusal::UnknownServer)
    );
    assert_eq!(
        serving
            .relay
            .voice()
            .join(&workstation, laptop.fingerprint())
            .await
            .err(),
        Some(Refusal::NotWaiting),
        "a Server that does not Serve through the Relay is not waiting there"
    );

    other_account.shutdown().await;
    serving.shutdown().await;
}

#[tokio::test]
async fn a_carried_connection_meets_the_acceptor_the_listener_feeds() {
    let serving = ServingThrough::start("relay-carried-acceptor").await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());

    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["tls12-client".to_owned()]).unwrap();
    let mut tls12_config =
        rustls::ClientConfig::builder_with_provider(Arc::new(shaman_tls::testing::ring_provider()))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(
                crate::support::serving_connection::pinned_server_verifier(
                    workstation.fingerprint(),
                ),
            )
            .with_client_auth_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(
                    rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der()),
                ),
            )
            .unwrap();
    tls12_config.alpn_protocols = vec![b"h2".to_vec()];
    let tls12 = connect_raw_tls(serving.join().await, Arc::new(tls12_config)).await;
    assert!(
        refused_in_handshake(tls12).await,
        "TLS 1.2 is refused through the Relay as on the listener"
    );

    // An Invite's token, carried in a redeeming Server's certificate, enrolls
    // that Server through the Relay as it does on the listener.
    let invite = serving
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
            serving.workstation.serving_address(),
        )]))
        .await
        .unwrap();
    let token = invite_token(&invite.invite);
    let redeeming = fresh_identity();
    serving
        .relay
        .voice()
        .log_in(&serving.relay.provider, &redeeming, "583231", "octocat")
        .await;
    let mut enrolling = Multiplexed::over(
        pinned_tls(
            serving
                .relay
                .voice()
                .joined(&redeeming, workstation.fingerprint())
                .await,
            &redeeming,
            Some(&token),
            workstation.fingerprint(),
            &[b"h2"],
        )
        .await
        .expect("an Invite's token opens the pinned TLS through the Relay"),
    )
    .await
    .unwrap();
    enrolling.enroll("prepare").await;
    enrolling.enroll("commit").await;
    let fingerprint = redeeming.fingerprint().to_hex();
    let peers = serving.workstation.client.list_peers().await.unwrap();
    assert!(
        peers.iter().any(|peer| peer.id == fingerprint),
        "the key enrolled through the Relay is a Peer"
    );
    let mut stream = Multiplexed::over(
        paired_tls(
            serving
                .relay
                .voice()
                .joined(&redeeming, workstation.fingerprint())
                .await,
            &redeeming,
            &workstation,
        )
        .await
        .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(stream.health().await.unwrap(), StatusCode::OK);

    // A revoked key is answered through the Relay as on the listener: let
    // through as a tombstone, so its Server tells revocation from a dropped
    // connection, and refused what it asks.
    let laptop_peer = laptop.fingerprint().to_hex();
    serving
        .workstation
        .client
        .remove_peer(&laptop_peer)
        .await
        .unwrap();
    let dialled = tokio::net::TcpStream::connect(serving.workstation.serving_address())
        .await
        .unwrap();
    let mut direct = direct_tls(dialled, &laptop, &workstation).await.unwrap();
    let on_the_listener = health(&mut direct).await.unwrap();
    assert!(on_the_listener.contains("401"), "{on_the_listener}");
    let mut carried = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(carried.health().await.unwrap(), StatusCode::UNAUTHORIZED);

    serving.shutdown().await;
}

/// A connection a Relay carries is taken only to speak HTTP/2, as a Relay
/// way's always asks, so the keepalive a joined stream is judged by end to
/// end holds for every connection that comes through a Relay: one asking to
/// speak anything else, or nothing in particular, is refused in its
/// handshake. One dialled to the listener that agrees nothing speaks
/// HTTP/1.1.
#[tokio::test]
async fn a_connection_a_relay_carries_is_taken_only_to_speak_http2() {
    let serving = ServingThrough::start("relay-carried-http2-only").await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());

    for protocols in [&[][..], &[&b"http/1.1"[..]]] {
        let tls = pinned_tls(
            serving.join().await,
            &laptop,
            None,
            workstation.fingerprint(),
            protocols,
        )
        .await;
        assert!(
            refused_in_handshake(tls).await,
            "a carried connection asking to speak {protocols:?} is refused"
        );
    }
    let mut multiplexed = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .expect("a carried connection asking to speak HTTP/2 is taken"),
    )
    .await
    .unwrap();
    assert_eq!(multiplexed.health().await.unwrap(), StatusCode::OK);

    let dialled = tokio::net::TcpStream::connect(serving.workstation.serving_address())
        .await
        .unwrap();
    let mut direct = direct_tls(dialled, &laptop, &workstation).await.unwrap();
    let status = health(&mut direct).await.unwrap();
    assert!(
        status.starts_with("HTTP/1.1 200"),
        "the listener speaks HTTP/1.1 to a connection asking nothing in particular: {status}"
    );

    serving.shutdown().await;
}

/// A connection a Relay carries that finishes its handshake agreeing to
/// speak HTTP/2 and then never begins to is let go within the handshake
/// timeout, as one that never finishes its handshake is: no keepalive judges
/// it until HTTP/2 is under way. One that begins HTTP/2 carries on past that
/// time.
#[tokio::test]
async fn a_carried_connection_that_never_begins_http2_is_let_go_within_the_handshake_timeout() {
    let serving = ServingThrough::with_timings(
        "relay-carried-http2-startup",
        super::relay_timings().with_serving_handshake_timeout(Duration::from_millis(200)),
    )
    .await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());

    let mut silent = paired_tls(serving.join().await, &laptop, &workstation)
        .await
        .expect("the pinned TLS is finished, HTTP/2 agreed");
    assert!(
        crate::server_integration::ends(&mut silent).await,
        "a carried connection that never begins HTTP/2 is let go"
    );

    let mut begun = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        begun.health().await.unwrap(),
        StatusCode::OK,
        "one that begins HTTP/2 carries on past the handshake timeout"
    );

    serving.shutdown().await;
}

/// The token an Invite carries.
fn invite_token(invite: &str) -> InviteToken {
    parse_invite_v2(invite).unwrap().token
}

#[tokio::test]
async fn removing_a_peer_closes_its_relay_carried_connections_as_it_closes_its_listener_ones() {
    let serving = ServingThrough::start("relay-carried-revocation").await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());
    let mut carried = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(carried.health().await.unwrap(), StatusCode::OK);
    let mut direct = crate::server_integration::open_paired_health_connection(
        serving.workstation.serving_address(),
        &identity_seed_path_in(serving.laptop.config.data_dir()),
        workstation.fingerprint(),
    )
    .await;

    let peer = laptop.fingerprint().to_hex();
    serving.workstation.client.remove_peer(&peer).await.unwrap();
    assert!(
        carried.ended().await,
        "removing the Peer closes what the Relay carried for it"
    );
    assert!(ended(&mut direct).await);

    serving.shutdown().await;
}

#[tokio::test]
async fn a_server_serving_through_a_relay_waits_there_again_on_its_own_after_the_relay_restarts() {
    let mut serving = ServingThrough::start("relay-carried-relay-restart").await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());
    let mut stream = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(stream.health().await.unwrap(), StatusCode::OK);

    serving.relay.restart().await;
    assert!(
        stream.ended().await,
        "a restarting Relay drops what it carried"
    );
    let mut stream = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .expect("the Serving Server waits at the restarted Relay with nobody at it"),
    )
    .await
    .unwrap();
    assert_eq!(stream.health().await.unwrap(), StatusCode::OK);

    serving.shutdown().await;
}

/// A stand-in Relay that logs a Serving Server in, hears it wait, asks one
/// join of it, and holds the connection it takes the join up on until the
/// test releases it; then makes the join and runs the Pairing's TLS over it
/// as a Server would, telling the test whether the Serving side took the
/// connection.
struct HeldTakeUp {
    address: String,
    /// Says the Server has taken the join up, and waits to be told it is
    /// made.
    accepting: Arc<Notify>,
    release: Arc<Notify>,
    taken: oneshot::Receiver<bool>,
    _answering: tokio::task::JoinHandle<()>,
}

impl HeldTakeUp {
    async fn start(serving_key: Fingerprint) -> Self {
        let accepting = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let (taken, taken_rx) = oneshot::channel();
        let taken = Arc::new(Mutex::new(Some(taken)));
        // Each time the Server waits it is asked a join of its own, so the
        // first is told apart from any asked of it as it waits again.
        let waits = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let script = {
            let (accepting, release) = (accepting.clone(), release.clone());
            move |mut socket: super::RelaySocket, relay: String, _: usize| {
                let (accepting, release, taken, waits) = (
                    accepting.clone(),
                    release.clone(),
                    taken.clone(),
                    waits.clone(),
                );
                async move {
                    if !greet(&mut socket, &relay).await {
                        return;
                    }
                    match heard(&mut socket).await {
                        Some(ServerMessage::BeginLogin { .. }) => {
                            tell(
                                &mut socket,
                                &RelayMessage::LoginStarted {
                                    verification_uri: "https://login.example.com".to_owned(),
                                    user_code: "CODE-HELD".to_owned(),
                                    expires_in_seconds: 900,
                                },
                            )
                            .await;
                            tell(
                                &mut socket,
                                &RelayMessage::LoginDone {
                                    account: shaman_relay_protocol::Account {
                                        provider: "scripted".to_owned(),
                                        username: "octocat".to_owned(),
                                    },
                                },
                            )
                            .await;
                            while heard(&mut socket).await.is_some() {}
                        }
                        Some(ServerMessage::Wait) => {
                            let wait = waits.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                            tell(&mut socket, &RelayMessage::Waiting).await;
                            tell(
                                &mut socket,
                                &RelayMessage::Reach {
                                    join: Bytes(vec![wait; 32]),
                                },
                            )
                            .await;
                            while heard(&mut socket).await.is_some() {}
                        }
                        // A join asked as the Server waits again is held
                        // and never made.
                        Some(ServerMessage::Accept { join }) if join.0 != [0; 32] => {
                            while heard(&mut socket).await.is_some() {}
                        }
                        Some(ServerMessage::Accept { .. }) => {
                            accepting.notify_one();
                            release.notified().await;
                            tell(&mut socket, &RelayMessage::Joined).await;
                            let tls = pinned_tls(
                                carried(socket),
                                &fresh_identity(),
                                None,
                                serving_key,
                                &[b"h2"],
                            )
                            .await;
                            if let Some(taken) = taken.lock().unwrap().take() {
                                let _ = taken.send(tls.is_ok());
                            }
                        }
                        Some(ServerMessage::Forget) => {
                            tell(&mut socket, &RelayMessage::Forgotten).await;
                        }
                        _ => {}
                    }
                }
            }
        };
        let (address, answering) = scripted_relay(script).await;
        Self {
            address,
            accepting,
            release,
            taken: taken_rx,
            _answering: answering,
        }
    }

    /// Whether the Serving side took the connection the join carried, once
    /// the test releases it.
    async fn released(self) -> bool {
        self.release.notify_one();
        timeout(PROGRESS_DEADLINE, self.taken)
            .await
            .expect("the held join is tried in time")
            .expect("the stand-in Relay tries the held join")
    }
}

/// Has `server`, Serving through a stand-in Relay, take up a join it asks
/// and holds; does `meanwhile` with the server and the Relay's address while
/// the join is held; and answers whether the Serving side took the
/// connection once the join was made.
async fn hold_a_take_up<F, Fut>(channel: &str, meanwhile: F) -> bool
where
    F: FnOnce(TestServer, String) -> Fut,
    Fut: std::future::Future<Output = TestServer>,
{
    let server = TestServer::start(channel).await;
    server.serve().await;
    let held = HeldTakeUp::start(server.identity().fingerprint()).await;
    server.client.add_relay(held.address.clone()).await.unwrap();
    server
        .client
        .set_relay_serve_through(&held.address, true)
        .await
        .unwrap();
    server
        .client
        .begin_relay_login(&held.address)
        .await
        .expect("begin a login at the stand-in Relay");
    let login = server
        .client
        .follow_relay_login(&held.address)
        .await
        .unwrap();
    assert!(
        matches!(login.outcome, RelayLoginOutcome::Done { .. }),
        "{login:?}"
    );
    timeout(PROGRESS_DEADLINE, held.accepting.notified())
        .await
        .expect("the Server takes the join up");

    let server = meanwhile(server, held.address.clone()).await;
    let taken = held.released().await;
    server.shutdown().await;
    taken
}

#[tokio::test]
async fn a_join_taken_up_is_handed_to_the_serving_side_once_made() {
    assert!(
        hold_a_take_up("relay-held-take-up", |server, _| async { server }).await,
        "a join taken up and then made reaches the Serving side's acceptor"
    );
}

#[tokio::test]
async fn a_join_taken_up_before_serve_through_is_turned_off_is_not_handed_on_after() {
    let taken = hold_a_take_up(
        "relay-held-take-up-serve-through",
        |server, address| async move {
            server
                .client
                .set_relay_serve_through(&address, false)
                .await
                .unwrap();
            server
        },
    )
    .await;
    assert!(
        !taken,
        "nothing is taken through a Relay the Server no longer Serves through"
    );
}

#[tokio::test]
async fn a_join_taken_up_before_its_relay_is_removed_is_not_handed_on_after() {
    let taken = hold_a_take_up("relay-held-take-up-removal", |server, address| async move {
        server.client.remove_relay(&address).await.unwrap();
        server
    })
    .await;
    assert!(
        !taken,
        "nothing is taken through a Relay the Server no longer holds"
    );
}

#[tokio::test]
async fn a_join_taken_up_before_serve_through_is_turned_off_and_on_again_is_not_handed_on() {
    let taken = hold_a_take_up(
        "relay-held-take-up-off-and-on",
        |server, address| async move {
            for serve_through in [false, true] {
                server
                    .client
                    .set_relay_serve_through(&address, serve_through)
                    .await
                    .unwrap();
            }
            server
        },
    )
    .await;
    assert!(
        !taken,
        "a join taken up before Serving through the Relay was turned off is not handed on once \
         it is turned on again"
    );
}

/// Turning the listener off closes it, and every connection dialled to it —
/// so a Peer that reaches the Server only there finds it Unreachable — and
/// turning it on listens again where it did; neither disturbs the Server's
/// Clients, its connection to the Relay, or what the Relay carries. A port
/// taken meanwhile is said to be, and the Relay carries as before.
#[tokio::test]
async fn turning_the_listener_off_and_on_closes_what_was_dialled_and_leaves_what_the_relay_carries()
{
    // So long a handshake timeout that a connection dialled to the listener
    // is let go within the test only by the listener's closing.
    let serving = ServingThrough::with_timings(
        "relay-listener-turned",
        super::relay_timings().with_serving_handshake_timeout(Duration::from_secs(600)),
    )
    .await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());
    let laptop_key = identity_seed_path_in(serving.laptop.config.data_dir());
    // The listener opens again where it was, where the laptop, paired with
    // it there alone, finds it.
    let listened = serving.workstation.serving_address();
    serving
        .workstation
        .client
        .mutate_setting(SettingMutation::ServingPort {
            value: Some(listened.port()),
        })
        .await
        .expect("keep the listener's port");
    let mut carried = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(carried.health().await.unwrap(), StatusCode::OK);
    // Dialled first, and taken first, so it is handshaking — and saying
    // nothing — by the time the connection dialled after it is answered.
    let mut handshaking = tokio::net::TcpStream::connect(listened).await.unwrap();
    let mut direct = crate::server_integration::open_paired_health_connection(
        listened,
        &laptop_key,
        workstation.fingerprint(),
    )
    .await;
    let relay_connections = serving.relay.route.opened_connections();

    let turned = serving
        .workstation
        .listen(false)
        .await
        .expect("turn the listener off");
    assert!(!turned.settings.serving.listener && turned.settings.serving.enabled);
    assert_eq!(serving.workstation.listening_at(), None);
    nothing_listens_at(listened).await;
    assert!(
        ended(&mut direct).await,
        "a connection dialled to the listener closes with it"
    );
    assert!(
        ended(&mut handshaking).await,
        "one yet to finish its handshake among them"
    );
    assert_eq!(
        carried.health().await.unwrap(),
        StatusCode::OK,
        "what the Relay carries stands"
    );
    assert_eq!(
        serving
            .laptop
            .client
            .probe_remote("workstation")
            .await
            .expect("probe the Remote")
            .status,
        RemoteStatus::Unavailable,
        "a Peer paired with the listener alone finds the Server Unreachable"
    );
    serving
        .workstation
        .client
        .list_peers()
        .await
        .expect("the Server's own Client goes on as before");

    // The port taken meanwhile, the listener cannot open there, and says so.
    let occupant = tokio::net::TcpListener::bind(listened).await.unwrap();
    let refused = serving
        .workstation
        .listen(true)
        .await
        .expect_err("a listener cannot open at a port taken");
    assert!(
        format!("{refused:#}").contains(&format!("bind Serving listener to {listened}")),
        "{refused:#}"
    );
    assert_eq!(serving.workstation.listening_at(), None);
    let invite = serving
        .workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(listened)]))
        .await
        .expect_err("an Invite offers no address the listener could not open at");
    assert_eq!(
        super::error_code(&invite),
        SessionErrorCode::InvalidInviteWays
    );
    assert!(
        format!("{invite:#}").contains(&format!(
            "the Serving listener is not listening (bind Serving listener to {listened}"
        )),
        "{invite:#}"
    );
    assert_eq!(
        carried.health().await.unwrap(),
        StatusCode::OK,
        "the Relay carries as before"
    );
    drop(occupant);

    serving
        .workstation
        .listen(true)
        .await
        .expect("the port free again, the listener opens there");
    assert_eq!(serving.workstation.listening_at(), Some(listened));
    crate::server_integration::open_paired_health_connection(
        listened,
        &laptop_key,
        workstation.fingerprint(),
    )
    .await;
    serving
        .laptop
        .wait_for_remote(RemoteStatus::Available)
        .await;
    assert_eq!(carried.health().await.unwrap(), StatusCode::OK);
    assert_eq!(
        serving.relay.route.opened_connections(),
        relay_connections,
        "neither Server connected to the Relay again"
    );

    serving.shutdown().await;
}

/// Changes of the listener asked for at once, each arriving while another
/// is put in force, end with it as the Settings last say: every opening
/// finds the port the one before let go, and nothing listens once it is
/// off.
#[tokio::test]
async fn the_listener_turned_off_and_on_at_once_ends_as_the_settings_last_say() {
    let serving = ServingThrough::start("relay-listener-flipped").await;
    let (laptop, workstation) = (serving.laptop.identity(), serving.workstation.identity());
    let listened = serving.workstation.serving_address();
    serving
        .workstation
        .client
        .mutate_setting(SettingMutation::ServingPort {
            value: Some(listened.port()),
        })
        .await
        .expect("keep the listener's port");
    let mut carried = Multiplexed::over(
        paired_tls(serving.join().await, &laptop, &workstation)
            .await
            .unwrap(),
    )
    .await
    .unwrap();

    let flips = [false, true, false, true, false, false, true, false, true];
    let answers =
        futures_util::future::join_all(flips.map(|on| serving.workstation.listen(on))).await;
    for answer in answers {
        answer.expect("each change is put in force, a listener opening where the last closed");
    }
    let in_force = serving
        .workstation
        .client
        .mutate_setting(SettingMutation::AppearanceShowIcons { value: None })
        .await
        .expect("read the Settings in force");
    assert_eq!(
        serving.workstation.listening_at(),
        in_force.settings.serving.listener.then_some(listened),
        "the listener stands as the Settings last say"
    );

    serving
        .workstation
        .listen(false)
        .await
        .expect("turn the listener off");
    nothing_listens_at(listened).await;
    serving.workstation.listen(true).await.expect("and on");
    tokio::net::TcpStream::connect(listened)
        .await
        .expect("one listener listens");
    assert_eq!(
        carried.health().await.unwrap(),
        StatusCode::OK,
        "and the Relay carried through it all"
    );

    serving.shutdown().await;
}

#[tokio::test]
async fn a_join_taken_up_before_the_listener_is_turned_off_and_on_again_is_still_handed_on() {
    let taken = hold_a_take_up("relay-held-take-up-listener", |server, _| async move {
        for on in [false, true] {
            server.listen(on).await.expect("turn the listener");
        }
        server
    })
    .await;
    assert!(
        taken,
        "turning the listener begins no other stretch of Serving, and the Server's waiting at \
         the Relay stands"
    );
}

/// A Server tells its own Clients how its Serving listener stands — off,
/// listening where, or asked to listen and not listening, and why — as that
/// changes and to each as it connects, so `/serve` offers this machine's
/// addresses only while the listener listens, and at the port it listens on.
#[tokio::test]
async fn the_server_tells_its_clients_how_its_listener_stands() {
    let mut server = TestServer::start("relay-listener-told").await;
    server.serve().await;
    let listened = server.serving_address();
    assert_eq!(
        server
            .told_listener(|state| matches!(state, ListenerState::Open { .. }))
            .await,
        ListenerState::Open { address: listened }
    );
    server
        .client
        .mutate_setting(SettingMutation::ServingPort {
            value: Some(listened.port()),
        })
        .await
        .expect("keep the listener's port");

    server.listen(false).await.expect("turn the listener off");
    server
        .told_listener(|state| *state == ListenerState::Off)
        .await;

    // Its port taken meanwhile, the listener cannot open there again.
    let occupant = tokio::net::TcpListener::bind(listened).await.unwrap();
    server
        .listen(true)
        .await
        .expect_err("a listener cannot open at a port taken");
    let failed = server
        .told_listener(|state| matches!(state, ListenerState::Failed { .. }))
        .await;
    let ListenerState::Failed { reason } = &failed else {
        unreachable!("told as failed");
    };
    assert!(
        reason.starts_with(&format!("bind Serving listener to {listened}: ")),
        "why names what could not be opened: {reason}"
    );
    let mut later = ManagedClient::connect(
        ManagedClientConfig::new(server.state.path(), &server.channel)
            .expect("configure another Client"),
    )
    .await
    .expect("attach another Client");
    let (_, _, told) = crate::support::receive_connect_state(&mut later).await;
    assert_eq!(told, failed, "a Client connecting is told how it stands");
    drop(later);

    drop(occupant);
    server
        .listen(true)
        .await
        .expect("the port free again, the listener opens there");
    assert_eq!(
        server
            .told_listener(|state| matches!(state, ListenerState::Open { .. }))
            .await,
        ListenerState::Open { address: listened }
    );
    server.stop_serving().await;
    server
        .told_listener(|state| *state == ListenerState::Off)
        .await;

    server.shutdown().await;
}

/// A Server tells its own Clients the fingerprint of its key as they
/// connect, once it has made one: what a Server paired with it knows it by,
/// so a Client reading that Server's trees knows a Session there is its own
/// Server's.
#[tokio::test]
async fn a_server_tells_its_own_clients_the_key_its_remotes_know_it_by() {
    let workstation = TestServer::start("own-key-workstation").await;
    let laptop = TestServer::start("own-key-laptop").await;
    workstation.serve().await;
    workstation.pair(&laptop).await;
    let known_by = laptop
        .client
        .list_remotes()
        .await
        .expect("list the laptop's Remotes")
        .into_iter()
        .find(|remote| remote.name == "workstation")
        .expect("the laptop is paired with the workstation")
        .fingerprint;

    let mut attached = ManagedClient::connect(
        ManagedClientConfig::new(workstation.state.path(), &workstation.channel)
            .expect("configure another Client"),
    )
    .await
    .expect("attach another Client");
    let told = timeout(PROGRESS_DEADLINE, async {
        loop {
            match attached.next().await {
                Some(ManagedEvent::OwnFingerprint(fingerprint)) => return fingerprint,
                Some(ManagedEvent::Remotes(_)) => {
                    panic!("the Server's own key comes ahead of its Remotes")
                }
                Some(_) => {}
                None => panic!("the Client stopped hearing from its Server"),
            }
        }
    })
    .await
    .expect("the Server tells its own key");
    assert_eq!(told, known_by);

    drop(attached);
    laptop.shutdown().await;
    workstation.shutdown().await;
}

#[tokio::test]
async fn unstable_three_upgrade_keeps_logins_and_enrols_over_two_websocket_packet_joins() {
    let mut relay = TestRelay::start().await;
    let server = TestServer::start("upgrade-serving").await;
    let mut peer = TestServer::start("upgrade-calling").await;
    server.serve().await;
    server.listen(false).await.unwrap();
    for device in [&server, &peer] {
        device.log_in(&relay, "583231", "octocat").await;
    }
    server.serve_through(&relay, true).await;
    let address = relay.address();
    let pin = server.identity().fingerprint();
    let account = relay.running().store().accounts().await.unwrap()[0].id;
    relay
        .restart_speaking(vec![shaman_relay_protocol::Version::Unstable(2)])
        .await;
    let mismatch = peer
        .wait_for_relay(&address, |entry| {
            entry
                .unreachable
                .as_ref()
                .is_some_and(|reason| reason.behind == Some(shaman::protocol::RelaySide::Relay))
        })
        .await;
    let guidance = mismatch.unreachable.unwrap().message;
    assert!(guidance.contains("the relay is behind") && guidance.contains("upgrade"));
    assert!(!guidance.contains("version") && !guidance.contains("floor"));

    relay.restart().await;
    assert_eq!(
        relay.running().store().accounts().await.unwrap()[0].id,
        account
    );
    assert_eq!(relay.running().store().logins().await.unwrap().len(), 2);
    let dialer = shaman_pairing::relay::v2::PqDialer::new();
    let packets = shaman_pairing::relay::PacketDialer::new(&dialer, &address, PROGRESS_DEADLINE);
    let caller = peer.identity();
    // Wait for the serving registration independently of the byte wait.
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Ok(path) = packets.join(&caller, pin).await {
                let _ = path.release().await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("standing logins rejoin after the upgrade");
    relay.wait_for_joined_connections_logged(1).await;
    let invite = server
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Relay(address)]))
        .await
        .unwrap();
    peer.client
        .redeem_invite(RedeemInviteRequest {
            invite: invite.invite,
            name: Some(super::pairing::REMOTE.into()),
            ways: vec![],
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("redeem on the relay-only server");
    relay.wait_for_joined_connections_logged(3).await;
    {
        let log = relay.connection_log.0.lock().unwrap();
        for line in log
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .skip(1)
            .take(2)
        {
            let join: serde_json::Value = serde_json::from_slice(line).unwrap();
            assert_eq!(join["kind"], "packet");
            assert!(join.get("account").is_none());
            for side in ["joining", "serving"] {
                assert_eq!(join[side]["carrier"], "websocket");
                assert!(join[side]["bytes_sent"].as_u64().unwrap() > 0);
            }
        }
    }
    // Reopen the stored pairing across another mismatch without a new invite.
    let peer_pin = peer.identity().fingerprint();
    relay
        .restart_speaking(vec![shaman_relay_protocol::Version::Unstable(2)])
        .await;
    peer.restart().await;
    peer.wait_for_relay(&relay.address(), |entry| {
        entry
            .unreachable
            .as_ref()
            .is_some_and(|why| why.behind == Some(shaman::protocol::RelaySide::Relay))
    })
    .await;
    relay.restart().await;
    peer.wait_for_remote(RemoteStatus::Available).await;
    assert_eq!(peer.identity().fingerprint(), peer_pin);
    assert_eq!(server.identity().fingerprint(), pin);
    peer.shutdown().await;
    server.shutdown().await;
}

/// Mixed post-quantum identity strategies (`HardwareMlDsa65` and
/// `HybridMlDsa65EcdsaP256Sha512`) enroll and communicate over both direct and
/// relay-carried PQ mTLS 1.3 connections against a live `SoftwareMlDsa87`
/// Serving Server (#1146, Spec #1130).
#[tokio::test]
async fn mixed_post_quantum_strategies_enroll_and_speak_over_direct_and_relay_connections() {
    use shaman_identity::IdentityKind;

    let serving = ServingThrough::start("relay-mixed-pq-strategies").await;
    let workstation = serving.workstation.identity();
    let direct_addr = serving.workstation.serving_address();

    for kind in [
        IdentityKind::HardwareMlDsa65,
        IdentityKind::HybridMlDsa65EcdsaP256Sha512,
    ] {
        let peer = shaman_identity::testing::fresh_signer(kind);
        serving
            .relay
            .voice()
            .log_in(&serving.relay.provider, &peer, "583231", "octocat")
            .await;

        let invite = serving
            .workstation
            .client
            .issue_invite(IssueInviteRequest::offering(vec![
                Way::Direct(direct_addr),
                Way::Relay(serving.relay.address()),
            ]))
            .await
            .expect("issue v2 invite for mixed-strategy peer");
        assert!(invite.invite.starts_with("shaman-v2-"));
        let token = invite_token(&invite.invite);

        // Enroll over a relay-carried PQ mTLS 1.3 connection.
        let mut enrolling = Multiplexed::over(
            pinned_tls(
                serving
                    .relay
                    .voice()
                    .joined(&peer, workstation.fingerprint())
                    .await,
                &peer,
                Some(&token),
                workstation.fingerprint(),
                &[b"h2"],
            )
            .await
            .expect("mixed-strategy peer opens PQ mTLS through the Relay"),
        )
        .await
        .expect("open HTTP/2 over relay-carried PQ mTLS");
        enrolling.enroll("prepare").await;
        enrolling.enroll("commit").await;

        // Verify paired health over a relay-carried connection.
        let mut carried = Multiplexed::over(
            paired_tls(
                serving
                    .relay
                    .voice()
                    .joined(&peer, workstation.fingerprint())
                    .await,
                &peer,
                &workstation,
            )
            .await
            .expect("mixed-strategy peer reconnects through the Relay"),
        )
        .await
        .expect("open HTTP/2 over relay-carried PQ mTLS");
        assert_eq!(carried.health().await.unwrap(), StatusCode::OK);

        // Verify paired health over a direct listener connection too.
        let tcp = tokio::net::TcpStream::connect(direct_addr).await.unwrap();
        let mut direct = direct_tls(tcp, &peer, &workstation)
            .await
            .expect("mixed-strategy peer opens direct PQ mTLS");
        let status = health(&mut direct).await.unwrap();
        assert!(
            status.contains("200 OK"),
            "{kind:?} direct health: {status}"
        );
    }

    serving.shutdown().await;
}

/// With `interactive_pairing` disabled (the default), interactive endpoints
/// refuse requests while full `shaman-v2-` invites continue working end-to-end.
/// Pre-cutover legacy identity and trust files are retired automatically before
/// serving creates a fresh PQ identity that survives restart (#1146).
#[tokio::test]
async fn disabled_interactive_pairing_still_allows_v2_invites_and_legacy_files_migrate_on_startup()
{
    let workstation = TestServer::start("pq-cutover-default-interactive").await;
    let laptop = TestServer::start("pq-cutover-default-interactive-laptop").await;

    // Seed pre-cutover legacy files in workstation's data directory and restart
    // so startup migration runs before any Serving or identity use.
    let data_dir = workstation.config.data_dir().to_path_buf();
    let legacy_pk8 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .expect("generate real pre-cutover P-256 PKCS#8 key")
        .serialize_der();
    std::fs::write(data_dir.join("server-identity.pk8"), legacy_pk8).unwrap();
    std::fs::write(
        data_dir.join("peers.json"),
        r#"[{"id":"old","public_key":"AAEC","capabilities":[],"posture_ceiling":"ask"}]"#,
    )
    .unwrap();
    std::fs::write(
        data_dir.join("remotes.json"),
        r#"[{"name":"old","public_key":"AAEC","ways":[]}]"#,
    )
    .unwrap();
    let mut workstation = workstation;
    workstation.restart().await;

    assert!(
        !data_dir.join("server-identity.pk8").exists(),
        "legacy server-identity.pk8 retired automatically on startup"
    );
    assert!(workstation.client.list_peers().await.unwrap().is_empty());
    assert!(workstation.client.list_remotes().await.unwrap().is_empty());

    // Default interactive_pairing is false and refuses interactive endpoints.
    let status = workstation
        .client
        .interactive_pairing_status()
        .await
        .expect("read interactive pairing status");
    assert!(!status.enabled, "interactive_pairing defaults to false");
    let refused = workstation
        .client
        .open_interactive_desktop(
            shaman::protocol::interactive_pairing::OpenInteractiveDesktopRequest {
                owner_id: uuid::Uuid::new_v4(),
                invite: "shaman-v2-unused".to_owned().into(),
                offered_relays: vec!["https://relay.example".to_owned()],
            },
        )
        .await;
    assert!(
        refused.is_err(),
        "interactive desktop endpoint refuses when disabled"
    );

    // Full shaman-v2- invites still work end-to-end while interactive_pairing is off.
    workstation.serve().await;
    let fp_before = workstation.identity().fingerprint();
    workstation.pair(&laptop).await;
    assert_eq!(workstation.client.list_peers().await.unwrap().len(), 1);
    assert_eq!(laptop.client.list_remotes().await.unwrap().len(), 1);

    // Restart preserves the migrated PQ identity and paired peer.
    workstation.restart().await;
    assert_eq!(workstation.identity().fingerprint(), fp_before);
    assert_eq!(workstation.client.list_peers().await.unwrap().len(), 1);

    laptop.shutdown().await;
    workstation.shutdown().await;
}
