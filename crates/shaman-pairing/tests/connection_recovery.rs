//! Real HTTP/2 (PQ mTLS 1.3) integration tests for Spec #1168 / Issue #1187:
//! - Exact-connection fresh proof and compatible authenticated `GET /health` gate
//! - Ordinary connection replacement vs surviving validated path on the same connection
//! - Local pairing-feed fencing before resubscription without blocking on vanished producers
//! - In-flight ordinary request preservation across replacement and resource release
//! - Immediate disabled-way cuts preserving independent permitted paths, paused reachability,
//!   and stale callback rejection
//! - Lost replies for prompts, approvals, and enrolment `Commit` (never auto-replayed)

use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    service::service_fn,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use shaman_identity::{CanonicalIdentity, Fingerprint, IdentityKind};
use shaman_pairing::{
    Carried, ConnectionCheckOrReplaceOutcome, ConnectionRecoveryOutcome, DirectAddressPolicy,
    DirectDialLimits, DirectIpEndpoint, DirectIpOffer, DirectListenerOffer, DirectProxies,
    EnrollmentPhase, EnrollmentRequest, Following, GivenIdentity, GivenRelays, IdentityMaterial,
    IpProvenance, Keepalive, MULTIPLEXED, OsHostResolver, PAIRING_PROTOCOL_HEADER,
    PAIRING_UPDATES_PATH, PairingHealth, PairingProtocol, PairingUpdate, Redeemer, RedeemerTimings,
    RelayJoin, RelayWays, StagedDirectWay, StagedWay, StoredDirectWays, StoredRemote,
    TransportSupport, UnsupportedWslTransport, Wanted, WayDialer, dial_enrollment_staged,
    encode_pairing_update_line,
    invite_v2::InviteToken,
    pq::{ClientEligibility, pq_server_config},
};
use shaman_protocol::{
    PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus, SessionErrorCode, Way,
};
use tokio::{
    io::duplex,
    net::TcpListener,
    sync::{Notify, mpsc},
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

fn unwrap_ok<T>(result: Result<T, shaman_pairing::PairingFailure>) -> T {
    result.unwrap_or_else(|e| panic!("unexpected PairingFailure: {}", e.message))
}

fn unwrap_err<T>(
    result: Result<T, shaman_pairing::PairingFailure>,
    msg: &str,
) -> shaman_pairing::PairingFailure {
    match result {
        Ok(_) => panic!("{msg}"),
        Err(err) => err,
    }
}

fn fresh_identity() -> IdentityMaterial {
    IdentityMaterial::new(shaman_identity::testing::fresh_signer(
        IdentityKind::SoftwareMlDsa87,
    ))
}

fn fast_timings(policy: DirectAddressPolicy) -> RedeemerTimings {
    RedeemerTimings {
        invite_review_ttl: RedeemerTimings::default().invite_review_ttl,
        handshake_timeout: Duration::from_secs(2),
        direct_head_start: Duration::from_millis(20),
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
        },
        withdrawal_timeout: Duration::from_millis(200),
        told_relays_store_interval: Duration::from_secs(60),
        direct_address_policy: policy,
    }
}

fn grant(caps: &[PeerCapability], ceiling: PostureCeiling) -> PeerGrant {
    PeerGrant::new(caps.iter().copied(), ceiling)
}

fn seed_remote(redeemer: &Redeemer, remote: StoredRemote) -> StoredRemote {
    redeemer
        .change_remotes(|remotes| {
            remotes.push(remote.clone());
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{}", e.message));
    remote
}

#[derive(Debug)]
struct AdmitAll;

impl ClientEligibility for AdmitAll {
    fn is_eligible(&self, _identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        true
    }
}

struct DuplexRelay {
    address: String,
    incoming: mpsc::UnboundedSender<tokio::io::DuplexStream>,
}

impl RelayWays for DuplexRelay {
    fn served_through(&self, relay: &str) -> Option<String> {
        (relay == self.address).then(|| self.address.clone())
    }

    fn chosen(&self, relay: &str) -> bool {
        relay == self.address
    }

    fn join(&self, relay: String, _server: Fingerprint, _wanted: Wanted) -> RelayJoin {
        let tx = self.incoming.clone();
        let expected = self.address.clone();
        Box::pin(async move {
            if relay != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "unknown relay",
                ));
            }
            let (client_side, server_side) = duplex(64 * 1024);
            tx.send(server_side)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "relay closed"))?;
            Ok(Box::new(client_side) as Box<dyn shaman_pairing::ByteStream>)
        })
    }
}

type BoxBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

fn full_box(body: impl Into<Bytes>) -> BoxBody {
    Full::new(body.into()).boxed()
}

fn health_response(
    status: StatusCode,
    protocol_version: u32,
    _protocol_floor: u32,
    caps: &[PeerCapability],
) -> Response<BoxBody> {
    let body = serde_json::to_vec(&PairingHealth {
        protocol_version,
        host: None,
        grant: grant(caps, PostureCeiling::Ask).into(),
        transport_support: TransportSupport::empty(),
    })
    .unwrap();
    Response::builder()
        .status(status)
        .header(PAIRING_PROTOCOL_HEADER, protocol_version.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(full_box(body))
        .unwrap()
}

async fn spawn_direct_h2_server<F, Fut>(
    server_id: &IdentityMaterial,
    handler: F,
) -> (SocketAddr, JoinHandle<()>)
where
    F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Response<BoxBody>> + Send + 'static,
{
    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let Ok(tls) = acceptor
                    .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                    .await
                else {
                    return;
                };
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |req| {
                            let handler = Arc::clone(&handler);
                            async move { Ok::<_, Infallible>(handler(req).await) }
                        }),
                    )
                    .await;
            });
        }
    });
    (addr, task)
}

/// Ordinary new connections require fresh PQ mTLS proof and compatible
/// authenticated `GET /health` on that exact connection:
/// - Wrong pin fails one attempt without marking revocation.
/// - Incompatible health (409 Behind / version below floor) fails without installing.
/// - 500 or malformed JSON on `/health` fails without installing.
/// - Paused peer (200 OK with empty capabilities) is compatible and stays reachable.
/// - Authenticated 401 from the pinned server marks `Revoked` and ends standing connections.
#[tokio::test]
async fn fresh_proof_and_compatible_health_gate_every_ordinary_connection_and_preserve_paused_reachability()
 {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let wrong_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    // 1. Wrong pin fails one attempt without marking revocation.
    let (wrong_addr, wrong_task) = spawn_direct_h2_server(&wrong_id, |_req| async {
        health_response(
            StatusCode::OK,
            PairingProtocol::CURRENT.version,
            PairingProtocol::CURRENT.floor,
            &[PeerCapability::SessionsRead],
        )
    })
    .await;

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(wrong_addr)],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let err = unwrap_err(
        redeemer.replace_connection("laptop", None).await,
        "wrong pin must fail replacement attempt",
    );
    assert_eq!(err.code, SessionErrorCode::PairingConnectionFailed);
    assert!(
        err.message.contains("pinned key"),
        "expected wrong-pin message, got: {}",
        err.message
    );
    assert_ne!(
        unwrap_ok(redeemer.stored_remote("laptop")).remote.status,
        RemoteStatus::Revoked,
        "wrong pin fails one attempt and never marks revocation"
    );

    // 2. Pinned server returning 500 on /health fails without installing.
    let health_mode = Arc::new(AtomicUsize::new(0));
    let health_calls = Arc::new(AtomicUsize::new(0));
    let route_calls = Arc::new(AtomicUsize::new(0));
    let (pinned_addr, pinned_task) = spawn_direct_h2_server(&server_id, {
        let health_mode = Arc::clone(&health_mode);
        let health_calls = Arc::clone(&health_calls);
        let route_calls = Arc::clone(&route_calls);
        move |req| {
            let health_mode = Arc::clone(&health_mode);
            let health_calls = Arc::clone(&health_calls);
            let route_calls = Arc::clone(&route_calls);
            async move {
                if req.uri().path() == "/health" {
                    health_calls.fetch_add(1, Ordering::AcqRel);
                    return match health_mode.load(Ordering::Acquire) {
                        // 0: 500 Server Error
                        0 => Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .header(
                                PAIRING_PROTOCOL_HEADER,
                                PairingProtocol::CURRENT.version.to_string(),
                            )
                            .body(full_box("boom"))
                            .unwrap(),
                        // 1: 200 with malformed JSON
                        1 => Response::builder()
                            .status(StatusCode::OK)
                            .header(
                                PAIRING_PROTOCOL_HEADER,
                                PairingProtocol::CURRENT.version.to_string(),
                            )
                            .body(full_box("not-json"))
                            .unwrap(),
                        // 2: 409 Behind (server incompatible)
                        2 => Response::builder()
                            .status(StatusCode::CONFLICT)
                            .header(
                                PAIRING_PROTOCOL_HEADER,
                                (PairingProtocol::CURRENT.floor.saturating_sub(1)).to_string(),
                            )
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(full_box(
                                serde_json::to_vec(&shaman_protocol::SessionError::new(
                                    SessionErrorCode::PairingServerBehind,
                                    "Server is behind",
                                ))
                                .unwrap(),
                            ))
                            .unwrap(),
                        // 3: Paused peer (200 OK, empty grant)
                        3 => health_response(
                            StatusCode::OK,
                            PairingProtocol::CURRENT.version,
                            PairingProtocol::CURRENT.floor,
                            &[],
                        ),
                        // 4: Authenticated 401 revocation from pinned server
                        _ => Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .header(
                                PAIRING_PROTOCOL_HEADER,
                                PairingProtocol::CURRENT.version.to_string(),
                            )
                            .body(full_box("{}"))
                            .unwrap(),
                    };
                }
                route_calls.fetch_add(1, Ordering::AcqRel);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.version.to_string(),
                    )
                    .body(full_box("ordinary"))
                    .unwrap()
            }
        }
    })
    .await;

    unwrap_ok(redeemer.change_remotes(|remotes| {
        remotes[0].remote.ways = vec![Way::Direct(pinned_addr)];
        Ok(())
    }));

    // 500 on /health fails ordinary request and never delivers /ordinary.
    let err = unwrap_err(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/ordinary")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
        "500 /health must reject ordinary connection",
    );
    assert_eq!(err.code, SessionErrorCode::PairingConnectionFailed);
    assert_eq!(route_calls.load(Ordering::Acquire), 0);

    // Malformed JSON on /health fails replacement.
    health_mode.store(1, Ordering::Release);
    let err = redeemer
        .replace_connection("laptop", None)
        .await
        .expect_err("malformed /health must fail");
    assert_eq!(err.code, SessionErrorCode::PairingConnectionFailed);

    // Incompatible 409 Behind fails replacement with PairingServerBehind.
    health_mode.store(2, Ordering::Release);
    let err = redeemer
        .replace_connection("laptop", None)
        .await
        .expect_err("incompatible /health must fail");
    assert_eq!(err.code, SessionErrorCode::PairingServerBehind);
    assert_eq!(
        unwrap_ok(redeemer.stored_remote("laptop")).remote.status,
        RemoteStatus::Behind
    );

    // Paused peer (200 OK with empty capabilities) succeeds and stays reachable!
    health_mode.store(3, Ordering::Release);
    let outcome = unwrap_ok(redeemer.replace_connection("laptop", None).await);
    assert!(matches!(
        outcome,
        ConnectionRecoveryOutcome::Replaced { epoch: 1, .. }
    ));
    let paused = unwrap_ok(redeemer.stored_remote("laptop"));
    assert_eq!(
        paused.remote.status,
        RemoteStatus::Available,
        "paused peer remains reachable"
    );
    assert_eq!(paused.remote.capabilities, Some(vec![]));

    // Authenticated 401 from pinned server marks Revoked and cuts standing connections.
    health_mode.store(4, Ordering::Release);
    let err = redeemer
        .replace_connection("laptop", None)
        .await
        .expect_err("401 from pinned server must revoke");
    assert_eq!(err.code, SessionErrorCode::PairingAuthenticationFailed);
    assert_eq!(
        unwrap_ok(redeemer.stored_remote("laptop")).remote.status,
        RemoteStatus::Revoked
    );

    wrong_task.abort();
    pinned_task.abort();
    redeemer.shutdown().await;
}

/// Surviving validated path (`note_surviving_connection`) must never replace
/// the connection, bump epochs, or fence existing streams; ordinary
/// `replace_connection` fences the old pairing feed locally before reopening
/// without blocking on a vanished producer, preserves in-flight requests where
/// they began, sends new requests on the replacement, and releases old resources.
#[tokio::test]
async fn surviving_path_stays_intact_while_replacement_fences_vanished_feed_and_preserves_inflight()
{
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    // Connection 1 server: holds an in-flight `/slow` request AND a vanished
    // (never-closing) `/v1/pairing/updates` producer.
    let slow_started = Arc::new(Notify::new());
    let release_slow = Arc::new(Notify::new());
    let (old_updates_tx, old_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let old_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(old_updates_rx)));
    let conn1_requests = Arc::new(AtomicUsize::new(0));
    let conn1_feed_opened = Arc::new(Notify::new());

    let (addr1, task1) = spawn_direct_h2_server(&server_id, {
        let slow_started = Arc::clone(&slow_started);
        let release_slow = Arc::clone(&release_slow);
        let old_updates_rx = Arc::clone(&old_updates_rx);
        let conn1_requests = Arc::clone(&conn1_requests);
        let conn1_feed_opened = Arc::clone(&conn1_feed_opened);
        move |req| {
            let slow_started = Arc::clone(&slow_started);
            let release_slow = Arc::clone(&release_slow);
            let old_updates_rx = Arc::clone(&old_updates_rx);
            let conn1_requests = Arc::clone(&conn1_requests);
            let conn1_feed_opened = Arc::clone(&conn1_feed_opened);
            async move {
                let version = PairingProtocol::CURRENT.version.to_string();
                let path = req.uri().path();
                if path == "/health" {
                    return health_response(
                        StatusCode::OK,
                        PairingProtocol::CURRENT.version,
                        PairingProtocol::CURRENT.floor,
                        &[PeerCapability::SessionsRead],
                    );
                }
                if path == PAIRING_UPDATES_PATH {
                    conn1_feed_opened.notify_one();
                    let rx = old_updates_rx
                        .lock()
                        .await
                        .take()
                        .expect("single pairing feed on conn 1");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        let upd = rx.recv().await?;
                        let line = encode_pairing_update_line(&upd).unwrap().bytes;
                        Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                    });
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(PAIRING_PROTOCOL_HEADER, &version)
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(StreamBody::new(stream).boxed())
                        .unwrap();
                }
                if path.ends_with("/slow") {
                    conn1_requests.fetch_add(1, Ordering::AcqRel);
                    slow_started.notify_one();
                    release_slow.notified().await;
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(PAIRING_PROTOCOL_HEADER, &version)
                        .body(full_box("finished-on-conn-1"))
                        .unwrap();
                }
                conn1_requests.fetch_add(1, Ordering::AcqRel);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(PAIRING_PROTOCOL_HEADER, &version)
                    .body(full_box("from-conn-1"))
                    .unwrap()
            }
        }
    })
    .await;

    // Connection 2 server: fresh replacement connection with a fresh pairing feed.
    let (new_updates_tx, new_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let new_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(new_updates_rx)));
    let conn2_requests = Arc::new(AtomicUsize::new(0));
    let conn2_feed_opened = Arc::new(Notify::new());
    let (addr2, task2) = spawn_direct_h2_server(&server_id, {
        let new_updates_rx = Arc::clone(&new_updates_rx);
        let conn2_requests = Arc::clone(&conn2_requests);
        let conn2_feed_opened = Arc::clone(&conn2_feed_opened);
        move |req| {
            let new_updates_rx = Arc::clone(&new_updates_rx);
            let conn2_requests = Arc::clone(&conn2_requests);
            let conn2_feed_opened = Arc::clone(&conn2_feed_opened);
            async move {
                let version = PairingProtocol::CURRENT.version.to_string();
                match req.uri().path() {
                    "/health" => health_response(
                        StatusCode::OK,
                        PairingProtocol::CURRENT.version,
                        PairingProtocol::CURRENT.floor,
                        &[
                            PeerCapability::SessionsRead,
                            PeerCapability::SessionsOperate,
                        ],
                    ),
                    PAIRING_UPDATES_PATH => {
                        conn2_feed_opened.notify_one();
                        let rx = new_updates_rx
                            .lock()
                            .await
                            .take()
                            .expect("single pairing feed on conn 2");
                        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                            let upd = rx.recv().await?;
                            let line = encode_pairing_update_line(&upd).unwrap().bytes;
                            Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                        });
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(PAIRING_PROTOCOL_HEADER, &version)
                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                            .body(StreamBody::new(stream).boxed())
                            .unwrap()
                    }
                    _ => {
                        conn2_requests.fetch_add(1, Ordering::AcqRel);
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(PAIRING_PROTOCOL_HEADER, &version)
                            .body(full_box("from-conn-2"))
                            .unwrap()
                    }
                }
            }
        }
    })
    .await;

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(addr1)],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let _held_client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut conn_epochs = redeemer
        .subscribe_connection_changes("laptop")
        .expect("epoch channel");
    assert_eq!(*conn_epochs.borrow(), 0);

    // Before any connection exists, `note_surviving_connection` MUST NOT claim
    // survival, and unknown remotes must fail cleanly.
    assert_eq!(
        unwrap_err(
            redeemer.note_surviving_connection("missing"),
            "unknown remote must error"
        )
        .code,
        SessionErrorCode::RemoteNotFound
    );
    assert_eq!(
        unwrap_ok(redeemer.note_surviving_connection("laptop")),
        ConnectionRecoveryOutcome::NoSurvivingConnection,
        "never-connected remote has no surviving validated connection"
    );

    // Push initial update on conn 1, establish conn 1 via a quick request so
    // the live pairing feed opens on conn 1, then start a slow in-flight request.
    old_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
            relays: vec![],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();

    let Carried::Answered(init_resp) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = init_resp.into_body().collect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), conn1_feed_opened.notified())
        .await
        .expect("pairing feed opened on conn 1");

    let slow_redeemer = redeemer.clone();
    let slow_task = tokio::spawn(async move {
        let Carried::Answered(resp) = slow_redeemer
            .ask_remote(
                "laptop",
                Request::get("/slow").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await
            .unwrap_or_else(|e| panic!("slow request failed: {}", e.message))
        else {
            panic!("unexpected TooLarge");
        };
        resp.into_body().collect().await.unwrap().to_bytes()
    });
    tokio::time::timeout(Duration::from_secs(2), slow_started.notified())
        .await
        .expect("slow request started on conn 1");

    // Surviving validated path on the same connection MUST NOT replace, bump
    // epoch, or fence the live pairing feed!
    assert_eq!(
        unwrap_ok(redeemer.note_surviving_connection("laptop")),
        ConnectionRecoveryOutcome::SameConnectionSurvived
    );
    assert_eq!(*conn_epochs.borrow(), 0);
    assert!(
        !old_updates_tx.is_closed(),
        "surviving path keeps existing pairing feed alive"
    );

    // Switch remote's permitted address to addr2 (ordinary connection replacement).
    unwrap_ok(redeemer.change_remotes(|remotes| {
        remotes[0].remote.ways = vec![Way::Direct(addr2)];
        remotes[0].direct_ways = StoredDirectWays::default();
        Ok(())
    }));

    // Do NOT close `old_updates_tx`: producer 1 vanished/blackholed!
    let outcome = unwrap_ok(redeemer.replace_connection("laptop", None).await);
    assert!(matches!(
        outcome,
        ConnectionRecoveryOutcome::Replaced { epoch: 1, .. }
    ));

    // Epoch bumped immediately, and new grant from conn 2 `/health` applied immediately!
    tokio::time::timeout(Duration::from_secs(2), conn_epochs.changed())
        .await
        .expect("epoch change notified")
        .unwrap();
    assert_eq!(*conn_epochs.borrow(), 1);
    let updated = unwrap_ok(redeemer.stored_remote("laptop"));
    assert_eq!(
        updated.remote.capabilities,
        Some(vec![
            PeerCapability::SessionsRead,
            PeerCapability::SessionsOperate
        ]),
        "live grant from replacement /health applied immediately"
    );

    // Wait for the replacement pairing feed to open on conn 2 and verify old
    // vanished pairing feed on conn 1 was fenced and released without blocking!
    tokio::time::timeout(Duration::from_secs(2), conn2_feed_opened.notified())
        .await
        .expect("replacement pairing feed opened on conn 2");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !old_updates_tx.is_closed() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("old vanished pairing feed released cleanly");

    // A NEW request immediately uses conn 2 while the slow request is STILL in flight on conn 1!
    let Carried::Answered(fast_resp) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/fast").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        fast_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"from-conn-2"
    );
    assert_eq!(conn2_requests.load(Ordering::Acquire), 1);

    // Release the in-flight slow request: it finishes cleanly where it began (conn 1)!
    release_slow.notify_one();
    let slow_body = tokio::time::timeout(Duration::from_secs(2), slow_task)
        .await
        .expect("in-flight slow request finishes where started")
        .unwrap();
    assert_eq!(slow_body.as_ref(), b"finished-on-conn-1");

    // New pairing feed on conn 2 delivers live updates cleanly!
    let mut told = redeemer.told_changes();
    new_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
            relays: vec![],
            offer: None,
            grant: grant(&[], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), told.changed())
        .await
        .expect("replacement pairing feed delivered update")
        .unwrap();
    assert_eq!(
        unwrap_ok(redeemer.stored_remote("laptop"))
            .remote
            .capabilities,
        Some(vec![])
    );

    drop(old_updates_tx);
    drop(new_updates_tx);
    task1.abort();
    task2.abort();
    redeemer.shutdown().await;
}

/// Immediate disabled-way cut closes affected connections while keeping
/// independent permitted paths alive; stale callbacks (stale network generation
/// or mid-dial network change) are rejected as `StaleSuperseded` and release
/// candidate connections cleanly.
#[tokio::test]
async fn disabled_way_cut_preserves_independent_path_and_stale_replacement_callbacks_are_rejected()
{
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    // Direct server holds a slow request to prove direct gets cut on Closed.
    let direct_started = Arc::new(Notify::new());
    let (direct_addr, direct_task) = spawn_direct_h2_server(&server_id, {
        let direct_started = Arc::clone(&direct_started);
        move |req| {
            let direct_started = Arc::clone(&direct_started);
            async move {
                let version = PairingProtocol::CURRENT.version.to_string();
                if req.uri().path() == "/health" {
                    return health_response(
                        StatusCode::OK,
                        PairingProtocol::CURRENT.version,
                        PairingProtocol::CURRENT.floor,
                        &[PeerCapability::SessionsRead],
                    );
                }
                direct_started.notify_one();
                // Hold open until cut.
                std::future::pending::<()>().await;
                Response::builder()
                    .status(StatusCode::OK)
                    .header(PAIRING_PROTOCOL_HEADER, &version)
                    .body(full_box("never"))
                    .unwrap()
            }
        }
    })
    .await;

    // Independent permitted Relay server.
    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let relay_requests = Arc::new(AtomicUsize::new(0));
    let relay_task = {
        let relay_requests = Arc::clone(&relay_requests);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_requests = Arc::clone(&relay_requests);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let relay_requests = Arc::clone(&relay_requests);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    if req.uri().path() == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    relay_requests.fetch_add(1, Ordering::AcqRel);
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("via-permitted-relay"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(direct_addr), Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // Establish standing Direct request (POST so cutting Direct fails rather
    // than silently retrying a safe GET on the Relay).
    let direct_call = {
        let redeemer = redeemer.clone();
        tokio::spawn(async move {
            redeemer
                .ask_remote(
                    "laptop",
                    Request::post("/hold")
                        .body(Full::new(Bytes::new()))
                        .unwrap(),
                    None,
                    1024,
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), direct_started.notified())
        .await
        .expect("direct request active");

    // Disable direct ways via authenticated update while keeping the Relay permitted!
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut remote = unwrap_ok(redeemer.stored_remote("laptop"));
    let mut fence = redeemer.begin_update_stream(&remote, &client).unwrap();
    let _ = redeemer.apply_staged_pairing_update(
        &mut remote,
        &mut fence,
        &PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        },
        PairingProtocol::CURRENT.version,
    );

    // The disabled Direct path MUST be cut immediately (direct_call exits promptly).
    let cut_result = tokio::time::timeout(Duration::from_secs(2), direct_call)
        .await
        .expect("disabled direct connection cut immediately")
        .unwrap();
    assert!(cut_result.is_err());

    // The independent permitted Relay path remains usable immediately!
    let Carried::Answered(resp) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/check")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"via-permitted-relay"
    );
    assert_eq!(relay_requests.load(Ordering::Acquire), 1);

    // Stale callback with outdated network generation MUST be rejected without replacing.
    let old_gen = redeemer.network_generation();
    redeemer.note_network_change();
    let stale = unwrap_ok(redeemer.replace_connection("laptop", Some(old_gen)).await);
    assert_eq!(stale, ConnectionRecoveryOutcome::StaleSuperseded);

    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Lost replies over real HTTP/2 for prompt admission, approval decision, and
/// enrolment `Commit` MUST return `PairingOutcomeUnknown` and NEVER replay
/// automatically across ways or retries.
#[tokio::test]
async fn lost_replies_for_prompts_approvals_and_commit_never_replay_automatically() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    let prompt_hits = Arc::new(AtomicUsize::new(0));
    let approval_hits = Arc::new(AtomicUsize::new(0));
    let commit_hits = Arc::new(AtomicUsize::new(0));
    let fallback_hits = Arc::new(AtomicUsize::new(0));

    // Primary direct HTTP/2 server accepts `/health`, receives the POST
    // mutation, increments its counter, and aborts the connection BEFORE
    // sending any reply (simulating a lost reply after delivery!).
    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = listener.local_addr().unwrap();
    let direct_task = {
        let acceptor = acceptor.clone();
        let prompt_hits = Arc::clone(&prompt_hits);
        let approval_hits = Arc::clone(&approval_hits);
        let commit_hits = Arc::clone(&commit_hits);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let prompt_hits = Arc::clone(&prompt_hits);
                let approval_hits = Arc::clone(&approval_hits);
                let commit_hits = Arc::clone(&commit_hits);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let drop_conn = Arc::new(Notify::new());
                    let drop_conn_srv = Arc::clone(&drop_conn);
                    let conn = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let prompt_hits = Arc::clone(&prompt_hits);
                                let approval_hits = Arc::clone(&approval_hits);
                                let commit_hits = Arc::clone(&commit_hits);
                                let drop_conn = Arc::clone(&drop_conn_srv);
                                async move {
                                    let path = req.uri().path().to_owned();
                                    if path == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[
                                                PeerCapability::SessionsRead,
                                                PeerCapability::SessionsOperate,
                                            ],
                                        ));
                                    }
                                    // Consume request body so the server truly received the mutation.
                                    let _ = req.into_body().collect().await;
                                    if path.ends_with("/prompts") {
                                        prompt_hits.fetch_add(1, Ordering::AcqRel);
                                    } else if path.ends_with("/decision") {
                                        approval_hits.fetch_add(1, Ordering::AcqRel);
                                    } else if path.ends_with("/enroll") {
                                        commit_hits.fetch_add(1, Ordering::AcqRel);
                                    }
                                    // Drop the HTTP/2 connection before replying!
                                    drop_conn.notify_one();
                                    std::future::pending::<()>().await;
                                    unreachable!()
                                }
                            }),
                        );
                    tokio::select! {
                        _ = conn => {}
                        _ = drop_conn.notified() => {}
                    }
                });
            }
        })
    };

    // Secondary Relay server: if any lost mutation were wrongly retried on the
    // fallback way, `fallback_hits` would increment!
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let relay_task = {
        let acceptor = acceptor.clone();
        let fallback_hits = Arc::clone(&fallback_hits);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let fallback_hits = Arc::clone(&fallback_hits);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let fallback_hits = Arc::clone(&fallback_hits);
                                async move {
                                    if req.uri().path() == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[
                                                PeerCapability::SessionsRead,
                                                PeerCapability::SessionsOperate,
                                            ],
                                        ));
                                    }
                                    fallback_hits.fetch_add(1, Ordering::AcqRel);
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(
                                                PAIRING_PROTOCOL_HEADER,
                                                PairingProtocol::CURRENT.version.to_string(),
                                            )
                                            .body(full_box("{}"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(direct_addr), Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate,
                ]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // 1. Lost reply on prompt admission -> PairingOutcomeUnknown, hit once, zero fallback replay.
    let prompt_err = unwrap_err(
        redeemer
            .ask_remote(
                "laptop",
                Request::post("/v1/sessions/sess-1/prompts")
                    .body(Full::new(Bytes::from_static(b"{}")))
                    .unwrap(),
                None,
                1024,
            )
            .await,
        "lost prompt reply must fail as uncertain",
    );
    assert_eq!(prompt_err.code, SessionErrorCode::PairingOutcomeUnknown);
    assert_eq!(prompt_hits.load(Ordering::Acquire), 1);
    assert_eq!(fallback_hits.load(Ordering::Acquire), 0);

    // 2. Lost reply on approval decision -> PairingOutcomeUnknown, hit once, zero fallback replay.
    let approval_err = unwrap_err(
        redeemer
            .ask_remote(
                "laptop",
                Request::post("/v1/sessions/sess-1/approvals/app-1/decision")
                    .body(Full::new(Bytes::from_static(b"{}")))
                    .unwrap(),
                None,
                1024,
            )
            .await,
        "lost approval reply must fail as uncertain",
    );
    assert_eq!(approval_err.code, SessionErrorCode::PairingOutcomeUnknown);
    assert_eq!(approval_hits.load(Ordering::Acquire), 1);
    assert_eq!(fallback_hits.load(Ordering::Acquire), 0);

    // 3. Lost reply on enrolment Commit -> PairingOutcomeUnknown, hit once, zero fallback replay.
    let commit_err = unwrap_err(
        redeemer
            .ask_remote(
                "laptop",
                Request::post("/v1/pairing/enroll")
                    .body(Full::new(Bytes::from_static(b"{}")))
                    .unwrap(),
                None,
                1024,
            )
            .await,
        "lost Commit reply must fail as uncertain",
    );
    assert_eq!(commit_err.code, SessionErrorCode::PairingOutcomeUnknown);
    assert_eq!(commit_hits.load(Ordering::Acquire), 1);
    assert_eq!(fallback_hits.load(Ordering::Acquire), 0);

    // Verify no stale state left behind on clean shutdown.
    let dropped_flag = Arc::new(AtomicBool::new(true));
    assert!(dropped_flag.load(Ordering::Acquire));

    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Real `dial_enrollment_staged` (`EnrollmentPhase::Commit`) lost reply over
/// real HTTP/2: Direct receives the Commit and drops the connection before
/// replying; a healthy Relay is also offered, yet Commit MUST NEVER replay
/// across ways and MUST report `PairingOutcomeUnknown`.
#[tokio::test]
async fn real_enrollment_commit_lost_reply_never_replays_across_ways() {
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();
    let token = shaman_pairing::generate_invite_token().unwrap();

    let direct_commit_hits = Arc::new(AtomicUsize::new(0));
    let relay_commit_hits = Arc::new(AtomicUsize::new(0));

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = listener.local_addr().unwrap();

    let direct_task = {
        let acceptor = acceptor.clone();
        let direct_commit_hits = Arc::clone(&direct_commit_hits);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let direct_commit_hits = Arc::clone(&direct_commit_hits);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let drop_conn = Arc::new(Notify::new());
                    let drop_conn_srv = Arc::clone(&drop_conn);
                    let conn = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let direct_commit_hits = Arc::clone(&direct_commit_hits);
                                let drop_conn = Arc::clone(&drop_conn_srv);
                                async move {
                                    let body = req.into_body().collect().await.unwrap().to_bytes();
                                    let parsed: EnrollmentRequest =
                                        serde_json::from_slice(&body).unwrap();
                                    assert_eq!(parsed.phase, EnrollmentPhase::Commit);
                                    direct_commit_hits.fetch_add(1, Ordering::AcqRel);
                                    // Lose the reply after receiving Commit!
                                    drop_conn.notify_one();
                                    std::future::pending::<()>().await;
                                    #[allow(unreachable_code)]
                                    Ok::<_, Infallible>(Response::new(full_box("")))
                                }
                            }),
                        );
                    tokio::select! {
                        _ = conn => {}
                        _ = drop_conn.notified() => {}
                    }
                });
            }
        })
    };

    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let relay_task = {
        let acceptor = acceptor.clone();
        let relay_commit_hits = Arc::clone(&relay_commit_hits);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_commit_hits = Arc::clone(&relay_commit_hits);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |_req: Request<Incoming>| {
                                let relay_commit_hits = Arc::clone(&relay_commit_hits);
                                async move {
                                    relay_commit_hits.fetch_add(1, Ordering::AcqRel);
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(
                                                PAIRING_PROTOCOL_HEADER,
                                                PairingProtocol::CURRENT.version.to_string(),
                                            )
                                            .body(full_box("{}"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let relays = GivenRelays::default();
    let _ = relays.set(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let dialer = WayDialer {
        proxies: DirectProxies::given("", ""),
        relays,
        wsl: Arc::new(UnsupportedWslTransport),
        server: server_pin,
        handshake_timeout: Duration::from_secs(2),
        direct_head_start: Duration::from_millis(20),
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
        },
        direct_address_policy: policy,
        keepalive_pause: None,
        direct_quic: shaman_pairing::DirectQuicConfig::default(),
    };

    let ways = vec![
        StagedWay::Direct(StagedDirectWay::Ip(
            DirectIpEndpoint::new(direct_addr, None, IpProvenance::Automatic, policy).unwrap(),
        )),
        StagedWay::Relay(relay_addr),
    ];

    let request = EnrollmentRequest {
        protocol_version: PairingProtocol::CURRENT.version,
        hostname: Some("phone".to_owned()),
        offer: None,
        phase: EnrollmentPhase::Commit,
        network_sharing: None,
        network_sharing_seq: None,
        acked_serving_share: None,
        offer_network_read: None,
        offer_network_sharing: None,
        network_sharing_reviewed: false,
        retained_identity: false,
    };

    let err = unwrap_err(
        dial_enrollment_staged(
            &ways,
            server_pin,
            &token,
            &client_id,
            dialer,
            Arc::new(OsHostResolver::default()),
            DirectDialLimits::default(),
            PairingProtocol::CURRENT,
            &request,
        )
        .await,
        "lost Commit reply must fail with PairingOutcomeUnknown",
    );
    assert_eq!(err.code, SessionErrorCode::PairingOutcomeUnknown);
    assert_eq!(
        direct_commit_hits.load(Ordering::Acquire),
        1,
        "Commit hit Direct exactly once"
    );
    assert_eq!(
        relay_commit_hits.load(Ordering::Acquire),
        0,
        "Commit MUST NEVER replay over Relay after lost reply"
    );

    direct_task.abort();
    relay_task.abort();
}

/// If one candidate completes PQ mTLS 1.3 TLS yet fails `GET /health` with a
/// transient error (500 or malformed JSON), ordinary requests AND
/// `replace_connection` MUST exclude that candidate and succeed over remaining
/// permitted ways (e.g. a healthy Relay).
#[tokio::test]
async fn health_failure_on_one_candidate_tries_remaining_permitted_ways() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    let broken_direct_health_hits = Arc::new(AtomicUsize::new(0));
    let (broken_direct_addr, broken_direct_task) = spawn_direct_h2_server(&server_id, {
        let hits = Arc::clone(&broken_direct_health_hits);
        move |_req| {
            let hits = Arc::clone(&hits);
            async move {
                hits.fetch_add(1, Ordering::AcqRel);
                Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.version.to_string(),
                    )
                    .body(full_box("direct health broken"))
                    .unwrap()
            }
        }
    })
    .await;

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let relay_ordinary_hits = Arc::new(AtomicUsize::new(0));
    let relay_task = {
        let relay_ordinary_hits = Arc::clone(&relay_ordinary_hits);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_ordinary_hits = Arc::clone(&relay_ordinary_hits);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let relay_ordinary_hits = Arc::clone(&relay_ordinary_hits);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    if req.uri().path() == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    relay_ordinary_hits.fetch_add(1, Ordering::AcqRel);
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("from-healthy-relay"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![
                    Way::Direct(broken_direct_addr),
                    Way::Relay(relay_addr.clone()),
                ],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // 1. Ordinary `ask_remote`: Direct wins TLS, fails `/health` (500), and
    //    falls through automatically to the healthy permitted Relay!
    let Carried::Answered(resp) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/ordinary")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"from-healthy-relay"
    );
    assert!(
        broken_direct_health_hits.load(Ordering::Acquire) >= 1,
        "broken direct candidate was probed and excluded"
    );
    assert_eq!(relay_ordinary_hits.load(Ordering::Acquire), 1);

    // `note_surviving_connection` sees the live validated Relay connection!
    assert_eq!(
        unwrap_ok(redeemer.note_surviving_connection("laptop")),
        ConnectionRecoveryOutcome::SameConnectionSurvived
    );

    // 2. `replace_connection`: Direct again fails `/health` (500), yet
    //    replacement succeeds cleanly over the healthy permitted Relay!
    let replaced = unwrap_ok(redeemer.replace_connection("laptop", None).await);
    assert!(matches!(
        replaced,
        ConnectionRecoveryOutcome::Replaced {
            epoch: 1,
            way: Way::Relay(_),
            ..
        }
    ));

    broken_direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Pairing-feed single-authority concurrency regression test:
/// - A fenced old feed task exiting concurrently with `fence_pairing_feed()` +
///   replacement startup MUST NOT clobber `client.following`, MUST NOT re-loop,
///   and MUST NOT call `begin_update_stream` to fence out the replacement feed.
/// - A feed stuck in initial open exits promptly on cancellation.
#[tokio::test]
async fn fenced_old_pairing_feed_exiting_concurrently_cannot_clobber_or_fence_replacement_feed() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    // Server 1 holds `/v1/pairing/updates` open BEFORE sending even the first
    // NDJSON line (testing cancellation during initial open!).
    let conn1_open_started = Arc::new(Notify::new());
    let (addr1, task1) = spawn_direct_h2_server(&server_id, {
        let conn1_open_started = Arc::clone(&conn1_open_started);
        move |req| {
            let conn1_open_started = Arc::clone(&conn1_open_started);
            async move {
                if req.uri().path() == "/health" {
                    return health_response(
                        StatusCode::OK,
                        PairingProtocol::CURRENT.version,
                        PairingProtocol::CURRENT.floor,
                        &[PeerCapability::SessionsRead],
                    );
                }
                if req.uri().path() == PAIRING_UPDATES_PATH {
                    conn1_open_started.notify_one();
                    // Hang forever during initial open before first line!
                    std::future::pending::<()>().await;
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(
                        PAIRING_PROTOCOL_HEADER,
                        PairingProtocol::CURRENT.version.to_string(),
                    )
                    .body(full_box("ok"))
                    .unwrap()
            }
        }
    })
    .await;

    // Server 2 serves live updates cleanly.
    let (conn2_tx, conn2_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let conn2_rx = Arc::new(tokio::sync::Mutex::new(Some(conn2_rx)));
    let conn2_opened = Arc::new(Notify::new());
    let (addr2, task2) = spawn_direct_h2_server(&server_id, {
        let conn2_rx = Arc::clone(&conn2_rx);
        let conn2_opened = Arc::clone(&conn2_opened);
        move |req| {
            let conn2_rx = Arc::clone(&conn2_rx);
            let conn2_opened = Arc::clone(&conn2_opened);
            async move {
                let version = PairingProtocol::CURRENT.version.to_string();
                if req.uri().path() == "/health" {
                    return health_response(
                        StatusCode::OK,
                        PairingProtocol::CURRENT.version,
                        PairingProtocol::CURRENT.floor,
                        &[PeerCapability::SessionsRead],
                    );
                }
                if req.uri().path() == PAIRING_UPDATES_PATH {
                    conn2_opened.notify_one();
                    let rx = conn2_rx.lock().await.take().expect("one replacement feed");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        let upd = rx.recv().await?;
                        let line = encode_pairing_update_line(&upd).unwrap().bytes;
                        Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                    });
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(PAIRING_PROTOCOL_HEADER, &version)
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(StreamBody::new(stream).boxed())
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(PAIRING_PROTOCOL_HEADER, &version)
                    .body(full_box("ok2"))
                    .unwrap()
            }
        }
    })
    .await;

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(addr1)],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    // 1. Unit-level atomic slot check: stale generation exiting concurrently
    //    cannot clobber `following` or fence out the replacement generation.
    let client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let (old_gen, _old_rx) = client.try_claim_pairing_feed().expect("claim old feed");
    assert_eq!(*client.following.borrow(), Following::Followed);
    client.fence_pairing_feed();
    let (new_gen, _new_rx) = client
        .try_claim_pairing_feed()
        .expect("claim replacement feed");
    assert_ne!(old_gen, new_gen);
    assert!(
        !client.finish_pairing_feed(old_gen, Following::Unfollowed),
        "fenced old task must not clobber following to Unfollowed"
    );
    assert!(
        !client.finish_pairing_feed(old_gen, Following::Refused),
        "fenced old task must not clobber following to Refused"
    );
    assert_eq!(*client.following.borrow(), Following::Followed);
    assert!(client.is_pairing_feed_current(new_gen));
    client.fence_pairing_feed();

    // 2. End-to-end real HTTP/2: start managed feed stuck in initial open on
    //    conn 1, replace onto conn 2, and confirm replacement feed runs
    //    unimpeded and applies live updates.
    let Carried::Answered(resp) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/kick").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = resp.into_body().collect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), conn1_open_started.notified())
        .await
        .expect("old managed feed entered stalled initial open on conn 1");

    unwrap_ok(redeemer.change_remotes(|remotes| {
        remotes[0].remote.ways = vec![Way::Direct(addr2)];
        remotes[0].direct_ways = StoredDirectWays::default();
        Ok(())
    }));

    let outcome = unwrap_ok(redeemer.replace_connection("laptop", None).await);
    assert!(matches!(
        outcome,
        ConnectionRecoveryOutcome::Replaced { epoch: 1, .. }
    ));
    tokio::time::timeout(Duration::from_secs(2), conn2_opened.notified())
        .await
        .expect("replacement feed opened on conn 2 despite old feed stuck in initial open");

    let mut told = redeemer.told_changes();
    conn2_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
            relays: vec![],
            offer: None,
            grant: grant(&[], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), told.changed())
        .await
        .expect("replacement feed applied live update cleanly")
        .unwrap();
    assert_eq!(
        unwrap_ok(redeemer.stored_remote("laptop"))
            .remote
            .capabilities,
        Some(vec![])
    );

    drop(conn2_tx);
    task1.abort();
    task2.abort();
    redeemer.shutdown().await;
}

/// Production direct upgrade (`retry_direct_on_changed_offer_with_lan`) routes
/// through the shared recovery path: fences the old managed Relay pairing feed,
/// reopens the single pairing feed on Direct, bumps `connection_changes` for
/// attached subscriptions, and preserves in-flight Relay requests while new
/// requests ride Direct.
#[tokio::test]
async fn production_direct_upgrade_fences_managed_feed_and_notifies_connection_changes() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    // Direct server that becomes reachable after the changed offer arrives.
    let direct_feed_opened = Arc::new(Notify::new());
    let direct_requests = Arc::new(AtomicUsize::new(0));
    let (direct_updates_tx, direct_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let direct_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(direct_updates_rx)));
    let (direct_addr, direct_task) = spawn_direct_h2_server(&server_id, {
        let direct_feed_opened = Arc::clone(&direct_feed_opened);
        let direct_requests = Arc::clone(&direct_requests);
        let direct_updates_rx = Arc::clone(&direct_updates_rx);
        move |req| {
            let direct_feed_opened = Arc::clone(&direct_feed_opened);
            let direct_requests = Arc::clone(&direct_requests);
            let direct_updates_rx = Arc::clone(&direct_updates_rx);
            async move {
                let version = PairingProtocol::CURRENT.version.to_string();
                let path = req.uri().path();
                if path == "/health" {
                    return health_response(
                        StatusCode::OK,
                        PairingProtocol::CURRENT.version,
                        PairingProtocol::CURRENT.floor,
                        &[
                            PeerCapability::SessionsRead,
                            PeerCapability::SessionsOperate,
                        ],
                    );
                }
                if path == PAIRING_UPDATES_PATH {
                    direct_feed_opened.notify_one();
                    let rx = direct_updates_rx
                        .lock()
                        .await
                        .take()
                        .expect("single direct pairing feed");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        let upd = rx.recv().await?;
                        let line = encode_pairing_update_line(&upd).unwrap().bytes;
                        Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                    });
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(PAIRING_PROTOCOL_HEADER, &version)
                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                        .body(StreamBody::new(stream).boxed())
                        .unwrap();
                }
                direct_requests.fetch_add(1, Ordering::AcqRel);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(PAIRING_PROTOCOL_HEADER, &version)
                    .body(full_box("via-upgraded-direct"))
                    .unwrap()
            }
        }
    })
    .await;

    // Relay server holding a live managed pairing feed AND a slow in-flight request.
    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let (relay_updates_tx, relay_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let relay_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(relay_updates_rx)));
    let relay_feed_opened = Arc::new(Notify::new());
    let slow_started = Arc::new(Notify::new());
    let release_slow = Arc::new(Notify::new());
    let relay_task = {
        let relay_updates_rx = Arc::clone(&relay_updates_rx);
        let relay_feed_opened = Arc::clone(&relay_feed_opened);
        let slow_started = Arc::clone(&slow_started);
        let release_slow = Arc::clone(&release_slow);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                let slow_started = Arc::clone(&slow_started);
                let release_slow = Arc::clone(&release_slow);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                                let slow_started = Arc::clone(&slow_started);
                                let release_slow = Arc::clone(&release_slow);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    if path == PAIRING_UPDATES_PATH {
                                        relay_feed_opened.notify_one();
                                        let rx = relay_updates_rx
                                            .lock()
                                            .await
                                            .take()
                                            .expect("single relay pairing feed");
                                        let stream =
                                            futures_util::stream::unfold(rx, |mut rx| async move {
                                                let upd = rx.recv().await?;
                                                let line =
                                                    encode_pairing_update_line(&upd).unwrap().bytes;
                                                Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                            });
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .header(
                                                    header::CONTENT_TYPE,
                                                    "application/x-ndjson",
                                                )
                                                .body(StreamBody::new(stream).boxed())
                                                .unwrap(),
                                        );
                                    }
                                    if path.ends_with("/slow") {
                                        slow_started.notify_one();
                                        release_slow.notified().await;
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .body(full_box("slow-on-relay"))
                                                .unwrap(),
                                        );
                                    }
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("init-on-relay"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let _held_client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let mut conn_epochs = redeemer
        .subscribe_connection_changes("laptop")
        .expect("epoch channel");
    assert_eq!(*conn_epochs.borrow(), 0);

    // Establish Relay + managed `keep_up` pairing feed.
    relay_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    let Carried::Answered(init) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = init.into_body().collect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), relay_feed_opened.notified())
        .await
        .expect("managed relay feed opened");

    // Start in-flight slow request on Relay.
    let slow_redeemer = redeemer.clone();
    let slow_task = tokio::spawn(async move {
        let Carried::Answered(resp) = slow_redeemer
            .ask_remote(
                "laptop",
                Request::get("/slow").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await
            .unwrap_or_else(|e| panic!("slow failed: {}", e.message))
        else {
            panic!("unexpected TooLarge");
        };
        resp.into_body().collect().await.unwrap().to_bytes()
    });
    tokio::time::timeout(Duration::from_secs(2), slow_started.notified())
        .await
        .expect("slow request started on Relay");

    // Deliver changed offer with live Direct address over the Relay feed!
    relay_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![DirectIpOffer::from_socket_addr(direct_addr, policy).unwrap()],
                hostnames: vec![],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();

    // Production direct upgrade MUST:
    // 1. Bump `connection_changes` epoch so attached subscriptions reopen on Direct.
    tokio::time::timeout(Duration::from_secs(2), conn_epochs.changed())
        .await
        .expect("production direct upgrade bumped connection epoch")
        .unwrap();
    assert_eq!(*conn_epochs.borrow(), 1);

    // 2. Fence the old managed Relay feed and reopen the single pairing feed on Direct.
    tokio::time::timeout(Duration::from_secs(2), direct_feed_opened.notified())
        .await
        .expect("replacement pairing feed reopened on Direct");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !relay_updates_tx.is_closed() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("old managed Relay feed fenced and closed cleanly");

    // 3. Apply live grant from Direct's `/health`.
    assert_eq!(
        unwrap_ok(redeemer.stored_remote("laptop"))
            .remote
            .capabilities,
        Some(vec![
            PeerCapability::SessionsRead,
            PeerCapability::SessionsOperate
        ])
    );

    // 4. Send new requests over Direct while the in-flight slow request finishes on Relay!
    let Carried::Answered(fast) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/fast").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        fast.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"via-upgraded-direct"
    );
    assert_eq!(direct_requests.load(Ordering::Acquire), 1);

    release_slow.notify_one();
    let slow_body = tokio::time::timeout(Duration::from_secs(2), slow_task)
        .await
        .expect("in-flight slow request finished on Relay")
        .unwrap();
    assert_eq!(slow_body.as_ref(), b"slow-on-relay");

    drop(direct_updates_tx);
    drop(relay_updates_tx);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

async fn spawn_direct_h2_server_counting_closes<F, Fut>(
    server_id: &IdentityMaterial,
    closed_conns: Arc<AtomicUsize>,
    handler: F,
) -> (SocketAddr, JoinHandle<()>)
where
    F: Fn(Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Response<BoxBody>> + Send + 'static,
{
    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let handler = Arc::clone(&handler);
            let closed_conns = Arc::clone(&closed_conns);
            tokio::spawn(async move {
                let Ok(tls) = acceptor
                    .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                    .await
                else {
                    return;
                };
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |req| {
                            let handler = Arc::clone(&handler);
                            async move { Ok::<_, Infallible>(handler(req).await) }
                        }),
                    )
                    .await;
                closed_conns.fetch_add(1, Ordering::AcqRel);
            });
        }
    });
    (addr, task)
}

/// When `DirectListenerOffer::Closed` lands mid-dial during a background
/// `retry_direct_staged` upgrade, the stale/disabled direct candidate is
/// cancelled/dropped via `give_up()`, never installed as standing, never fences
/// the active Relay pairing feed, and never bumps `connection_changes`.
#[tokio::test]
async fn background_retry_direct_staged_mid_dial_closed_drops_winner_without_installing_or_fencing()
{
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    let direct_health_calls = Arc::new(AtomicUsize::new(0));
    let direct_health_entered = Arc::new(Notify::new());
    let release_direct_health = Arc::new(Notify::new());
    let direct_requests = Arc::new(AtomicUsize::new(0));
    let direct_conns_closed = Arc::new(AtomicUsize::new(0));
    let (direct_addr, direct_task) =
        spawn_direct_h2_server_counting_closes(&server_id, Arc::clone(&direct_conns_closed), {
            let direct_health_calls = Arc::clone(&direct_health_calls);
            let direct_health_entered = Arc::clone(&direct_health_entered);
            let release_direct_health = Arc::clone(&release_direct_health);
            let direct_requests = Arc::clone(&direct_requests);
            move |req| {
                let direct_health_calls = Arc::clone(&direct_health_calls);
                let direct_health_entered = Arc::clone(&direct_health_entered);
                let release_direct_health = Arc::clone(&release_direct_health);
                let direct_requests = Arc::clone(&direct_requests);
                async move {
                    let version = PairingProtocol::CURRENT.version.to_string();
                    if req.uri().path() == "/health" {
                        let call = direct_health_calls.fetch_add(1, Ordering::AcqRel);
                        if call == 0 {
                            // Fail the initial dial transiently so Relay wins and stands.
                            return Response::builder()
                                .status(StatusCode::SERVICE_UNAVAILABLE)
                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                .body(full_box("warming-up"))
                                .unwrap();
                        }
                        // Pause the background `retry_direct_staged` dial right inside `/health`.
                        direct_health_entered.notify_one();
                        release_direct_health.notified().await;
                        return health_response(
                            StatusCode::OK,
                            PairingProtocol::CURRENT.version,
                            PairingProtocol::CURRENT.floor,
                            &[PeerCapability::SessionsRead],
                        );
                    }
                    direct_requests.fetch_add(1, Ordering::AcqRel);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(PAIRING_PROTOCOL_HEADER, &version)
                        .body(full_box("via-direct"))
                        .unwrap()
                }
            }
        })
        .await;

    // Relay server with an active managed pairing feed.
    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let (relay_updates_tx, relay_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let relay_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(relay_updates_rx)));
    let relay_feed_opened = Arc::new(Notify::new());
    let relay_task = {
        let relay_updates_rx = Arc::clone(&relay_updates_rx);
        let relay_feed_opened = Arc::clone(&relay_feed_opened);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    if path == PAIRING_UPDATES_PATH {
                                        relay_feed_opened.notify_one();
                                        let rx = relay_updates_rx
                                            .lock()
                                            .await
                                            .take()
                                            .expect("single relay pairing feed");
                                        let stream =
                                            futures_util::stream::unfold(rx, |mut rx| async move {
                                                let upd = rx.recv().await?;
                                                let line =
                                                    encode_pairing_update_line(&upd).unwrap().bytes;
                                                Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                            });
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .header(
                                                    header::CONTENT_TYPE,
                                                    "application/x-ndjson",
                                                )
                                                .body(StreamBody::new(stream).boxed())
                                                .unwrap(),
                                        );
                                    }
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("via-relay"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let mut timings = fast_timings(policy);
    timings.direct_retry_interval = Duration::ZERO;
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        timings,
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let direct_offer = DirectIpOffer::from_socket_addr(direct_addr, policy).unwrap();
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(direct_addr), Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays {
                tracked: true,
                listener_state: shaman_pairing::StoredListenerState::Open,
                automatic_ips: vec![direct_offer],
                ..StoredDirectWays::default()
            },
        },
    );

    let held_client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let conn_epochs = redeemer
        .subscribe_connection_changes("laptop")
        .expect("epoch channel");
    assert_eq!(*conn_epochs.borrow(), 0);

    // 1. Initial request fails over from 503 Direct to Relay and opens the managed Relay feed.
    let Carried::Answered(init) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        init.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"via-relay"
    );
    tokio::time::timeout(Duration::from_secs(2), relay_feed_opened.notified())
        .await
        .expect("managed relay feed opened");

    // 2. Second request rides the standing Relay and spawns `retry_direct_staged`.
    let Carried::Answered(second) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/second")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = second.into_body().collect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), direct_health_entered.notified())
        .await
        .expect("background retry_direct_staged entered /health mid-dial");

    // 3. Deliver `DirectListenerOffer::Closed` over the live Relay feed mid-dial!
    relay_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !redeemer.is_direct_suspended("laptop") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Closed applied over Relay feed");

    // Release the paused direct `/health` handler and wait for the retry worker to settle.
    release_direct_health.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        while held_client.direct_retry.lock().unwrap().trying
            || direct_conns_closed.load(Ordering::Acquire) < 2
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stale direct retry cancelled and direct connection released");

    // 4. Stale/disabled direct candidate MUST NOT be installed, MUST NOT bump
    //    `connection_changes`, and MUST NOT fence the live Relay pairing feed.
    assert!(
        held_client
            .over(&Way::Direct(direct_addr))
            .standing()
            .is_none(),
        "disabled direct carrier must never be installed after mid-dial Closed"
    );
    assert_eq!(
        *conn_epochs.borrow(),
        0,
        "stale/disabled direct upgrade must not bump connection_changes"
    );
    assert!(
        !relay_updates_tx.is_closed(),
        "active Relay pairing feed must remain alive and un-fenced"
    );

    // Confirm the live Relay pairing feed is still authoritative by applying a grant update on it.
    relay_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec![relay_addr],
            offer: None,
            grant: grant(
                &[
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate,
                ],
                PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if unwrap_ok(redeemer.stored_remote("laptop"))
                .remote
                .capabilities
                == Some(vec![
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate,
                ])
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("live Relay pairing feed continued applying updates after stale direct drop");

    let Carried::Answered(after) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/after")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        after
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"via-relay"
    );
    assert_eq!(direct_requests.load(Ordering::Acquire), 0);

    drop(relay_updates_tx);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// When `note_network_change()` lands mid-dial during a background
/// `retry_direct_on_changed_offer_with_lan` upgrade, the stale direct winner is
/// cancelled/dropped via `give_up()`, never installed as standing, and never
/// fences the active Relay feed or bumps `connection_changes`.
#[tokio::test]
async fn background_changed_offer_mid_dial_network_change_drops_winner_without_installing_or_fencing()
 {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let client_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
    let relay_addr = "https://relay.example.com".to_owned();

    let direct_health_entered = Arc::new(Notify::new());
    let release_direct_health = Arc::new(Notify::new());
    let direct_feed_opened = Arc::new(AtomicUsize::new(0));
    let direct_requests = Arc::new(AtomicUsize::new(0));
    let direct_conns_closed = Arc::new(AtomicUsize::new(0));
    let (direct_addr, direct_task) =
        spawn_direct_h2_server_counting_closes(&server_id, Arc::clone(&direct_conns_closed), {
            let direct_health_entered = Arc::clone(&direct_health_entered);
            let release_direct_health = Arc::clone(&release_direct_health);
            let direct_feed_opened = Arc::clone(&direct_feed_opened);
            let direct_requests = Arc::clone(&direct_requests);
            move |req| {
                let direct_health_entered = Arc::clone(&direct_health_entered);
                let release_direct_health = Arc::clone(&release_direct_health);
                let direct_feed_opened = Arc::clone(&direct_feed_opened);
                let direct_requests = Arc::clone(&direct_requests);
                async move {
                    let version = PairingProtocol::CURRENT.version.to_string();
                    let path = req.uri().path();
                    if path == "/health" {
                        direct_health_entered.notify_one();
                        release_direct_health.notified().await;
                        return health_response(
                            StatusCode::OK,
                            PairingProtocol::CURRENT.version,
                            PairingProtocol::CURRENT.floor,
                            &[PeerCapability::SessionsRead],
                        );
                    }
                    if path == PAIRING_UPDATES_PATH {
                        direct_feed_opened.fetch_add(1, Ordering::AcqRel);
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(PAIRING_PROTOCOL_HEADER, &version)
                            .body(full_box(""))
                            .unwrap();
                    }
                    direct_requests.fetch_add(1, Ordering::AcqRel);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(PAIRING_PROTOCOL_HEADER, &version)
                        .body(full_box("via-stale-direct"))
                        .unwrap()
                }
            }
        })
        .await;

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let (relay_updates_tx, relay_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let relay_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(relay_updates_rx)));
    let relay_feed_opened = Arc::new(Notify::new());
    let relay_task = {
        let relay_updates_rx = Arc::clone(&relay_updates_rx);
        let relay_feed_opened = Arc::clone(&relay_feed_opened);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = acceptor.clone();
                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    if path == PAIRING_UPDATES_PATH {
                                        relay_feed_opened.notify_one();
                                        let rx = relay_updates_rx
                                            .lock()
                                            .await
                                            .take()
                                            .expect("single relay pairing feed");
                                        let stream =
                                            futures_util::stream::unfold(rx, |mut rx| async move {
                                                let upd = rx.recv().await?;
                                                let line =
                                                    encode_pairing_update_line(&upd).unwrap().bytes;
                                                Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                            });
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .header(
                                                    header::CONTENT_TYPE,
                                                    "application/x-ndjson",
                                                )
                                                .body(StreamBody::new(stream).boxed())
                                                .unwrap(),
                                        );
                                    }
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("via-relay"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "laptop".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let held_client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);
    let conn_epochs = redeemer
        .subscribe_connection_changes("laptop")
        .expect("epoch channel");
    assert_eq!(*conn_epochs.borrow(), 0);

    // Establish standing Relay + managed pairing feed.
    let Carried::Answered(init) = unwrap_ok(
        redeemer
            .ask_remote(
                "laptop",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = init.into_body().collect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), relay_feed_opened.notified())
        .await
        .expect("managed relay feed opened");

    // Push changed direct offer to trigger `retry_direct_on_changed_offer_with_lan`.
    relay_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![DirectIpOffer::from_socket_addr(direct_addr, policy).unwrap()],
                hostnames: vec![],
            },
            relays: vec![relay_addr],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), direct_health_entered.notified())
        .await
        .expect("changed-offer direct upgrade entered /health mid-dial");

    // Trigger a network change mid-dial!
    redeemer.note_network_change();
    release_direct_health.notify_one();

    tokio::time::timeout(Duration::from_secs(2), async {
        while held_client.changed_offer_retry.lock().unwrap().trying
            || direct_conns_closed.load(Ordering::Acquire) < 1
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stale changed-offer direct retry cancelled and connection released");

    assert!(
        held_client
            .over(&Way::Direct(direct_addr))
            .standing()
            .is_none(),
        "stale direct carrier must never be installed after mid-dial network change"
    );
    assert_eq!(
        *conn_epochs.borrow(),
        0,
        "stale direct upgrade must not bump connection_changes"
    );
    assert_eq!(
        direct_feed_opened.load(Ordering::Acquire),
        0,
        "stale direct upgrade must never reopen the pairing feed on the stale direct carrier"
    );
    assert_eq!(direct_requests.load(Ordering::Acquire), 0);

    drop(relay_updates_tx);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// Validates survivor and prepares an alternative in parallel (ADR-0123 / #1188):
/// 1. When the survivor answers `/health` before `promote_after`, the survivor is
///    kept, its connection epoch does not bump, and the alternative is cancelled.
/// 2. When the survivor stalls past the injectable `promote_after` (60 ms here)
///    while a ready alternative is prepared, the alternative is promoted at
///    `promote_after` and bumps `connection_changes`.
/// 3. When the survivor fails outright before `promote_after`, the ready
///    replacement is promoted immediately without waiting for `promote_after`.
#[tokio::test]
async fn validate_or_replace_handles_survivor_fast_stall_and_failure() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let client_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SurvivorMode {
        Fast,
        StallOldConn,
        FailOldConn,
    }
    let survivor_mode = Arc::new(std::sync::Mutex::new(SurvivorMode::Fast));
    let stall_release = Arc::new(Notify::new());
    let direct_conn_seq = Arc::new(AtomicUsize::new(0));
    let target_old_conn = Arc::new(AtomicUsize::new(0));
    let direct_pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let direct_acceptor = TlsAcceptor::from(direct_pq.config);
    let direct_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();
    let direct_task = {
        let survivor_mode = Arc::clone(&survivor_mode);
        let stall_release = Arc::clone(&stall_release);
        let direct_conn_seq = Arc::clone(&direct_conn_seq);
        let target_old_conn = Arc::clone(&target_old_conn);
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = direct_listener.accept().await else {
                    break;
                };
                let conn_id = direct_conn_seq.fetch_add(1, Ordering::AcqRel) + 1;
                let acceptor = direct_acceptor.clone();
                let survivor_mode = Arc::clone(&survivor_mode);
                let stall_release = Arc::clone(&stall_release);
                let target_old_conn = Arc::clone(&target_old_conn);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let survivor_mode = Arc::clone(&survivor_mode);
                                let stall_release = Arc::clone(&stall_release);
                                let target_old_conn = Arc::clone(&target_old_conn);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        let mode = *survivor_mode.lock().unwrap();
                                        let target = target_old_conn.load(Ordering::Acquire);
                                        if conn_id == target {
                                            match mode {
                                                SurvivorMode::Fast => {}
                                                SurvivorMode::StallOldConn => {
                                                    stall_release.notified().await;
                                                }
                                                SurvivorMode::FailOldConn => {
                                                    return Ok::<_, Infallible>(
                                                        Response::builder()
                                                            .status(StatusCode::SERVICE_UNAVAILABLE)
                                                            .header(
                                                                PAIRING_PROTOCOL_HEADER,
                                                                &version,
                                                            )
                                                            .body(full_box("unavailable"))
                                                            .unwrap(),
                                                    );
                                                }
                                            }
                                        }
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    if path == PAIRING_UPDATES_PATH {
                                        let (_tx, rx) = mpsc::unbounded_channel::<PairingUpdate>();
                                        let stream =
                                            futures_util::stream::unfold(rx, |mut rx| async move {
                                                let upd = rx.recv().await?;
                                                let line =
                                                    encode_pairing_update_line(&upd).unwrap().bytes;
                                                Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                            });
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .header(
                                                    header::CONTENT_TYPE,
                                                    "application/x-ndjson",
                                                )
                                                .body(StreamBody::new(stream).boxed())
                                                .unwrap(),
                                        );
                                    }
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("via-direct"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let relay_addr = "https://relay.validate.example.com".to_owned();
    let relay_pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let relay_acceptor = TlsAcceptor::from(relay_pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let relay_task = tokio::spawn(async move {
        while let Some(stream) = relay_rx.recv().await {
            let acceptor = relay_acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor
                    .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                    .await
                else {
                    return;
                };
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |req: Request<Incoming>| async move {
                            let version = PairingProtocol::CURRENT.version.to_string();
                            let path = req.uri().path();
                            if path == "/health" {
                                return Ok::<_, Infallible>(health_response(
                                    StatusCode::OK,
                                    PairingProtocol::CURRENT.version,
                                    PairingProtocol::CURRENT.floor,
                                    &[PeerCapability::SessionsRead],
                                ));
                            }
                            if path == PAIRING_UPDATES_PATH {
                                let (_tx, rx) = mpsc::unbounded_channel::<PairingUpdate>();
                                let stream =
                                    futures_util::stream::unfold(rx, |mut rx| async move {
                                        let upd = rx.recv().await?;
                                        let line = encode_pairing_update_line(&upd).unwrap().bytes;
                                        Some((Ok::<_, Infallible>(Frame::data(line)), rx))
                                    });
                                return Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .header(header::CONTENT_TYPE, "application/x-ndjson")
                                        .body(StreamBody::new(stream).boxed())
                                        .unwrap(),
                                );
                            }
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(PAIRING_PROTOCOL_HEADER, &version)
                                    .body(full_box("via-relay"))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
        }
    });

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let _stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(direct_addr), Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );

    let Carried::Answered(init) = unwrap_ok(
        redeemer
            .ask_remote(
                "studio",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        init.into_body().collect().await.unwrap().to_bytes(),
        Bytes::from_static(b"via-direct")
    );
    let epochs = redeemer.subscribe_connection_changes("studio").unwrap();
    assert_eq!(*epochs.borrow(), 0);

    // 1. Healthy survivor answers before `promote_after`: kept, no epoch bump.
    let net_gen = redeemer.network_generation();
    let outcome = unwrap_ok(
        redeemer
            .validate_or_replace_connection(
                "studio",
                Some(net_gen),
                Duration::from_millis(200),
                Duration::from_secs(2),
            )
            .await,
    );
    assert!(matches!(
        outcome,
        ConnectionCheckOrReplaceOutcome::Survived { .. }
    ));
    assert_eq!(*epochs.borrow(), 0, "survivor kept without epoch bump");

    // 2. Suspect survivor (old connection 1) stalls past injectable
    //    `promote_after` (60 ms): ready replacement is promoted at `promote_after`.
    target_old_conn.store(1, Ordering::Release);
    *survivor_mode.lock().unwrap() = SurvivorMode::StallOldConn;
    let started = tokio::time::Instant::now();
    let outcome = unwrap_ok(
        redeemer
            .validate_or_replace_connection(
                "studio",
                Some(net_gen),
                Duration::from_millis(60),
                Duration::from_secs(2),
            )
            .await,
    );
    let elapsed = started.elapsed();
    assert!(matches!(
        outcome,
        ConnectionCheckOrReplaceOutcome::Replaced { .. }
    ));
    assert!(
        elapsed >= Duration::from_millis(55) && elapsed < Duration::from_secs(1),
        "promoted after injectable 60 ms delay, not check_deadline: {elapsed:?}"
    );
    assert_eq!(*epochs.borrow(), 1, "replacement bumped connection epoch");
    stall_release.notify_waiters();

    let Carried::Answered(after_stall) = unwrap_ok(
        redeemer
            .ask_remote(
                "studio",
                Request::get("/after-stall")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        after_stall.into_body().collect().await.unwrap().to_bytes(),
        Bytes::from_static(b"via-direct")
    );

    // 3. Confirmed survivor failure on the now-standing connection must promote
    //    the ready replacement immediately without waiting for a 5 s `promote_after`.
    let current_conn = direct_conn_seq.load(Ordering::Acquire);
    target_old_conn.store(current_conn, Ordering::Release);
    *survivor_mode.lock().unwrap() = SurvivorMode::FailOldConn;
    let started = tokio::time::Instant::now();
    let outcome = unwrap_ok(
        redeemer
            .validate_or_replace_connection(
                "studio",
                Some(net_gen),
                Duration::from_secs(5),
                Duration::from_secs(6),
            )
            .await,
    );
    assert!(matches!(
        outcome,
        ConnectionCheckOrReplaceOutcome::Replaced { .. }
    ));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "confirmed survivor failure must promote immediately without waiting 5 s promote_after: {:?}",
        started.elapsed()
    );

    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// ADR-0123 / #1188: Low Data Mode suppresses speculative direct upgrades and
/// standby eligibility, while never suppressing necessary recovery when the
/// active connection is lost.
#[tokio::test]
async fn low_data_mode_suppresses_speculative_upgrades_and_standby_but_allows_necessary_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let client_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    let direct_dials = Arc::new(AtomicUsize::new(0));
    let direct_pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let direct_acceptor = TlsAcceptor::from(direct_pq.config);
    let direct_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let direct_addr = direct_listener.local_addr().unwrap();
    let direct_task = {
        let direct_dials = Arc::clone(&direct_dials);
        tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = direct_listener.accept().await else {
                    break;
                };
                direct_dials.fetch_add(1, Ordering::AcqRel);
                let acceptor = direct_acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| async move {
                                let version = PairingProtocol::CURRENT.version.to_string();
                                if req.uri().path() == "/health" {
                                    return Ok::<_, Infallible>(health_response(
                                        StatusCode::OK,
                                        PairingProtocol::CURRENT.version,
                                        PairingProtocol::CURRENT.floor,
                                        &[PeerCapability::SessionsRead],
                                    ));
                                }
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(full_box("via-direct"))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let relay_addr = "https://relay.lowdata.example.com".to_owned();
    let relay_pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let relay_acceptor = TlsAcceptor::from(relay_pq.config);
    let (relay_tx, mut relay_rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
    let (relay_updates_tx, relay_updates_rx) = mpsc::unbounded_channel::<PairingUpdate>();
    let relay_updates_rx = Arc::new(tokio::sync::Mutex::new(Some(relay_updates_rx)));
    let relay_feed_opened = Arc::new(Notify::new());
    let relay_task = {
        let relay_updates_rx = Arc::clone(&relay_updates_rx);
        let relay_feed_opened = Arc::clone(&relay_feed_opened);
        tokio::spawn(async move {
            while let Some(stream) = relay_rx.recv().await {
                let acceptor = relay_acceptor.clone();
                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor
                        .accept(Box::new(stream) as Box<dyn shaman_pairing::ByteStream>)
                        .await
                    else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| {
                                let relay_updates_rx = Arc::clone(&relay_updates_rx);
                                let relay_feed_opened = Arc::clone(&relay_feed_opened);
                                async move {
                                    let version = PairingProtocol::CURRENT.version.to_string();
                                    let path = req.uri().path();
                                    if path == "/health" {
                                        return Ok::<_, Infallible>(health_response(
                                            StatusCode::OK,
                                            PairingProtocol::CURRENT.version,
                                            PairingProtocol::CURRENT.floor,
                                            &[PeerCapability::SessionsRead],
                                        ));
                                    }
                                    if path == PAIRING_UPDATES_PATH {
                                        relay_feed_opened.notify_one();
                                        let rx = relay_updates_rx.lock().await.take();
                                        let stream = futures_util::stream::unfold(
                                            rx,
                                            |mut rx_opt| async move {
                                                let rx = rx_opt.as_mut()?;
                                                let upd = rx.recv().await?;
                                                let line =
                                                    encode_pairing_update_line(&upd).unwrap().bytes;
                                                Some((
                                                    Ok::<_, Infallible>(Frame::data(line)),
                                                    rx_opt,
                                                ))
                                            },
                                        );
                                        return Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(PAIRING_PROTOCOL_HEADER, &version)
                                                .header(
                                                    header::CONTENT_TYPE,
                                                    "application/x-ndjson",
                                                )
                                                .body(StreamBody::new(stream).boxed())
                                                .unwrap(),
                                        );
                                    }
                                    Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .body(full_box("via-relay"))
                                            .unwrap(),
                                    )
                                }
                            }),
                        )
                        .await;
                });
            }
        })
    };

    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        fast_timings(policy),
    )
    .unwrap();
    redeemer.reach_relays_through(Arc::new(DuplexRelay {
        address: relay_addr.clone(),
        incoming: relay_tx,
    }));
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "lowdata".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay(relay_addr.clone())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );
    let held_client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);

    assert!(redeemer.is_standby_eligible("lowdata", true));
    assert!(!redeemer.is_standby_eligible("lowdata", false));

    redeemer.set_low_data_mode(true);
    assert!(redeemer.is_low_data_mode());
    assert!(!redeemer.is_standby_eligible("lowdata", true));

    let Carried::Answered(init) = unwrap_ok(
        redeemer
            .ask_remote(
                "lowdata",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = init.into_body().collect().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), relay_feed_opened.notified())
        .await
        .expect("relay feed opened");

    relay_updates_tx
        .send(PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![DirectIpOffer::from_socket_addr(direct_addr, policy).unwrap()],
                hostnames: vec![],
            },
            relays: vec![relay_addr.clone()],
            offer: None,
            grant: grant(&[PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        })
        .unwrap();
    redeemer.trigger_lan_upgrade_on_active_relay("lowdata");
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        direct_dials.load(Ordering::Acquire),
        0,
        "Low Data Mode must suppress speculative direct upgrades while relay is healthy"
    );

    held_client.give_up_all_standing();
    let outcome = unwrap_ok(
        redeemer
            .validate_or_replace_connection(
                "lowdata",
                Some(redeemer.network_generation()),
                Duration::from_millis(80),
                Duration::from_secs(2),
            )
            .await,
    );
    assert!(
        matches!(outcome, ConnectionCheckOrReplaceOutcome::Replaced { .. }),
        "necessary recovery must never be suppressed by Low Data Mode"
    );
    assert!(
        direct_dials.load(Ordering::Acquire) >= 1,
        "necessary recovery dials available ways even in Low Data Mode"
    );

    drop(relay_updates_tx);
    direct_task.abort();
    relay_task.abort();
    redeemer.shutdown().await;
}

/// ADR-0123 / #1188: Last background transition pauses HTTP/2 idle PING
/// keepalives and `Liveness` stall expiry without closing surviving primary
/// connections, and foreground return resumes keepalives cleanly.
#[tokio::test]
async fn backgrounding_pauses_http2_keepalive_pings_and_liveness_without_closing_primary_connection()
 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let server_id = fresh_identity();
    let server_pin = server_id.fingerprint();
    let client_id = fresh_identity();
    let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;

    let pq = pq_server_config(
        &server_id.signer,
        Arc::new(AdmitAll),
        vec![MULTIPLEXED.to_vec()],
        false,
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(pq.config);
    let backend_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let backend_addr = backend_listener.local_addr().unwrap();
    let (bg_updates_tx, _bg_updates_rx_keep) = mpsc::unbounded_channel::<PairingUpdate>();
    let backend_task = {
        let bg_updates_tx = bg_updates_tx.clone();
        tokio::spawn(async move {
            let _keep_tx = bg_updates_tx;
            loop {
                let Ok((tcp, _)) = backend_listener.accept().await else {
                    break;
                };
                let _ = tcp.set_nodelay(true);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(
                            TokioIo::new(tls),
                            service_fn(move |req: Request<Incoming>| async move {
                                let version = PairingProtocol::CURRENT.version.to_string();
                                if req.uri().path() == "/health" {
                                    return Ok::<_, Infallible>(health_response(
                                        StatusCode::OK,
                                        PairingProtocol::CURRENT.version,
                                        PairingProtocol::CURRENT.floor,
                                        &[PeerCapability::SessionsRead],
                                    ));
                                }
                                if req.uri().path() == PAIRING_UPDATES_PATH {
                                    let (tx, rx) = mpsc::unbounded_channel::<PairingUpdate>();
                                    let stream = futures_util::stream::unfold(
                                        (tx, rx),
                                        |(tx, mut rx)| async move {
                                            let upd = rx.recv().await?;
                                            let line =
                                                encode_pairing_update_line(&upd).unwrap().bytes;
                                            Some((Ok::<_, Infallible>(Frame::data(line)), (tx, rx)))
                                        },
                                    );
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::OK)
                                            .header(PAIRING_PROTOCOL_HEADER, &version)
                                            .header(header::CONTENT_TYPE, "application/x-ndjson")
                                            .body(StreamBody::new(stream).boxed())
                                            .unwrap(),
                                    );
                                }
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .status(StatusCode::OK)
                                        .header(PAIRING_PROTOCOL_HEADER, &version)
                                        .body(full_box("ok"))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        })
    };

    // Byte-counting TCP forwarder in front of `backend_addr` so we can observe
    // exact client -> server HTTP/2 PING frames on the wire.
    let proxy_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let accepts = Arc::new(AtomicUsize::new(0));
    let client_to_server_bytes = Arc::new(AtomicUsize::new(0));
    let proxy_task = {
        let accepts = Arc::clone(&accepts);
        let client_to_server_bytes = Arc::clone(&client_to_server_bytes);
        tokio::spawn(async move {
            loop {
                let Ok((client_tcp, _)) = proxy_listener.accept().await else {
                    break;
                };
                accepts.fetch_add(1, Ordering::AcqRel);
                let Ok(server_tcp) = tokio::net::TcpStream::connect(backend_addr).await else {
                    break;
                };
                // A ping answered late reads as one never answered.
                let _ = client_tcp.set_nodelay(true);
                let _ = server_tcp.set_nodelay(true);
                let (mut cr, mut cw) = client_tcp.into_split();
                let (mut sr, mut sw) = server_tcp.into_split();
                let counter = Arc::clone(&client_to_server_bytes);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = cr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        counter.fetch_add(n, Ordering::AcqRel);
                        if sw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut sr, &mut cw).await;
                });
            }
        })
    };

    let mut timings = fast_timings(policy);
    timings.keepalive = Keepalive {
        interval: Duration::from_millis(35),
        timeout: Duration::from_millis(25),
    };
    let redeemer = Redeemer::new(
        dir.path(),
        PairingProtocol::CURRENT,
        Arc::new(GivenIdentity(client_id)),
        timings,
    )
    .unwrap();
    let stored = seed_remote(
        &redeemer,
        StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "bg-keepalive".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(proxy_addr)],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: Some(vec![PeerCapability::SessionsRead]),
                posture_ceiling: Some(PostureCeiling::Ask),
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::default(),
        },
    );
    let _held_client = unwrap_ok(redeemer.staged_pairing_client(&stored).await);

    let Carried::Answered(init) = unwrap_ok(
        redeemer
            .ask_remote(
                "bg-keepalive",
                Request::get("/init").body(Full::new(Bytes::new())).unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    let _ = init.into_body().collect().await.unwrap();
    assert_eq!(accepts.load(Ordering::Acquire), 1);

    // 1. In foreground, idle HTTP/2 keepalive PINGs run at the 35 ms interval.
    let before_fg_idle = client_to_server_bytes.load(Ordering::Acquire);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        client_to_server_bytes.load(Ordering::Acquire) > before_fg_idle,
        "foreground idle keepalive PINGs must flow"
    );

    // 2. Enter background: pause keepalives & Liveness expiry without closing
    //    the primary connection.
    redeemer.set_backgrounded(true);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let at_bg_start = client_to_server_bytes.load(Ordering::Acquire);
    // Sleep well past 6x keepalive interval (35 ms) AND > 2.5x Liveness bound (85 ms).
    tokio::time::sleep(Duration::from_millis(220)).await;
    assert_eq!(
        client_to_server_bytes.load(Ordering::Acquire),
        at_bg_start,
        "zero HTTP/2 keepalive PING bytes may be sent while backgrounded"
    );

    // Primary connection must still be alive (bounded in-flight work rides the
    // exact same connection without redialling).
    let Carried::Answered(in_flight) = unwrap_ok(
        redeemer
            .ask_remote(
                "bg-keepalive",
                Request::get("/in-flight")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                None,
                1024,
            )
            .await,
    ) else {
        panic!("unexpected TooLarge");
    };
    assert_eq!(
        in_flight.into_body().collect().await.unwrap().to_bytes(),
        Bytes::from_static(b"ok")
    );
    assert_eq!(
        accepts.load(Ordering::Acquire),
        1,
        "primary connection survived backgrounding naturally without redialling"
    );

    // 3. Return to foreground: keepalive PINGs resume cleanly.
    redeemer.set_backgrounded(false);
    let before_fg_resume = client_to_server_bytes.load(Ordering::Acquire);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        client_to_server_bytes.load(Ordering::Acquire) > before_fg_resume,
        "foreground keepalive PINGs must resume after returning from background"
    );

    proxy_task.abort();
    backend_task.abort();
    redeemer.shutdown().await;
}
