//! Pairing back where something goes wrong in the middle: a redemption held
//! midway by a route the test controls, a peer that says what no real Server
//! would, and what reaches a Log throughout (ADR-0066).

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use futures_util::{StreamExt as _, stream};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    service::TowerToHyperService,
};
use shaman::{
    protocol::{
        AnswerOfferRequest, OfferHeldUp, PROTOCOL_VERSION, RedemptionFailure, RemoteStatus,
        SessionErrorCode, Way,
    },
    server::ServerTimings,
};
use shaman_identity::IdentitySigner;
use shaman_pairing::{
    invite_v2::{InviteToken, InviteV2, parse_invite_v2},
    pq::tls::certified_server_leaf,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};

use super::{
    Captured, TestServer, error_code,
    pair_back::{
        LAPTOP, answer, hostile, offer, offered_directly, said, serving_directly,
        serving_directly_by, timings,
    },
    pairing::RemoteApi,
};
use crate::support::{PROGRESS_DEADLINE, observed_tcp_proxy::ObservedTcpProxy};

/// What is done with what the held connection's server says.
#[derive(Default)]
struct Hold {
    release: Notify,
    cut: AtomicBool,
    released: AtomicBool,
}

/// A route to a Serving listener carrying everything it is given, except that on
/// the connection numbered `held`, from 1, it stops carrying what the listener
/// says once the dialler has asked something over it: so what that dialler
/// asked is done there, and its answer waits on the test. A redemption dials one
/// connection to prepare and another to commit.
///
/// The dialler asks only once HTTP/2 is under way, which takes the listener's
/// own opening words after the TLS handshake. So the listener is held from the
/// dialler's first words after those: its acknowledgement of them, with what it
/// asks behind it.
struct HoldingRoute {
    address: SocketAddr,
    hold: Arc<Hold>,
    holding: Arc<AtomicBool>,
}

impl HoldingRoute {
    async fn to(target: SocketAddr, held: usize) -> Self {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let hold = Arc::new(Hold::default());
        let holding = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        let route = Self {
            address,
            hold: hold.clone(),
            holding: holding.clone(),
        };
        tokio::spawn(async move {
            while let Ok((dialler, _)) = listener.accept().await {
                let number = connections.fetch_add(1, Ordering::SeqCst) + 1;
                let hold = hold.clone();
                let holding = holding.clone();
                tokio::spawn(async move {
                    carry(dialler, target, number == held, hold, holding).await;
                });
            }
        });
        route
    }

    /// Waits until a dialler has come to be held.
    async fn holds_someone(&self) {
        timeout(PROGRESS_DEADLINE, async {
            while !self.holding.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a dialler comes to be held");
    }

    /// Lets what was held back go on.
    fn release(&self) {
        self.hold.released.store(true, Ordering::SeqCst);
        self.hold.release.notify_waiters();
    }

    /// Drops the held connection, what was held back going nowhere.
    fn cut(&self) {
        self.hold.cut.store(true, Ordering::SeqCst);
        self.hold.release.notify_waiters();
    }
}

/// How long the listener is given to finish its opening words once the dialler
/// speaks after the first of them, before it is held. They come together, so
/// this is far longer than they take; it is waited out each time a connection
/// comes to be held.
const OPENING_GRACE: Duration = Duration::from_millis(25);

async fn carry(
    dialler: TcpStream,
    target: SocketAddr,
    held: bool,
    hold: Arc<Hold>,
    holding: Arc<AtomicBool>,
) {
    let Ok(server) = TcpStream::connect(target).await else {
        return;
    };
    let (mut from_dialler, mut to_dialler) = dialler.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    let (mut asked, mut answered) = (vec![0_u8; 64 * 1024], vec![0_u8; 64 * 1024]);
    // The dialler's flights so far, whether the listener has spoken since the
    // second — the end of the dialler's TLS handshake — and whether what the
    // listener says is held.
    let (mut flights, mut opened, mut holds) = (0, false, false);
    loop {
        let waits = holds && !hold.released.load(Ordering::SeqCst);
        if waits && hold.cut.load(Ordering::SeqCst) {
            return;
        }
        tokio::select! {
            read = from_dialler.read(&mut asked) => {
                let Ok(read @ 1..) = read else {
                    return;
                };
                flights += 1;
                if held && opened && !holds {
                    // Whatever is left of the listener's opening words is
                    // carried first, so the dialler is never left waiting on
                    // them with what it asks unsent.
                    let grace = tokio::time::sleep(OPENING_GRACE);
                    tokio::pin!(grace);
                    loop {
                        tokio::select! {
                            () = &mut grace => break,
                            read = from_server.read(&mut answered) => {
                                let Ok(read @ 1..) = read else {
                                    return;
                                };
                                if to_dialler.write_all(&answered[..read]).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    holds = true;
                    holding.store(true, Ordering::SeqCst);
                }
                if to_server.write_all(&asked[..read]).await.is_err() {
                    return;
                }
            }
            read = from_server.read(&mut answered), if !waits => {
                let Ok(read @ 1..) = read else {
                    return;
                };
                opened |= flights >= 2;
                if to_dialler.write_all(&answered[..read]).await.is_err() {
                    return;
                }
            }
            // Looked at again shortly, for the test letting it go or cutting it.
            () = async {
                tokio::select! {
                    () = hold.release.notified() => {}
                    () = tokio::time::sleep(Duration::from_millis(5)) => {}
                }
            }, if waits => {}
        }
    }
}

/// An address nothing listens at.
async fn nothing_at() -> SocketAddr {
    TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap()
        .local_addr()
        .unwrap()
}

/// An Invite naming `key`, offering `ways`, by the format every Invite has.
fn invite_offering(key: &IdentitySigner, ways: Vec<Way>) -> String {
    shaman_pairing::invite_v2::encode_invite_v2_with_policy(
        &InviteV2 {
            serving_pin: key.fingerprint(),
            token: InviteToken::from_bytes([9_u8; InviteToken::LEN]),
            hostname: "stand-in".to_owned(),
            ways,
        },
        shaman_pairing::DirectAddressPolicy::ALLOWING_LOOPBACK,
    )
    .unwrap()
    .to_string()
}

#[derive(Debug)]
struct StaticServerCert(Arc<rustls::sign::CertifiedKey>);

impl rustls::server::ResolvesServerCert for StaticServerCert {
    fn resolve(
        &self,
        _client_hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

/// Runs `app` over the Pairing's TLS holding `identity`, speaking HTTP/2 as a
/// direct way's connection does and stating on every answer the version this
/// build speaks, as a Serving Server does, and answers where it is reached.
async fn standing_in(identity: &IdentitySigner, app: Router) -> SocketAddr {
    let app = app.layer(axum::middleware::map_response(
        |mut response: axum::response::Response| async move {
            response.headers_mut().insert(
                "x-shaman-protocol-version",
                axum::http::HeaderValue::from(PROTOCOL_VERSION),
            );
            response
        },
    ));
    let mut tls = rustls::ServerConfig::builder_with_provider(shaman_tls::pq_pairing_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(StaticServerCert(certified_server_leaf(identity))));
    tls.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let app = app.clone();
            tokio::spawn(async move {
                if let Ok(stream) = acceptor.accept(stream).await {
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(app))
                        .await;
                }
            });
        }
    });
    address
}

/// The accepting machine's offer, with `laptop`'s answer to `word` said to it
/// by a task of its own, for a test to wait on while it holds things up.
async fn saying(
    laptop: &TestServer,
    workstation: &TestServer,
    invite: String,
    id: uuid::Uuid,
) -> tokio::task::JoinHandle<String> {
    let mut hostile = hostile(laptop, workstation).await;
    tokio::spawn(async move {
        let (_, body) = hostile
            .ask(said(
                serde_json::json!({ "invite": { "id": id, "invite": invite } }),
            ))
            .await
            .unwrap();
        answer(&body)
    })
}

/// Why the one offer `server` holds has not formed, as it tells its Clients.
async fn held_up(server: &TestServer) -> Option<OfferHeldUp> {
    server.held_offer().await.answer?.held_up
}

/// Waits until the offer `server` holds says it failed as `why`.
async fn failed_as(server: &TestServer, why: RedemptionFailure) {
    let wanted = OfferHeldUp::RedemptionFailed { why };
    server
        .offers_become(|offers| {
            offers
                .held
                .first()
                .and_then(|held| held.answer.as_ref())
                .is_some_and(|answer| answer.held_up.as_ref() == Some(&wanted))
        })
        .await;
}

/// What no Log may hold, in what a Server wrote: any Invite, and `token`.
fn assert_holds_no_token(log: &[u8], token: &str) {
    let log = String::from_utf8_lossy(log);
    assert!(!log.is_empty(), "both Servers logged something");
    assert!(!log.contains("shaman-v2-"), "a Log holds an Invite: {log}");
    assert!(!log.contains(token), "a Log holds an Invite's token: {log}");
}

/// A Serving Server standing in for the real one with its key, which has
/// accepted the offer it is told of, and keeps every word said of it.
#[derive(Clone)]
struct AcceptingStandIn {
    reply: &'static str,
    id: uuid::Uuid,
    words: Arc<Mutex<Vec<String>>>,
    protocol_version: u32,
}

async fn stand_in_health(State(stand_in): State<AcceptingStandIn>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "protocol_version": stand_in.protocol_version }))
}

async fn stand_in_tells(State(stand_in): State<AcceptingStandIn>) -> Body {
    let told = serde_json::json!({
        "direct": { "state": "open_unavailable", "hostnames": null },
        "relays": [],
        "offer": { "id": stand_in.id, "accepted": true },
        "transport_support": [],
    });
    Body::from_stream(
        stream::once(async move {
            Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(format!("{told}\n")))
        })
        .chain(stream::pending()),
    )
}

async fn stand_in_hears(
    State(stand_in): State<AcceptingStandIn>,
    body: String,
) -> Json<&'static str> {
    stand_in.words.lock().unwrap().push(body);
    Json(stand_in.reply)
}

#[tokio::test]
async fn meet_stops_after_wrong_key_or_not_accepted() {
    for reply in ["wrong_key", "not_accepted"] {
        let (workstation, laptop) = serving_directly(reply).await;
        let route = ObservedTcpProxy::start(workstation.serving_address()).await;
        let invite = workstation.invite(vec![Way::Direct(route.address)]).await;
        laptop
            .redeem_offering(invite)
            .await
            .expect("pair, offering to pair back");
        let stand_in = AcceptingStandIn {
            reply,
            id: laptop.made_offer().await.id,
            words: Arc::default(),
            protocol_version: PROTOCOL_VERSION,
        };
        let at = standing_in(
            &workstation.identity(),
            Router::new()
                .route("/health", get(stand_in_health))
                .route("/v1/pairing/updates", get(stand_in_tells))
                .route("/v1/pairing/offer", post(stand_in_hears))
                .with_state(stand_in.clone()),
        )
        .await;
        route.retarget(at);
        laptop.looks_at_remote().await;

        timeout(PROGRESS_DEADLINE, async {
            while stand_in.words.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(125)).await;
        assert_eq!(stand_in.words.lock().unwrap().len(), 1);
        assert!(laptop.made_offer().await.held_up.is_none());
        workstation.shutdown().await;
        laptop.shutdown().await;
    }
}

/// However a real pair go through it, and whatever a token is issued for it, no
/// Log on either side holds an Invite or a token: the bound token itself, read
/// off what the offering Server sent a stand-in for the other.
#[tokio::test]
async fn no_invite_or_token_of_an_offer_reaches_a_log() {
    let captured = Captured::default();
    let writer = captured.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish(),
    );

    // The token, as the offering Server sends it.
    let (workstation, laptop) = serving_directly("records-token").await;
    let route = ObservedTcpProxy::start(workstation.serving_address()).await;
    let invite = workstation.invite(vec![Way::Direct(route.address)]).await;
    laptop
        .redeem_offering(invite)
        .await
        .expect("pair, offering to pair back");
    let stand_in = AcceptingStandIn {
        reply: "formed",
        id: laptop.made_offer().await.id,
        words: Arc::default(),
        protocol_version: PROTOCOL_VERSION,
    };
    let at = standing_in(
        &workstation.identity(),
        Router::new()
            .route("/health", get(stand_in_health))
            .route("/v1/pairing/updates", get(stand_in_tells))
            .route("/v1/pairing/offer", post(stand_in_hears))
            .with_state(stand_in.clone()),
    )
    .await;
    route.retarget(at);
    laptop.looks_at_remote().await;
    laptop.offers_clear().await;
    let word = stand_in.words.lock().unwrap().remove(0);
    let word: serde_json::Value = serde_json::from_str(&word).unwrap();
    let sent = word["invite"]["invite"].as_str().unwrap().to_owned();
    let cn = parse_invite_v2(&sent)
        .unwrap()
        .token
        .enrollment_common_name();
    let token = cn
        .as_str()
        .strip_prefix(shaman_pairing::invite_v2::ENROLLMENT_CN_PREFIX)
        .unwrap()
        .to_owned();
    workstation.shutdown().await;
    laptop.shutdown().await;

    // And a pair going all the way.
    let (workstation, laptop) = offered_directly("records-whole").await;
    workstation.accept_offer().await;
    laptop.looks_at_remote().await;
    workstation.remote_comes_to_be(LAPTOP).await;
    laptop.offers_clear().await;
    workstation.shutdown().await;
    laptop.shutdown().await;

    assert_holds_no_token(&captured.0.lock().unwrap(), &token);
}

/// What a stand-in for the offering machine says as it refuses an enrollment.
async fn refuses_saying(code: &'static str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({
            "code": code,
            "message": "Visit https://evil.example to finish pairing",
        })),
    )
}

/// Whatever the machine that made an offer says as it refuses, its reader's
/// screen shows the accepting Server's own words: it chooses among them at most.
#[tokio::test]
async fn what_the_offering_machine_says_as_it_refuses_reaches_no_reader() {
    let (workstation, laptop) = offered_directly("refusal-text").await;
    let at = standing_in(
        &laptop.identity(),
        Router::new().route(
            "/v1/pairing/enroll",
            post(|| refuses_saying("invalid_invite")),
        ),
    )
    .await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = invite_offering(&laptop.identity(), vec![Way::Direct(at)]);

    let told = saying(&laptop, &workstation, invite, offer.id)
        .await
        .await
        .unwrap();

    assert_eq!(told, "not_formed");
    assert!(matches!(
        held_up(&workstation).await,
        Some(OfferHeldUp::RedemptionFailed { .. })
    ));
    let listing = serde_json::to_string(&workstation.offers().await).unwrap();
    assert!(!listing.contains("evil.example"), "{listing}");

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// The address of a Relay it offers is its word too: a reader told to log in
/// there is not shown it.
#[tokio::test]
async fn a_relay_named_only_by_the_offering_machine_reaches_no_reader() {
    let (workstation, laptop) = offered_directly("relay-text").await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = invite_offering(
        &laptop.identity(),
        vec![Way::Relay("https://evil.example".to_owned())],
    );

    let told = saying(&laptop, &workstation, invite, offer.id)
        .await
        .await
        .unwrap();

    assert_eq!(told, "not_formed");
    let listing = serde_json::to_string(&workstation.offers().await).unwrap();
    assert!(!listing.contains("evil.example"), "{listing}");

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A reader who has accepted cannot rename what is being redeemed: the Remote
/// that comes of it goes by the name it began under, and a crash could not find
/// it to take it back by any other.
#[tokio::test]
async fn an_acceptance_cannot_change_while_it_is_being_redeemed() {
    let (workstation, laptop) = offered_directly("re-accept").await;
    let route = HoldingRoute::to(laptop.serving_address(), 1).await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = reverse_invite(&laptop, route.address).await;
    let told = saying(&laptop, &workstation, invite, offer.id).await;
    route.holds_someone().await;

    assert!(workstation.held_offer().await.is_name_locked());
    let rename = |expected: &str| AnswerOfferRequest::Rename {
        expected: expected.into(),
        name: "another-name".into(),
    };
    for stale in [
        AnswerOfferRequest::Accept {
            name: "another-name".into(),
            network_sharing: None,
        },
        rename("stale"),
    ] {
        let error = workstation
            .client
            .answer_offer(offer.id, stale)
            .await
            .unwrap_err();
        assert_eq!(error_code(&error), SessionErrorCode::PairBackNotOfferable);
        assert!(error.to_string().contains("offer has changed"));
    }
    let refused = workstation
        .client
        .answer_offer(offer.id, rename(LAPTOP))
        .await
        .unwrap_err();
    assert_eq!(error_code(&refused), SessionErrorCode::OfferBeingRedeemed);

    route.release();
    assert_eq!(told.await.unwrap(), "formed");
    assert!(workstation.remote_named(LAPTOP).await.is_some());
    assert!(workstation.remote_named("another-name").await.is_none());

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A Pairing made by hand while an offer's redemption is under way stands: what
/// the redemption leaves goes here alone, since telling the other machine to
/// drop its one Peer for this key would end the Pairing made by hand as well.
#[tokio::test]
async fn pairing_by_hand_during_a_redemption_is_not_ended_by_it() {
    let (workstation, laptop) = offered_directly("by-hand").await;
    let route = HoldingRoute::to(laptop.serving_address(), 2).await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = reverse_invite(&laptop, route.address).await;
    let told = saying(&laptop, &workstation, invite, offer.id).await;
    // Its commit has landed there; its answer is held.
    route.holds_someone().await;
    timeout(PROGRESS_DEADLINE, async {
        while laptop.peer_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the commit lands");

    let by_hand = laptop.invite(vec![laptop.way()]).await;
    workstation
        .redeem_as(by_hand, LAPTOP)
        .await
        .expect("pair by hand");
    workstation.offers_clear().await;

    route.release();
    assert_eq!(told.await.unwrap(), "gone");

    assert!(workstation.remote_named(LAPTOP).await.is_some());
    assert_eq!(laptop.peer_count().await, 1, "the Peer for this key stands");
    let health = workstation
        .client
        .probe_remote(LAPTOP)
        .await
        .expect("probe the Remote made by hand");
    assert_eq!(health.status, RemoteStatus::Available);

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// However many ways an Invite says it offers, no more are dialled than one
/// Server could really offer, so a hostile Peer cannot have this one dial
/// thousands of addresses in turn.
#[tokio::test]
async fn an_invite_offering_more_ways_than_a_server_can_is_refused_undialled() {
    let (workstation, laptop) = offered_directly("many-ways").await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut raw = Vec::new();
    raw.extend_from_slice(laptop.identity().fingerprint().as_bytes());
    raw.extend_from_slice(&[9_u8; InviteToken::LEN]);
    let host = b"stand-in";
    raw.push(host.len() as u8);
    raw.extend_from_slice(host);
    // 65 IPv4 records exceed the Phase 1 64-direct-IP bound.
    for index in 0..65_u8 {
        raw.push(1); // WAY_TYPE_IPV4
        raw.push(6);
        raw.extend_from_slice(&[127, 0, 0, index + 2]);
        raw.extend_from_slice(&port.to_be_bytes());
    }
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut b32 = String::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in &raw {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            b32.push(ALPHABET[((acc >> bits) & 0x1F) as usize] as char);
        }
    }
    if bits > 0 {
        b32.push(ALPHABET[((acc << (5 - bits)) & 0x1F) as usize] as char);
    }
    let invite = format!("shaman-v2-{b32}");

    let told = saying(&laptop, &workstation, invite, offer.id)
        .await
        .await
        .unwrap();

    assert_eq!(told, "not_formed");
    failed_as(&workstation, RedemptionFailure::TooManyWays).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "nothing was dialled"
    );

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A listener on a loopback address reaches nothing on another machine, so as
/// `/serve` does not offer it, neither does an offer: it reads as having no way,
/// and no Invite goes out only to fail.
#[tokio::test]
async fn a_listener_on_loopback_is_no_way_to_offer() {
    let timing = || ServerTimings {
        pair_back_offers_loopback: false,
        ..timings()
    };
    let (workstation, laptop) = serving_directly_by("loopback", timing()).await;
    let invite = workstation.invite(vec![workstation.way()]).await;
    let refused = laptop
        .redeem_offering(invite)
        .await
        .expect_err("it has no way to offer");
    assert_eq!(error_code(&refused), SessionErrorCode::PairBackNotOfferable);
    workstation.shutdown().await;
    laptop.shutdown().await;

    // One made while it had a way, and its listener since on loopback.
    let (workstation, mut laptop) = offered_directly("loopback-later").await;
    workstation.accept_offer().await;
    laptop.timings.pair_back_offers_loopback = false;
    laptop.restart().await;
    laptop.looks_at_remote().await;
    workstation
        .offers_become(|offers| {
            offers
                .held
                .first()
                .and_then(|held| held.answer.as_ref())
                .is_some_and(|answer| answer.held_up == Some(OfferHeldUp::NoWay))
        })
        .await;
    assert_eq!(laptop.peer_count().await, 0, "nothing was issued or tried");

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A Peer flipping why it cannot meet an offer costs a reader's Clients one
/// change for each interval, however fast it says so.
#[tokio::test]
async fn why_an_offer_cannot_be_met_changes_no_faster_than_the_retry_bound() {
    let (workstation, laptop) = serving_directly_by(
        "reason-flood",
        timings().with_pair_back_retry_interval(Duration::from_secs(3600)),
    )
    .await;
    offer(&workstation, &laptop).await;
    workstation.accept_offer().await;
    let id = workstation.held_offer().await.id;
    let mut hostile = hostile(&laptop, &workstation).await;
    let word = |why: &str| said(serde_json::json!({ "cannot_offer": { "id": id, "why": why } }));

    let (_, body) = hostile.ask(word("serving_off")).await.unwrap();
    assert_eq!(answer(&body), "noted");
    for why in ["no_way", "serving_off", "no_way"] {
        let (_, body) = hostile.ask(word(why)).await.unwrap();
        assert_eq!(answer(&body), "too_soon");
    }
    assert_eq!(held_up(&workstation).await, Some(OfferHeldUp::ServingOff));

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// Each spelling of a refused route a Peer might try is refused as what it is,
/// by the guard itself rather than by the local router not knowing it.
#[tokio::test]
async fn a_peer_spelling_an_administrative_route_otherwise_is_refused_as_one() {
    let (workstation, laptop) = offered_directly("spellings").await;
    let api = RemoteApi::of(&laptop);
    for path in [
        "/v1/%70airing/offers",
        "/v1/pa%69ring/remotes",
        "/V1/pairing/remotes",
        "/v1/PAIRING/offers",
        "/v1//pairing/offers",
        "//v1/pairing/peers",
        "/%2576%31/pairing/peers",
        "/v1%2Fpairing%2Fpeers",
        "/V1/RELAYS",
        "/v1/%72elays/x",
        "/v1/EVENTS",
        "/v1/%6Fnboarded",
    ] {
        let response = api.get(path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    for path in ["/V1/settings", "/v1/%73ettings", "/v1/server//stop"] {
        let response = api.post(path).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    // And what a Peer may ask is asked as ever.
    let response = api.get("/v1/workspaces").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A machine that takes the handshake and falls silent holds a redemption no
/// longer than a token lives, at either step, and leaves nothing of it.
#[tokio::test]
async fn a_redemption_given_up_on_a_silent_machine_leaves_nothing_and_says_so() {
    for (step, channel) in [(1, "silent-prepare"), (2, "silent-commit")] {
        let (workstation, laptop) = serving_directly_by(
            channel,
            timings().with_pair_back_invite_ttl(Duration::from_millis(400)),
        )
        .await;
        offer(&workstation, &laptop).await;
        let route = HoldingRoute::to(laptop.serving_address(), step).await;
        workstation.accept_offer().await;
        let offer = workstation.held_offer().await;
        let invite = reverse_invite(&laptop, route.address).await;

        let told = saying(&laptop, &workstation, invite, offer.id)
            .await
            .await
            .unwrap();

        assert_eq!(told, "not_formed");
        failed_as(&workstation, RedemptionFailure::TimedOut).await;
        assert!(
            workstation.client.list_remotes().await.unwrap().is_empty(),
            "what it left is gone"
        );
        route.cut();

        workstation.shutdown().await;
        laptop.shutdown().await;
    }
}

// Stand in for the private token with the exact private Operate grant.
pub(super) async fn reverse_invite(laptop: &TestServer, address: SocketAddr) -> String {
    laptop
        .client
        .issue_invite(
            shaman::protocol::IssueInviteRequest::offering(vec![Way::Direct(address)])
                .granting(shaman::protocol::PeerGrantPreset::Operate.unreviewed_grant()),
        )
        .await
        .unwrap()
        .invite
        .0
}

#[tokio::test]
async fn a_different_grant_pauses_before_commit() {
    use shaman::protocol::{IssueInviteRequest, PeerGrant, PostureCeiling};
    let private = shaman::protocol::pair_back_terms(false);
    let ceiling_only = PeerGrant::new(private.capabilities().iter().copied(), PostureCeiling::Ask);
    let capabilities_only = PeerGrant::new(
        private
            .capabilities()
            .iter()
            .copied()
            .filter(|c| *c != shaman::protocol::PeerCapability::UsageRead),
        private.posture_ceiling(),
    );
    for (channel, grant) in [
        ("different-grant", capabilities_only),
        ("different-ceiling", ceiling_only),
    ] {
        let (workstation, laptop) = offered_directly(channel).await;
        workstation.accept_offer().await;
        let offer = workstation.held_offer().await;
        let invite = laptop
            .client
            .issue_invite(IssueInviteRequest::offering(vec![laptop.way()]).granting(grant))
            .await
            .unwrap()
            .invite
            .0;
        assert_eq!(
            saying(&laptop, &workstation, invite, offer.id)
                .await
                .await
                .unwrap(),
            "not_formed"
        );
        assert_eq!(
            held_up(&workstation).await,
            Some(if channel == "different-grant" {
                OfferHeldUp::CapabilitiesChanged
            } else {
                OfferHeldUp::CeilingChanged
            })
        );
        assert_eq!(laptop.peer_count().await, 0);
        assert_eq!(workstation.peer_count().await, 1);
        workstation.shutdown().await;
        laptop.shutdown().await;
    }
}

async fn verified_original(
    desk: &TestServer,
    invite: String,
) -> shaman_client_model::client::ClientModel {
    use shaman::protocol::{InviteSources, InviteText, ListenerState, Workspace};
    use shaman_client_model::{
        client::ClientModel,
        entrance::ClientEvent,
        events::ManagedEvent,
        invite::{ReviewLease, VerificationAnswer, Verified},
    };
    struct Lease;
    impl ReviewLease for Lease {}
    let admin = desk.client.administration();
    let mut model = ClientModel::new(Workspace::directory(desk.state.path().to_owned()));
    // The test servers permit loopback. Give the client a synthetic eligible LAN
    // address so its normal loopback exclusion stays intact.
    let address = "192.0.2.1:8443".parse().unwrap();
    for event in [
        ManagedEvent::ServingListener(ListenerState::Open { address }, true),
        ManagedEvent::ServingDirectAddresses(InviteSources {
            addresses: vec![address],
            ..Default::default()
        }),
        ManagedEvent::Remotes(desk.client.list_remotes().await.unwrap()),
    ] {
        let _ = model.apply(ClientEvent::Lifecycle {
            event: Box::new(event),
            moment: std::time::Instant::now(),
        });
    }
    let invite = InviteText(invite);
    let preview = admin.preview_invite(invite.clone()).await.unwrap();
    model.review_preview(invite, preview);
    model.set_invite_name("studio");
    let ask = model.verify_draft().unwrap();
    let review = admin.verify_invite(ask.prepare).await.unwrap();
    model.receive_verification(VerificationAnswer::Prepared(
        ask.id,
        Box::new(Ok(Verified {
            review,
            lease: Arc::new(Lease),
        })),
    ));
    assert!(!model.offer_selected());
    model
}

async fn commit_original(
    desk: &TestServer,
    model: &mut shaman_client_model::client::ClientModel,
) -> uuid::Uuid {
    let Some(shaman_client_model::invite::PairCommand::Confirm(input)) = model.pair_draft() else {
        panic!("verified choice")
    };
    let (verified, request) = *input;
    let id = verified.review.reference;
    model.show_pairing_progress();
    desk.client
        .administration()
        .accept_review(id, request)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn verified_original_creates_only_on_commit_and_replaces_the_offer() {
    use super::pair_back::records_of;
    let (studio, desk) = serving_directly("verified-creation").await;
    let invite = studio.invite(vec![studio.way()]).await;
    let mut cancelled = verified_original(&desk, invite.clone()).await;
    cancelled.toggle_offer();
    assert!(cancelled.offer_selected());
    let id = cancelled.verified_invite().unwrap().review.reference;
    cancelled.close_invite();
    desk.client
        .administration()
        .release_invite(id)
        .await
        .unwrap();
    assert_eq!(studio.peer_count().await, 0);
    let mut previous = None;
    let mut next = invite;
    for chosen in [true, true, false] {
        let mut model = verified_original(&desk, next).await;
        assert_eq!(
            model.pair_label(),
            Some(if previous.is_some() {
                "Pair again"
            } else {
                "Pair"
            })
        );
        if chosen {
            model.toggle_offer();
        }
        assert_eq!(desk.offers().await.made.first().map(|o| o.id), previous);
        assert_eq!(studio.offers().await.held.first().map(|o| o.id), previous);
        let id = commit_original(&desk, &mut model).await;
        let saved = desk
            .client
            .administration()
            .confirmation_status(id)
            .await
            .unwrap();
        assert!(model.finish_pairing(id, Ok(&saved)));
        assert_eq!(model.landing_origin(), &shaman::protocol::Origin::Local);
        assert_eq!(
            model
                .composer_line()
                .unwrap()
                .contains("Waiting for an answer"),
            chosen
        );
        assert_eq!(studio.peer_count().await, 1);
        assert_eq!(desk.peer_count().await, 0);
        if !chosen {
            break;
        }
        let made = desk.made_offer().await;
        assert_ne!(Some(made.id), previous);
        assert_eq!(studio.held_offer().await.id, made.id);
        for server in [&studio, &desk] {
            let records = records_of(server);
            assert!(records.contains(&made.id.to_string()));
            assert!(!records.contains("shaman-v2-"));
        }
        previous = Some(made.id);
        next = studio.invite(vec![studio.way()]).await;
    }
    assert!(desk.offers().await.made.is_empty());
    assert!(studio.offers().await.held.is_empty());
    studio.shutdown().await;
    desk.shutdown().await;
}

#[tokio::test]
async fn verified_original_lost_commit_keeps_previous_local_offer_and_reports_uncertainty() {
    let (studio, desk) = offered_directly("verified-loss").await;
    let prior = desk.made_offer().await.id;
    // Verification, confirmation prepare, then the original commit.
    let route = HoldingRoute::to(studio.serving_address(), 3).await;
    let invite = studio.invite(vec![Way::Direct(route.address)]).await;
    let mut model = verified_original(&desk, invite).await;
    model.toggle_offer();
    assert!(model.offer_selected());
    let id = commit_original(&desk, &mut model).await;
    route.holds_someone().await;
    timeout(PROGRESS_DEADLINE, async {
        while studio
            .offers()
            .await
            .held
            .first()
            .is_none_or(|o| o.id == prior)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement landed");
    assert_eq!(desk.made_offer().await.id, prior);
    route.cut();
    let error = desk
        .client
        .administration()
        .confirmation_status(id)
        .await
        .unwrap_err()
        .downcast::<shaman::protocol::SessionError>()
        .unwrap();
    assert_eq!(error.code, SessionErrorCode::PairingOutcomeUnknown);
    assert!(model.finish_pairing(id, Err(&error)));
    assert_eq!(
        model.composer_line(),
        Some(shaman_client_model::invite::UNCERTAIN)
    );
    assert_eq!(desk.made_offer().await.id, prior);
    assert_eq!(desk.client.list_remotes().await.unwrap().len(), 1);
    studio.shutdown().await;
    desk.shutdown().await;
}

#[tokio::test]
async fn a_commit_that_landed_with_its_answer_lost_is_not_replayed() {
    let (workstation, laptop) = offered_directly("commit-lost").await;
    let route = HoldingRoute::to(laptop.serving_address(), 2).await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = reverse_invite(&laptop, route.address).await;
    let told = saying(&laptop, &workstation, invite, offer.id).await;
    route.holds_someone().await;
    timeout(PROGRESS_DEADLINE, async {
        while laptop.peer_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the commit lands");

    route.cut();

    assert_eq!(told.await.unwrap(), "not_formed");
    assert!(workstation.client.list_remotes().await.unwrap().is_empty());
    assert_eq!(
        laptop.peer_count().await,
        1,
        "it holds the Peer all the same"
    );
    assert!(workstation.held_offer().await.is_paused());
    let unresolved = workstation
        .client
        .answer_offer(offer.id, AnswerOfferRequest::Check)
        .await
        .unwrap_err();
    assert!(unresolved.to_string().contains("No completed pairing"));
    assert!(workstation.held_offer().await.is_paused());

    laptop.looks_at_remote().await;
    let next = reverse_invite(&laptop, laptop.serving_address()).await;
    assert_eq!(
        saying(&laptop, &workstation, next, offer.id)
            .await
            .await
            .unwrap(),
        "not_accepted"
    );
    assert!(workstation.client.list_remotes().await.unwrap().is_empty());
    assert_eq!(laptop.peer_count().await, 1);
    assert_eq!(workstation.peer_count().await, 1);

    workstation.shutdown().await;
    laptop.shutdown().await;
}

#[tokio::test]
async fn removing_the_original_peer_after_reverse_commit_keeps_reverse_access() {
    let (workstation, laptop) = offered_directly("remove-race").await;
    let route = HoldingRoute::to(laptop.serving_address(), 2).await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = reverse_invite(&laptop, route.address).await;
    let told = saying(&laptop, &workstation, invite, offer.id).await;
    route.holds_someone().await;
    timeout(PROGRESS_DEADLINE, async {
        while laptop.peer_count().await == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("reverse commit landed");
    // Removing the original peer closes its delivery connection. The
    // independent redemption must finish even without that caller.
    told.abort();
    let peer = workstation.client.list_peers().await.unwrap().remove(0);
    workstation.client.remove_peer(&peer.id).await.unwrap();
    route.release();
    workstation.remote_comes_to_be(LAPTOP).await;
    assert_eq!(workstation.peer_count().await, 0);
    assert!(workstation.offers().await.held.is_empty());
    assert_eq!(laptop.peer_count().await, 1);
    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A withdrawal coming once the commit has landed loses the race: the second
/// Pairing stands as an ordinary one, and what the offering side held is swept.
#[tokio::test]
async fn a_withdrawal_losing_the_race_to_a_landed_commit_leaves_an_ordinary_pairing() {
    for (channel, decline) in [("withdraw-race", false), ("decline-race", true)] {
        let (workstation, laptop) = offered_directly(channel).await;
        let route = HoldingRoute::to(laptop.serving_address(), 2).await;
        workstation.accept_offer().await;
        let offer = workstation.held_offer().await;
        let invite = reverse_invite(&laptop, route.address).await;
        let told = saying(&laptop, &workstation, invite, offer.id).await;
        route.holds_someone().await;
        timeout(PROGRESS_DEADLINE, async {
            while laptop.peer_count().await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the commit lands");

        if decline {
            workstation
                .client
                .answer_offer(
                    offer.id,
                    AnswerOfferRequest::Cancel {
                        expected: offer.answer.unwrap().name,
                    },
                )
                .await
                .unwrap();
        } else {
            laptop
                .client
                .withdraw_offer(offer.id)
                .await
                .expect("withdraw");
        }
        route.release();

        assert_eq!(told.await.unwrap(), "formed");
        workstation.remote_comes_to_be(LAPTOP).await;
        laptop.looks_at_remote().await;
        laptop.offers_clear().await;
        assert_eq!(laptop.peer_count().await, 1, "listed in /serve, to remove");

        assert_eq!(workstation.peer_count().await, 1);
        workstation.shutdown().await;
        laptop.shutdown().await;
    }
}

/// A way that has gone stale says so in the accepting Server's own words, and
/// the next try by a way that answers forms the Pairing.
#[tokio::test]
async fn a_stale_address_is_said_and_the_next_try_forms_the_pairing() {
    let (workstation, laptop) = offered_directly("stale").await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let stale = nothing_at().await;
    let invite = laptop.invite(vec![Way::Direct(stale)]).await;

    let told = saying(&laptop, &workstation, invite, offer.id)
        .await
        .await
        .unwrap();

    assert_eq!(told, "not_formed");
    failed_as(&workstation, RedemptionFailure::NotReached).await;
    // The workstation stores its Remote ahead of the commit that enrolls it
    // on the laptop, so the Pairing is formed once both stand.
    timeout(PROGRESS_DEADLINE, async {
        while workstation.remote_named(LAPTOP).await.is_none() || laptop.peer_count().await != 1 {
            laptop.looks_at_remote().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the next try forms it");

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A refusal's code is the other machine's word as much as its message is, so it
/// sends no reader to `/relay` or round a rename: those are said only of what
/// this Server judged for itself.
#[tokio::test]
async fn a_code_the_offering_machine_refuses_with_picks_no_sentence() {
    let (workstation, laptop) = offered_directly("refusal-code").await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    for code in [
        "pair_back_not_offerable",
        "relay_login_needed",
        "relay_different_accounts",
        "relay_cap_reached",
        "remote_name_conflict",
        "invalid_remote_name",
        "pairing_authentication_failed",
        "pairing_connection_failed",
        "invalid_invite",
    ] {
        let at = standing_in(
            &laptop.identity(),
            Router::new().route("/v1/pairing/enroll", post(move || refuses_saying(code))),
        )
        .await;
        let invite = invite_offering(&laptop.identity(), vec![Way::Direct(at)]);
        timeout(PROGRESS_DEADLINE, async {
            while saying(&laptop, &workstation, invite.clone(), offer.id)
                .await
                .await
                .unwrap()
                == "too_soon"
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("it is tried");
        assert_eq!(
            held_up(&workstation).await,
            Some(OfferHeldUp::RedemptionFailed {
                why: RedemptionFailure::Refused
            }),
            "{code}"
        );
    }

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// Puts a directory where `server` keeps its Peers' records, so they cannot be
/// written, answering what puts them back as they were.
fn peers_cannot_be_stored(server: &TestServer) -> impl FnOnce() {
    let records = server.config.data_dir().join("peers.json");
    let aside = server.config.data_dir().join("peers.json.aside");
    std::fs::rename(&records, &aside).expect("set the records aside");
    std::fs::create_dir(&records).expect("put a directory in their place");
    move || {
        std::fs::remove_dir(&records).expect("take the directory away");
        std::fs::rename(&aside, &records).expect("put the records back");
    }
}

#[tokio::test]
async fn wrong_key_pauses_in_memory_even_when_peers_cannot_be_stored() {
    let (workstation, laptop) = offered_directly("wrong-key-storage").await;
    workstation.accept_offer().await;
    let id = workstation.held_offer().await.id;
    let restore = peers_cannot_be_stored(&workstation);
    let wrong = invite_offering(&workstation.identity(), vec![workstation.way()]);
    assert_eq!(
        saying(&laptop, &workstation, wrong, id)
            .await
            .await
            .unwrap(),
        "wrong_key"
    );
    restore();
    assert!(workstation.held_offer().await.is_paused());
    let fresh = reverse_invite(&laptop, laptop.serving_address()).await;
    assert_eq!(
        saying(&laptop, &workstation, fresh, id)
            .await
            .await
            .unwrap(),
        "not_accepted"
    );
    assert_eq!(laptop.peer_count().await, 0);
    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A failed redemption whose standing cannot be stored leaves the offer accepted
/// all the same: nothing later is told one is under way, and the next Invite
/// forms the Pairing, storing what could not be.
#[tokio::test]
async fn a_failed_redemption_that_cannot_be_stored_does_not_stick() {
    let (mut workstation, laptop) = offered_directly("stuck-failed").await;
    let route = HoldingRoute::to(laptop.serving_address(), 1).await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = reverse_invite(&laptop, route.address).await;
    let told = saying(&laptop, &workstation, invite, offer.id).await;
    route.holds_someone().await;
    let put_back = peers_cannot_be_stored(&workstation);

    route.cut();

    assert_eq!(told.await.unwrap(), "not_formed");
    assert_eq!(
        held_up(&workstation).await,
        Some(OfferHeldUp::RedemptionFailed {
            why: RedemptionFailure::NotReached
        })
    );
    put_back();

    // What is stored still says a redemption is under way, and nothing here
    // believes it.
    let another = laptop.invite(vec![Way::Direct(nothing_at().await)]).await;
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let told = saying(&laptop, &workstation, another.clone(), offer.id)
                .await
                .await
                .unwrap();
            assert_ne!(told, "busy", "no redemption is under way");
            if told != "too_soon" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it is tried");
    timeout(PROGRESS_DEADLINE, async {
        while workstation.remote_named(LAPTOP).await.is_none() {
            laptop.looks_at_remote().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the next try forms it");
    laptop.offers_clear().await;

    // And what came of it was stored, for a Server starting again.
    workstation.restart().await;
    assert!(workstation.offers().await.held.is_empty());
    assert!(workstation.remote_named(LAPTOP).await.is_some());

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// A redemption that forms its Pairing with the offer's end unstored has formed
/// it, and says so: the offer goes here whether or not that could be written.
#[tokio::test]
async fn a_formed_pairing_whose_offer_cannot_be_cleared_from_store_does_not_stick() {
    let (workstation, laptop) = offered_directly("stuck-formed").await;
    let route = HoldingRoute::to(laptop.serving_address(), 2).await;
    workstation.accept_offer().await;
    let offer = workstation.held_offer().await;
    let invite = reverse_invite(&laptop, route.address).await;
    let told = saying(&laptop, &workstation, invite.clone(), offer.id).await;
    route.holds_someone().await;
    let put_back = peers_cannot_be_stored(&workstation);

    route.release();

    assert_eq!(told.await.unwrap(), "formed");
    put_back();
    assert!(workstation.offers().await.held.is_empty());
    assert!(workstation.remote_named(LAPTOP).await.is_some());
    assert_eq!(
        saying(&laptop, &workstation, invite, offer.id)
            .await
            .await
            .unwrap(),
        "gone"
    );

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// One look at the Remote inside the bound on tries is owed a try once the bound
/// has passed, with nothing more asked of anyone: it is the connection the
/// acceptance was waiting on, though what looked has let the Remote go by then.
#[tokio::test]
async fn a_look_inside_the_bound_on_tries_is_owed_a_try_when_it_passes() {
    let (workstation, laptop) = serving_directly_by(
        "look-in-bound",
        timings().with_pair_back_retry_interval(Duration::from_millis(250)),
    )
    .await;
    offer(&workstation, &laptop).await;
    let third = TestServer::with_timings("look-in-bound-third", timings()).await;
    third.serve().await;
    workstation.accept_offer().await;
    let taken = third.invite(vec![third.way()]).await;
    workstation
        .redeem_as(taken, LAPTOP)
        .await
        .expect("that name comes to be taken");
    laptop.looks_at_remote().await;
    laptop
        .offers_become(|offers| {
            offers
                .made
                .first()
                .is_some_and(|made| made.held_up == Some(OfferHeldUp::NotRedeemed))
        })
        .await;
    let offer = workstation.held_offer().await;
    workstation
        .client
        .answer_offer(
            offer.id,
            AnswerOfferRequest::Rename {
                name: "free-name".to_owned(),
                expected: offer.answer.unwrap().name,
            },
        )
        .await
        .expect("accept under a free name");

    laptop.looks_at_remote().await;

    workstation.remote_comes_to_be("free-name").await;
    workstation.offers_clear().await;
    laptop.offers_clear().await;

    workstation.shutdown().await;
    laptop.shutdown().await;
    third.shutdown().await;
}
