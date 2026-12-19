//! A connection-local extension supplied only by the packet owner. Ordinary
//! listeners have neither the extension nor the advertised feature (#1208).
use super::*;
use shaman_pairing::probes::{MAX_BYTES, ProbeOffer, VERSION, supported};
use shaman_quic::packet::shared::probes::Probes;

type Owner = Arc<StdMutex<Probes>>;

pub(super) fn eligible(
    state: &ServingState,
    connection: &ServingConnectionInfo,
    headers: &HeaderMap,
) -> bool {
    state.protocol.version >= VERSION
        && shaman_pairing::stated_version(headers).is_some_and(|v| v >= VERSION)
        && connection.enrollment_token.is_none()
        && !connection.arrived_via_wsl
}

pub(super) fn transport_support(
    controller: &ServingController,
    grant: &PeerGrant,
    ready: bool,
) -> shaman_pairing::TransportSupport {
    let support = controller.transport_support.borrow().clone();
    if ready
        && controller.address().is_some()
        && controller.advertised_udp_listener().is_some()
        && peer_access::lacking(grant, peer_access::DIRECT_PROBES, false).is_none()
    {
        shaman_pairing::TransportSupport::from_features(
            support
                .iter()
                .chain([shaman_pairing::TransportFeature::DirectProbes]),
        )
    } else {
        support
    }
}

pub(super) async fn coordinate(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    owner: Option<axum::Extension<Owner>>,
    paths: Option<axum::Extension<shaman_quic::ServerMultipathHandle>>,
    request: Request<Body>,
) -> Response {
    let controller = &state.controller;
    let Some(pin) = connection.peer_pin else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(peer) = controller.enrolled_peer(pin) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(refusal) = controller.peer_speaks(&peer.fingerprint, request.headers()) {
        return failure_response(refusal);
    }
    if connection.enrollment_token.is_some()
        || connection.arrived_via_wsl
        || peer_access::lacking(&peer.grant, peer_access::DIRECT_PROBES, false).is_some()
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Capture generations before awaiting the body. Reopening even at
    // the same address cannot revive an earlier control request.
    let listener = controller.listener();
    let udp = controller.subscribe_udp_listening();
    let support = controller.transport_support.subscribe();
    let revocation = controller
        .revocations
        .read()
        .unwrap()
        .get(&peer.fingerprint)
        .cloned();
    let permitted = move || {
        revocation.as_ref().is_some_and(|r| r.is_live())
            && matches!(listener.has_changed(), Ok(false))
            && matches!(udp.has_changed(), Ok(false))
            && matches!(support.has_changed(), Ok(false))
    };
    let available = || {
        controller.address().is_some()
            && controller.advertised_udp_listener().is_some()
            && state.protocol.version >= VERSION
            && (paths
                .as_ref()
                .is_some_and(|paths| paths.can_respond() || paths.probe_owner().is_some())
                || supported(
                    state.protocol.version,
                    &controller.transport_support.borrow(),
                ))
    };
    if !available() || shaman_pairing::stated_version(request.headers()).is_none_or(|v| v < VERSION)
    {
        shaman_pairing::traversal_event!(
            "server probes unavailable client={} listener={} udp={} ready={} compatible={}",
            pin.short_hex(),
            controller.address().is_some(),
            controller.advertised_udp_listener().is_some(),
            paths.as_ref().is_some_and(|p| p.can_respond()),
            eligible(&state, &connection, request.headers())
        );
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(server) = controller.current_serving_pin() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let owner = paths
        .as_ref()
        .and_then(|paths| paths.probe_owner())
        .or_else(|| owner.map(|extension| extension.0));
    let window = owner
        .as_ref()
        .map(|owner| owner.lock().unwrap().window())
        .unwrap_or_else(|| shaman_quic::packet::shared::probes::ProbeTimings::default().window);
    let Ok(Ok(bytes)) =
        tokio::time::timeout(window, axum::body::to_bytes(request.into_body(), MAX_BYTES)).await
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Never include a parse error or the offending payload in the response.
    let Ok(offer) = serde_json::from_slice::<ProbeOffer>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !available() || !controller.is_enrolled_peer(pin) {
        return StatusCode::NOT_FOUND.into_response();
    }
    shaman_pairing::traversal_event!(
        "server probe offer client={} ipv4={:?} ipv6={:?} lifetime_ms={}",
        pin.short_hex(),
        offer.ipv4,
        offer.ipv6,
        offer.lifetime_ms
    );
    let answer = if let Some(paths) = paths {
        paths.accept_probes(pin, server, offer, permitted)
    } else {
        owner.and_then(|owner| {
            let mut probes = owner.lock().unwrap();
            if !probes.matches(pin, server) {
                return None;
            }
            probes.accept(offer, tokio::time::Instant::now().into_std(), permitted)
        })
    };
    if let Some(answer) = answer {
        shaman_pairing::traversal_event!(
            "server accepted probes client={} ipv4={:?} ipv6={:?}",
            pin.short_hex(),
            answer.offer.ipv4,
            answer.offer.ipv6
        );
        return ([(header::CACHE_CONTROL, "no-store")], Json(answer)).into_response();
    }
    shaman_pairing::traversal_event!("server declined probes client={}", pin.short_hex());
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_pairing::{
        TransportFeature, TransportSupport,
        probes::{LIFETIME_MS, PATH, ProbeAnswer},
    };
    use shaman_protocol::{IssueInviteRequest, PeerGrant, PostureCeiling, ServingSettings, Way};
    use shaman_quic::packet::shared::SharedSockets;

    async fn paused_peer(
        dir: &std::path::Path,
        pin: Fingerprint,
    ) -> (ServingController, ServingSettings) {
        let controller =
            ServingController::for_tests(dir, IdentityKey::new(dir), "http://127.0.0.1:9");
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            discovery: false,
            bind_address: "127.0.0.1".parse().unwrap(),
            ..Default::default()
        };
        controller.adopt(settings.clone()).await.unwrap();
        let issued = controller
            .issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct("192.0.2.5:4000".parse().unwrap())])
                    .granting(PeerGrant::new([], PostureCeiling::Ask)),
            )
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        controller.enroll_test_peer_pin(
            pin,
            shaman_pairing::parse_invite(&issued.invite)
                .unwrap_or_else(|e| panic!("{}", e.message))
                .token,
            "paused",
        );

        (controller, settings)
    }

    #[tokio::test]
    async fn paused_peer_needs_open_listener_live_owner_and_transport_support() {
        assert_eq!(peer_access::DIRECT_PROBES, PeerAccess::Enrolled);
        assert_eq!(
            peer_route_class(&Method::POST, PATH),
            PeerRouteClass::Administration
        );
        let dir = tempfile::tempdir().unwrap();
        let pin = Fingerprint::from_bytes([11; 32]);
        let (controller, settings) = paused_peer(dir.path(), pin).await;
        let mut sockets = SharedSockets::default();
        let (_endpoint, _routes, port) = sockets
            .open(
                std::net::UdpSocket::bind("127.0.0.1:0").unwrap(),
                None,
                None,
                |_, _| true,
            )
            .unwrap();
        let mut probes = sockets.probes(pin, controller.current_serving_pin().unwrap(), || true);
        let now = std::time::Instant::now();
        assert!(
            probes.stage(
                port.test_reflection("192.0.2.5:4001".parse().unwrap(), now)
                    .unwrap(),
                now
            )
        );
        let owner = Arc::new(StdMutex::new(probes));
        let router = controller.pairing_router();
        let ask = async |version: u32, with_owner: bool, body: Vec<u8>| {
            let mut req = Request::post(PATH).body(Body::from(body)).unwrap();
            *req.headers_mut() = PairingProtocol {
                version,
                ..PairingProtocol::CURRENT
            }
            .stated();
            req.extensions_mut()
                .insert(ConnectInfo(ServingConnectionInfo {
                    peer_pin: Some(pin),
                    peer_identity: None,
                    enrollment_token: None,
                    arrived_via_wsl: false,
                }));
            if with_owner {
                req.extensions_mut().insert(owner.clone());
            }
            tower_service::Service::call(&mut router.clone(), req)
                .await
                .unwrap()
        };
        let offer = || {
            serde_json::to_vec(&ProbeOffer {
                attempt: [7; 16],
                ready: true,
                lifetime_ms: LIFETIME_MS,
                ipv4: Some("192.0.2.8:4002".parse().unwrap()),
                ipv6: None,
            })
            .unwrap()
        };
        assert_eq!(
            ask(VERSION, true, offer()).await.status(),
            StatusCode::NOT_FOUND
        );
        let support = TransportSupport::from_features([TransportFeature::DirectProbes]);
        controller.set_staged_transport_support(support.clone());
        assert_eq!(
            ask(PairingProtocol::CURRENT.floor, true, offer())
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            ask(VERSION, false, offer()).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            ask(VERSION, true, vec![0; MAX_BYTES + 1]).await.status(),
            StatusCode::BAD_REQUEST
        );
        let answer = ask(VERSION, true, offer()).await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert_eq!(answer.headers()[header::CACHE_CONTROL], "no-store");
        let answer: ProbeAnswer = serde_json::from_slice(
            &axum::body::to_bytes(answer.into_body(), MAX_BYTES)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(answer.secret != [0; 32]);
        assert_eq!(answer.offer.attempt, [7; 16]);
        assert_eq!(
            ask(VERSION, true, offer()).await.status(),
            StatusCode::NOT_FOUND
        );
        controller
            .adopt(ServingSettings {
                listener: false,
                ..settings
            })
            .await
            .unwrap();
        assert!(
            owner
                .lock()
                .unwrap()
                .tick(std::time::Instant::now())
                .is_none()
        );
        controller.set_staged_transport_support(support);
        assert_eq!(
            ask(VERSION, true, vec![]).await.status(),
            StatusCode::NOT_FOUND
        );
        controller
            .remove_peer(&pin.to_hex())
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(
            ask(VERSION, true, offer()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        controller.shutdown().await;
    }

    struct ProbeBinder {
        seam: ServingTransportSeam,
        owner: Owner,
    }

    impl shaman_quic::H3PairingBinder for ProbeBinder {
        type Service = shaman_quic::MapRequestBody<Router, fn(shaman_quic::H3RequestBody) -> Body>;
        type ResBody = Body;

        fn bind_peer(
            &self,
            facts: shaman_quic::CompletedQuicPeerFacts,
        ) -> shaman_quic::H3BoundPeerService<Self::Service> {
            let (router, cut, activity) = self
                .seam
                .bind_connection(VerifiedPeerFacts::new(
                    facts.peer_identity().clone(),
                    facts.enrollment_token().cloned(),
                    facts.arrived_via_wsl(),
                ))
                .into_parts();
            shaman_quic::H3BoundPeerService::new(
                shaman_quic::MapRequestBody::new(
                    router.layer(axum::Extension(self.owner.clone())),
                    Body::new,
                ),
                Box::pin(async move { cut.revoked().await }),
                Box::new(activity),
            )
        }
    }

    #[tokio::test]
    async fn coordinate_probes_survives_floor_refusal_until_peer_removal() {
        use shaman_identity::{IdentityKind, testing::deterministic_signer};
        use shaman_quic::{
            H3PairingClient, H3PairingDialTarget, H3PairingServer, H3PairingServerConfig,
            QuicCipherSuitePolicy, QuicTlsServerConfig,
        };
        use std::{
            net::UdpSocket,
            time::{Duration, Instant},
        };

        let dir = tempfile::tempdir().unwrap();
        let signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [23; 32]);
        let pin = signer.fingerprint();
        let (controller, _) = paused_peer(dir.path(), pin).await;
        let server = controller.transport_seam().identity_signer().await.unwrap();
        let bind = || UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut client_sockets = SharedSockets::default();
        let (endpoint, _routes, mut client_port) = client_sockets
            .open(bind(), None, None, |_, to| to.ip().is_loopback())
            .unwrap();
        let mut probes = client_sockets.probes(pin, server.fingerprint(), || true);
        assert!(probes.stage_test_loopback(&client_port, Instant::now()));

        for version in [
            PairingProtocol::CURRENT.floor,
            PairingProtocol::CURRENT.version,
        ] {
            let mut serving = controller.clone();
            serving.protocol.version = version;
            let seam = serving.transport_seam();
            let tls = QuicTlsServerConfig::new(
                &server,
                seam.client_eligibility(),
                QuicCipherSuitePolicy::Standard,
            )
            .unwrap();
            let mut sockets = SharedSockets::default();
            let (listener, _routes, mut port) = sockets
                .open(
                    bind(),
                    None,
                    Some(tls.clone().into_noq_server_config()),
                    |_, to| to.ip().is_loopback(),
                )
                .unwrap();
            port.set_direct(true);
            let mut responder = sockets.probes(pin, server.fingerprint(), || true);
            assert!(responder.stage_test_loopback(&port, Instant::now()));
            let owner = Arc::new(StdMutex::new(responder));
            let handle = H3PairingServer::start(
                listener,
                tls,
                seam.handshake_admission(),
                Arc::new(ProbeBinder {
                    seam,
                    owner: owner.clone(),
                }),
                H3PairingServerConfig::default(),
            )
            .unwrap();
            let target = H3PairingDialTarget::new(
                &endpoint,
                server.fingerprint(),
                &signer,
                handle.local_addr().unwrap(),
            );
            let (connection, health) = H3PairingClient::connect_authenticated(&target)
                .await
                .unwrap();
            assert_eq!(health.protocol_version, version);
            assert!(!connection.coordinate_probes(&mut probes).await);
            if version == PairingProtocol::CURRENT.version {
                serving.set_staged_transport_support(TransportSupport::from_features([
                    TransportFeature::DirectProbes,
                ]));
                assert!(connection.coordinate_probes(&mut probes).await);
                // No restaging after either unsupported health response.
                probes.tick(Instant::now()).unwrap();
                let challenge = tokio::time::timeout(Duration::from_secs(2), port.recv())
                    .await
                    .unwrap()
                    .unwrap();
                owner.lock().unwrap().receive(&challenge, Instant::now());
                let response = tokio::time::timeout(Duration::from_secs(2), client_port.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    probes.receive(&response, Instant::now()),
                    Some(handle.local_addr().unwrap())
                );
                let now = Instant::now();
                assert!(owner.lock().unwrap().tick(now).is_some());
                controller
                    .remove_peer(&pin.to_hex())
                    .unwrap_or_else(|e| panic!("{}", e.message));
                assert!(controller.advertised_udp_listener().is_some());
                assert!(owner.lock().unwrap().tick(now).is_none());
            }
            handle.shutdown_abrupt().await;
        }
        controller.shutdown().await;
    }
}
