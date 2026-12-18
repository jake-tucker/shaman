//! A connection-local extension supplied only by the packet owner. Ordinary
//! listeners have neither the extension nor the advertised feature (#1208).
use super::*;
use shaman_pairing::probes::{MAX_BYTES, ProbeOffer, VERSION, supported};
use shaman_quic::packet::shared::probes::Probes;

type Owner = Arc<StdMutex<Probes>>;

pub(super) async fn coordinate(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    owner: Option<axum::Extension<Owner>>,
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
            && supported(
                state.protocol.version,
                &controller.transport_support.borrow(),
            )
    };
    if !available() || shaman_pairing::stated_version(request.headers()).is_none_or(|v| v < VERSION)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(axum::Extension(owner)) = owner else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(Ok(bytes)) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        axum::body::to_bytes(request.into_body(), MAX_BYTES),
    )
    .await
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
    let Some(server) = controller.current_serving_pin() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut probes = owner.lock().unwrap();
    if probes.matches(pin, server)
        && let Some(answer) = probes.accept(offer, std::time::Instant::now(), permitted)
    {
        return ([(header::CACHE_CONTROL, "no-store")], Json(answer)).into_response();
    }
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

    #[tokio::test]
    async fn paused_peer_needs_open_listener_live_owner_and_transport_support() {
        assert_eq!(peer_access::DIRECT_PROBES, PeerAccess::Enrolled);
        assert_eq!(
            peer_route_class(&Method::POST, PATH),
            PeerRouteClass::Administration
        );
        let dir = tempfile::tempdir().unwrap();
        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            discovery: false,
            bind_address: "127.0.0.1".parse().unwrap(),
            ..Default::default()
        };
        controller.adopt(settings.clone()).await.unwrap();
        let pin = Fingerprint::from_bytes([11; 32]);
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
        assert!(
            probes.stage(
                port.test_reflection("192.0.2.5:4001".parse().unwrap())
                    .unwrap(),
                std::time::Instant::now()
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
}
