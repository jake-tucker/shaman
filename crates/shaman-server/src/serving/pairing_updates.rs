//! Live `GET /v1/pairing/updates` NDJSON snapshot producer and HTTP handler
//! (Spec #1168, ADR-0119, ADR-0120, #507, #1177).

use std::{collections::HashSet, convert::Infallible, net::SocketAddr, num::NonZeroU16};

use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{Stream, stream};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    DirectAddressPolicy, DirectHostnameOffer, DirectIpOffer, DirectListenerOffer, DirectPorts,
    HostnameSpec, MAX_DIRECT_HOSTNAMES, MAX_PAIRING_UPDATE_LINE_BYTES, PairingUpdate,
    StagedOfferError, TransportSupport, encode_pairing_update_line_with_limit,
};
use shaman_quic::ServerMultipathHandle;
use tokio::sync::watch;

use super::{
    DirectAddressSnapshot, OpenUdpListener, PAIRING_PROTOCOL_HEADER, ServingConnectionInfo,
    ServingController, ServingState, UdpListenerState, failure_response,
};

/// Validates persistent configured hostnames (`<= 16`, no duplicates by
/// canonical hostname + port mode) before staging them on [`ServingController`].
pub(super) fn validate_configured_hostnames(
    hostnames: &[HostnameSpec],
) -> Result<(), StagedOfferError> {
    if hostnames.len() > MAX_DIRECT_HOSTNAMES {
        return Err(StagedOfferError::TooManyHostnames {
            count: hostnames.len(),
            limit: MAX_DIRECT_HOSTNAMES,
        });
    }
    let mut seen = HashSet::with_capacity(hostnames.len());
    for spec in hostnames {
        let key = (spec.host.canonical_ascii().to_owned(), spec.port_mode);
        if !seen.insert(key) {
            return Err(StagedOfferError::DuplicateWithinProvenance {
                display: spec.to_string(),
            });
        }
    }
    Ok(())
}

/// Materializes persistent configured hostnames against an open Serving
/// listener's actual bound TCP port and optional advertised UDP port
/// (`advertised_udp`), keeping explicit external TCP ports fixed without ever
/// inferring UDP forwarding, stripping explicit UDP ports when UDP is not open
/// or direct QUIC advertisement is disabled, and deduplicating by canonical key
/// within [`MAX_DIRECT_HOSTNAMES`].
pub(super) fn materialize_configured_hostnames(
    configured: &[HostnameSpec],
    listener: SocketAddr,
    advertised_udp: Option<OpenUdpListener>,
) -> Vec<DirectHostnameOffer> {
    let udp_port = advertised_udp.and_then(OpenUdpListener::port);
    let listener_ports =
        NonZeroU16::new(listener.port()).map(|tcp| DirectPorts { tcp, udp: udp_port });
    let mut out = Vec::with_capacity(configured.len().min(MAX_DIRECT_HOSTNAMES));
    let mut seen = HashSet::with_capacity(configured.len());
    for spec in configured.iter().take(MAX_DIRECT_HOSTNAMES) {
        let Some(ports) = spec.resolve_effective(listener_ports) else {
            continue;
        };
        // Only advertise UDP when local UDP is actually open AND direct QUIC
        // advertisement is opted in; explicit external TCP ports keep `udp: None`
        // (resolved by `HostnameSpec::resolve_effective`), while explicit
        // external UDP ports are preserved when local UDP is open and stripped
        // when UDP is closed/disabled.
        let effective_ports = if udp_port.is_some() {
            ports
        } else {
            DirectPorts::tcp_only(ports.tcp)
        };
        let offer = DirectHostnameOffer::new(spec.host.clone(), effective_ports);
        if seen.insert(offer.key()) {
            out.push(offer);
        }
    }
    out
}

/// Builds the [`DirectListenerOffer`] carried in a `PairingUpdate` from
/// the current [`DirectAddressSnapshot`], optional advertised UDP listener, and
/// persistent `configured_hostnames`.
///
/// Explicitly distinguishes:
/// - `Closed` -> zero direct ways (suspends all direct ways on peers).
/// - `OpenUnavailable` -> configured hostnames are still materialized
///   independently of the failed/overflowed IP scan, while peers preserve
///   previously learned automatic IPs.
/// - `Open` -> authoritative automatic IP list (possibly empty to withdraw
///   automatic IPs) plus authoritative configured hostnames, carrying the
///   opened covered UDP port when direct QUIC advertisement is enabled.
pub(super) fn build_direct_listener_offer(
    snapshot: &DirectAddressSnapshot,
    advertised_udp: Option<OpenUdpListener>,
    configured_hostnames: &[HostnameSpec],
    policy: DirectAddressPolicy,
) -> DirectListenerOffer {
    match snapshot {
        DirectAddressSnapshot::Closed => DirectListenerOffer::Closed,
        DirectAddressSnapshot::OpenUnavailable { listener, .. } => {
            DirectListenerOffer::OpenUnavailable {
                hostnames: Some(materialize_configured_hostnames(
                    configured_hostnames,
                    *listener,
                    advertised_udp,
                )),
            }
        }
        DirectAddressSnapshot::Open {
            listener,
            addresses,
            ..
        } => {
            let mut seen_ips = HashSet::with_capacity(addresses.len());
            let mut ip_offers = Vec::with_capacity(addresses.len());
            for &addr in addresses {
                if let Ok(mut offer) = DirectIpOffer::from_socket_addr(addr, policy) {
                    if let Some(open_udp) = advertised_udp
                        && open_udp.covers_address(offer.ip)
                    {
                        offer.ports.udp = open_udp.port();
                    }
                    if seen_ips.insert(offer.key()) {
                        ip_offers.push(offer);
                    }
                }
            }
            DirectListenerOffer::Open {
                addresses: ip_offers,
                hostnames: materialize_configured_hostnames(
                    configured_hostnames,
                    *listener,
                    advertised_udp,
                ),
            }
        }
    }
}

/// Builds a complete [`PairingUpdate`] snapshot for `peer_pin`,
/// returning `None` if `peer_pin` is not currently enrolled.
pub(super) fn build_pairing_update(
    controller: &ServingController,
    peer_pin: Fingerprint,
) -> Option<(PairingUpdate, u64)> {
    snapshot(controller, peer_pin, false)
}

fn snapshot(
    controller: &ServingController,
    peer_pin: Fingerprint,
    probes_ready: bool,
) -> Option<(PairingUpdate, u64)> {
    let (grant, grant_edits, discovery_secret, network_sharing) =
        controller.enrolled_peer_update_state(peer_pin)?;
    let direct_snapshot = controller.direct_addresses.snapshot();
    let advertised_udp = controller.advertised_udp_listener();
    let configured_hostnames = controller.configured_hostnames.borrow().clone();
    let direct = build_direct_listener_offer(
        &direct_snapshot,
        advertised_udp,
        &configured_hostnames,
        controller.offered_direct_address_policy,
    );
    let relays = controller.offered_relays.borrow().clone();
    let offer = controller.pair_back.told_offer(peer_pin);
    let transport_support = super::probes::transport_support(controller, &grant, probes_ready);
    Some((
        PairingUpdate {
            direct,
            relays,
            offer,
            grant: grant.into(),
            discovery_secret,
            transport_support,
            // A build that states it predates sharing says nothing of it.
            network_sharing: (controller.protocol.version
                >= shaman_protocol::NETWORK_SHARING_SINCE)
                .then_some(network_sharing),
        },
        grant_edits,
    ))
}

/// Watch subscriptions and deduplication cursor for one enrolled peer's
/// `GET /v1/pairing/updates` NDJSON stream.
struct PairingUpdatesStreamState {
    paths: Option<ServerMultipathHandle>,
    probes_ready: bool,
    direct: watch::Receiver<DirectAddressSnapshot>,
    udp: watch::Receiver<UdpListenerState>,
    advertise_direct_quic: watch::Receiver<bool>,
    hostnames: watch::Receiver<Vec<HostnameSpec>>,
    offered: watch::Receiver<Vec<String>>,
    offers: watch::Receiver<u64>,
    peers: watch::Receiver<u64>,
    discovery: watch::Receiver<u64>,
    transport: watch::Receiver<TransportSupport>,
    controller: ServingController,
    peer_pin: Fingerprint,
    line_limit: usize,
    /// Whether the initial snapshot has already been attempted (ensuring we
    /// always await a watch change on subsequent iterations, even if the
    /// initial snapshot failed to encode within `line_limit`).
    polled_initial: bool,
    last: Option<(Bytes, u64)>,
}

/// Subscribe to connection-local probe readiness alongside the persistent inputs.
fn pairing_updates_stream(
    controller: ServingController,
    peer_pin: Fingerprint,
    paths: Option<ServerMultipathHandle>,
    line_limit: usize,
) -> impl Stream<Item = Result<Bytes, Infallible>> + Send + 'static {
    // Subscribe to every live input BEFORE reading the initial snapshot so no
    // transition between subscribe and first emit can be missed.
    let initial = PairingUpdatesStreamState {
        paths,
        probes_ready: false,
        direct: controller.direct_addresses.subscribe(),
        udp: controller.subscribe_udp_listening(),
        advertise_direct_quic: controller.subscribe_advertise_direct_quic(),
        hostnames: controller.configured_hostnames.subscribe(),
        offered: controller.offered_relays.subscribe(),
        offers: controller.pair_back.tellings(),
        peers: controller.peer_changes(),
        discovery: controller.subscribe_discovery_updates(),
        transport: controller.transport_support.subscribe(),
        controller,
        peer_pin,
        line_limit,
        polled_initial: false,
        last: None,
    };

    stream::unfold(initial, |mut state| async move {
        loop {
            if state.polled_initial {
                tokio::select! {
                    _ = async { state.paths.as_ref().unwrap().probe_readiness_changed(state.probes_ready).await }, if state.paths.is_some() => {},
                    changed = state.direct.changed() => changed.ok()?,
                    changed = state.udp.changed() => changed.ok()?,
                    changed = state.advertise_direct_quic.changed() => changed.ok()?,
                    changed = state.hostnames.changed() => changed.ok()?,
                    changed = state.offered.changed() => changed.ok()?,
                    changed = state.offers.changed() => changed.ok()?,
                    changed = state.peers.changed() => changed.ok()?,
                    changed = state.discovery.changed() => changed.ok()?,
                    changed = state.transport.changed() => changed.ok()?,
                }
            }
            state.polled_initial = true;

            // Mark every watch receiver seen BEFORE building the snapshot so
            // any concurrent mutation marks its receiver dirty for the next
            // iteration.
            state.direct.borrow_and_update();
            state.udp.borrow_and_update();
            state.advertise_direct_quic.borrow_and_update();
            state.hostnames.borrow_and_update();
            state.offered.borrow_and_update();
            state.offers.borrow_and_update();
            state.peers.borrow_and_update();
            state.discovery.borrow_and_update();
            state.transport.borrow_and_update();

            // A Peer removed or withdrawn since is told nothing more and
            // NEVER receives a rotated discovery secret.
            state.probes_ready = state
                .paths
                .as_ref()
                .is_some_and(ServerMultipathHandle::can_respond);
            let (update, grant_edits) =
                snapshot(&state.controller, state.peer_pin, state.probes_ready)?;
            let encoded = match encode_pairing_update_line_with_limit(&update, state.line_limit) {
                Ok(encoded) => encoded,
                Err(error) => {
                    // Never emit an oversized line or silently truncate, and
                    // never spin-loop: `polled_initial` is already true so the
                    // next loop iteration awaits a state change.
                    tracing::warn!(%error, "could not encode pairing update within line limit");
                    continue;
                }
            };
            // An edit that leaves the Peer's Grant equal to what was last
            // told still increments `grant_edits`, so the Peer hears it may
            // ask again.
            let saying = Some((encoded.bytes.clone(), grant_edits));
            if state.last == saying {
                continue;
            }
            state.last = saying;
            return Some((Ok::<_, Infallible>(encoded.bytes), state));
        }
    })
}

/// Live Axum HTTP handler for `GET /v1/pairing/updates` (#1177).
///
/// Admits any enrolled peer — including paused and relay-only peers — enforces
/// protocol version compatibility, refuses non-enrolled peers with `401`, and
/// streams complete `application/x-ndjson` `PairingUpdate` lines bounded
/// to 64 KiB.
pub(super) async fn tell_pairing_updates(
    paths: Option<axum::Extension<ServerMultipathHandle>>,
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    headers: HeaderMap,
) -> Response {
    tell_pairing_updates_inner(
        state,
        connection,
        headers,
        paths.map(|p| p.0),
        MAX_PAIRING_UPDATE_LINE_BYTES,
    )
}

fn tell_pairing_updates_inner(
    state: ServingState,
    connection: ServingConnectionInfo,
    headers: HeaderMap,
    paths: Option<ServerMultipathHandle>,
    max_line_bytes: usize,
) -> Response {
    let Some((peer_pin, id)) = connection.peer_pin.and_then(|pin| {
        let id = state.controller.enrolled_peer(pin)?.fingerprint;
        Some((pin, id))
    }) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(refusal) = state.controller.peer_speaks(&id, &headers) {
        return failure_response(refusal);
    }
    let paths = paths.filter(|_| super::probes::eligible(&state, &connection, &headers));
    let body = Body::from_stream(pairing_updates_stream(
        state.controller,
        peer_pin,
        paths,
        max_line_bytes,
    ));
    let mut response = ([(header::CONTENT_TYPE, "application/x-ndjson")], body).into_response();
    response.headers_mut().insert(
        PAIRING_PROTOCOL_HEADER,
        state
            .protocol
            .version
            .to_string()
            .parse()
            .expect("protocol version is a valid header value"),
    );
    response
}

#[cfg(test)]
mod tests {
    use std::{
        net::{IpAddr, Ipv4Addr},
        sync::{Arc, Mutex as StdMutex},
        time::Duration,
    };

    use axum::{
        Router,
        body::Body,
        extract::ConnectInfo,
        http::{Request, StatusCode},
        routing::get,
    };
    use shaman_identity::Fingerprint;
    use shaman_pairing::{
        DirectHostname, DirectHostnameOffer, DirectIpOffer, DirectListenerOffer, DirectPorts,
        HostnameSpec, MAX_DIRECT_ADDRESSES, MAX_PAIRING_UPDATE_LINE_BYTES, PAIRING_UPDATES_PATH,
        PairingProtocol, PairingUpdate, PairingUpdateStream, ToldOffer, TransportFeature,
        TransportSupport, discovery::DiscoverySecret, parse_invite,
        parse_pairing_update_line_with_limit,
    };
    use uuid::Uuid;

    use crate::{
        protocol::{
            IssueInviteRequest, PeerCapability, PeerGrant, PostureCeiling, ServingSettings,
            UpdatePeerRequest, Way,
        },
        serving::{
            IdentityKey, InterfaceAddress, InterfaceScanner, ServingConnectionInfo,
            ServingController, ServingState,
        },
    };

    use super::*;

    fn pin(label: &[u8]) -> Fingerprint {
        Fingerprint::from_bytes(*blake3::hash(label).as_bytes())
    }

    struct ScriptedScanner {
        next: StdMutex<std::io::Result<Vec<InterfaceAddress>>>,
    }

    impl ScriptedScanner {
        fn ok(ips: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                next: StdMutex::new(Ok(ips
                    .iter()
                    .map(|ip| InterfaceAddress {
                        name: "en0".to_owned(),
                        ip: ip.parse().unwrap(),
                        is_up: true,
                        scope_id: None,
                    })
                    .collect())),
            })
        }

        fn err(msg: &str) -> Arc<Self> {
            Arc::new(Self {
                next: StdMutex::new(Err(std::io::Error::other(msg))),
            })
        }

        fn set_ok(&self, ips: &[&str]) {
            *self.next.lock().unwrap() = Ok(ips
                .iter()
                .map(|ip| InterfaceAddress {
                    name: "en0".to_owned(),
                    ip: ip.parse().unwrap(),
                    is_up: true,
                    scope_id: None,
                })
                .collect());
        }
    }

    impl InterfaceScanner for ScriptedScanner {
        fn scan(
            &self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = std::io::Result<Vec<InterfaceAddress>>>
                    + Send
                    + 'static,
            >,
        > {
            let result = match &*self.next.lock().unwrap() {
                Ok(v) => Ok(v.clone()),
                Err(e) => Err(std::io::Error::new(e.kind(), e.to_string())),
            };
            Box::pin(async move { result })
        }
    }

    fn staged_router(controller: &ServingController, line_limit: usize) -> Router {
        let state = ServingState {
            controller: controller.clone(),
            protocol: controller.protocol,
            hostname: "test-host".to_owned(),
        };
        if line_limit == MAX_PAIRING_UPDATE_LINE_BYTES {
            Router::new()
                .route(PAIRING_UPDATES_PATH, get(tell_pairing_updates))
                .with_state(state)
        } else {
            Router::new()
                .route(
                    PAIRING_UPDATES_PATH,
                    get(
                        move |State(state): State<ServingState>,
                              ConnectInfo(conn): ConnectInfo<ServingConnectionInfo>,
                              headers: HeaderMap| async move {
                            tell_pairing_updates_inner(state, conn, headers, None, line_limit)
                        },
                    ),
                )
                .with_state(state)
        }
    }

    fn conn_info(peer_pin: Option<Fingerprint>) -> ServingConnectionInfo {
        ServingConnectionInfo {
            peer_pin,
            peer_identity: None,
            enrollment_token: None,
            arrived_via_wsl: false,
        }
    }

    async fn open_updates(
        router: &Router,
        peer_pin: Option<Fingerprint>,
        protocol: PairingProtocol,
    ) -> Response {
        let mut builder = Request::builder().method("GET").uri(PAIRING_UPDATES_PATH);
        for (name, value) in protocol.stated() {
            if let Some(name) = name {
                builder = builder.header(name, value);
            }
        }
        let mut req = builder.body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(conn_info(peer_pin)));
        let mut service = router.clone();
        std::future::poll_fn(|cx| {
            <Router as tower_service::Service<Request<Body>>>::poll_ready(&mut service, cx)
        })
        .await
        .unwrap();
        <Router as tower_service::Service<Request<Body>>>::call(&mut service, req)
            .await
            .unwrap()
    }

    async fn next_line(stream: &mut PairingUpdateStream<Body>) -> PairingUpdate {
        tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("update line arrived in time")
            .expect("valid update line")
    }

    struct StubRelays(String);

    impl shaman_pairing::RelayWays for StubRelays {
        fn served_through(&self, relay: &str) -> Option<String> {
            (relay == self.0).then(|| self.0.clone())
        }

        fn chosen(&self, relay: &str) -> bool {
            relay == self.0
        }

        fn join(
            &self,
            _relay: String,
            _server: Fingerprint,
            _wanted: shaman_pairing::Wanted,
        ) -> shaman_pairing::RelayJoin {
            Box::pin(async { Err(std::io::Error::other("unused in unit test")) })
        }
    }

    async fn enroll_peer(
        serving: &ServingController,
        peer_pin: Fingerprint,
        name: &str,
        grant: PeerGrant,
        offer: Option<Uuid>,
        ways: Vec<Way>,
    ) {
        let issued = serving
            .issue_invite(IssueInviteRequest::offering(ways).granting(grant))
            .await
            .unwrap_or_else(|e| panic!("issue invite failed: {}", e.message));
        let parsed = parse_invite(&issued.invite)
            .unwrap_or_else(|e| panic!("parse invite failed: {}", e.message));
        serving
            .enroll(
                shaman_pairing::EnrollmentRequest {
                    protocol_version: serving.protocol.version,
                    phase: shaman_pairing::EnrollmentPhase::Commit,
                    hostname: Some(name.to_owned()),
                    offer,
                    network_sharing: None,
                    network_sharing_seq: None,
                    acked_serving_share: None,
                    offer_network_read: None,
                    offer_network_sharing: None,
                    network_sharing_reviewed: false,
                    retained_identity: false,
                },
                peer_pin,
                None,
                Some(parsed.token),
                false,
            )
            .unwrap_or_else(|e| panic!("enroll failed: {}", e.message));
    }

    #[tokio::test]
    async fn handler_enforces_auth_and_protocol_and_streams_complete_snapshots_on_every_change() {
        let dir = tempfile::tempdir().unwrap();
        let scanner = ScriptedScanner::ok(&["198.51.100.10"]);
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        )
        .with_direct_address_scanner(scanner.clone())
        .with_direct_address_refresh_interval(Duration::from_secs(60));

        serving.redeemer().reach_relays_through(Arc::new(StubRelays(
            "https://relay-init.example.com".to_owned(),
        )));
        serving.offer_relays(vec!["https://relay-init.example.com".to_owned()]);

        // Start serving with listener closed first (relay-only / closed state).
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: false,
                port: 0,
                bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                relays: vec!["https://relay-init.example.com".to_owned()],
                ..ServingSettings::default()
            })
            .await
            .unwrap();

        let peer_a = pin(b"peer-a");
        let peer_b = pin(b"peer-b");
        let unknown_peer = pin(b"unknown-peer");
        let offer_a = Uuid::new_v4();
        let offer_b = Uuid::new_v4();

        // Enroll Peer A as PAUSED (empty capabilities) and relay-only with its
        // own pair-back offer, and Peer B with a different pair-back offer.
        let paused = PeerGrant::new(Vec::<PeerCapability>::new(), PostureCeiling::Ask);
        let relay_only = vec![Way::Relay("https://relay-init.example.com".to_owned())];
        enroll_peer(
            &serving,
            peer_a,
            "peer-a",
            paused.clone(),
            Some(offer_a),
            relay_only.clone(),
        )
        .await;
        enroll_peer(
            &serving,
            peer_b,
            "peer-b",
            PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask),
            Some(offer_b),
            relay_only,
        )
        .await;

        let router = staged_router(&serving, MAX_PAIRING_UPDATE_LINE_BYTES);

        // 1. Unenrolled / unknown peer -> 401 Unauthorized.
        let unauth = open_updates(&router, Some(unknown_peer), PairingProtocol::CURRENT).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let no_pin = open_updates(&router, None, PairingProtocol::CURRENT).await;
        assert_eq!(no_pin.status(), StatusCode::UNAUTHORIZED);

        // 2. Behind peer -> 409 Conflict.
        let behind = open_updates(
            &router,
            Some(peer_a),
            PairingProtocol {
                version: PairingProtocol::CURRENT.floor.saturating_sub(1),
                floor: 1,
            },
        )
        .await;
        assert_eq!(behind.status(), StatusCode::CONFLICT);

        // 3. Paused & relay-only enrolled Peer A subscribes and gets an immediate
        // full snapshot with Closed direct state, its own offer ONLY, discovery
        // secret, paused grant, and empty transport support.
        let resp_a = open_updates(&router, Some(peer_a), PairingProtocol::CURRENT).await;
        assert_eq!(resp_a.status(), StatusCode::OK);
        assert_eq!(
            resp_a.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/x-ndjson"
        );
        let mut stream_a = PairingUpdateStream::new(resp_a.into_body());
        let first = next_line(&mut stream_a).await;
        assert_eq!(first.direct, DirectListenerOffer::Closed);
        assert_eq!(
            first.offer,
            Some(ToldOffer {
                id: offer_a,
                accepted: false
            }),
            "Peer A sees its own offer only, never Peer B's"
        );
        assert_ne!(
            first.offer.map(|o| o.id),
            Some(offer_b),
            "Peer A must never see Peer B's offer"
        );
        assert_eq!(first.grant.grant(), Some(paused.clone()));
        assert!(
            first.discovery_secret.is_some(),
            "paused enrolled peer still receives discovery secret"
        );
        assert!(first.transport_support.is_empty());
        let secret_v1 = first.discovery_secret.clone().unwrap();

        // 4. Open wildcard TCP listener on port 0 + configure a bare hostname
        // and an explicit-port hostname via ServingSettings -> Peer A receives
        // Open snapshot with actual bound port!
        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                relays: Vec::new(),
                hostnames: vec![
                    "Workstation.Example".to_owned(),
                    "Edge.Example:8443".to_owned(),
                ],
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        let bound_port = match serving.direct_addresses.snapshot() {
            DirectAddressSnapshot::Open { listener, .. } => listener.port(),
            other => panic!("expected Open snapshot, got {other:?}"),
        };
        let bound_udp_port = serving
            .udp_listener_state()
            .open_port()
            .expect("UDP listener opens alongside TCP");
        let open_upd = next_line(&mut stream_a).await;
        assert_eq!(
            open_upd.transport_support,
            TransportSupport::from_features([TransportFeature::DirectH3])
        );
        assert_eq!(
            open_upd.direct,
            DirectListenerOffer::Open {
                addresses: vec![DirectIpOffer {
                    ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)),
                    ports: DirectPorts::from_dual(bound_port, bound_udp_port.get()).unwrap(),
                }],
                hostnames: vec![
                    DirectHostnameOffer::new(
                        DirectHostname::parse_exact("Workstation.Example").unwrap(),
                        DirectPorts::from_dual(bound_port, bound_udp_port.get()).unwrap(),
                    ),
                    DirectHostnameOffer::new(
                        DirectHostname::parse_exact("Edge.Example").unwrap(),
                        DirectPorts::from_tcp(8443).unwrap(),
                    ),
                ],
            }
        );

        // 5. Authoritative empty scan withdraws automatic IPs while keeping
        // listener Open and configured hostnames intact!
        scanner.set_ok(&[]);
        serving.direct_addresses.refresh().await;
        let empty_upd = next_line(&mut stream_a).await;
        match &empty_upd.direct {
            DirectListenerOffer::Open {
                addresses,
                hostnames,
            } => {
                assert!(
                    addresses.is_empty(),
                    "authoritative empty withdraws automatic IPs"
                );
                assert_eq!(hostnames.len(), 2, "configured hostnames stay independent");
            }
            other => panic!("expected authoritative empty Open, got {other:?}"),
        }

        // 6. Relay reconciliation emits a full snapshot with updated relays.
        serving.offer_relays(vec![
            "https://relay-1.example.com".to_owned(),
            "https://relay-2.example.com".to_owned(),
        ]);
        let relay_upd = next_line(&mut stream_a).await;
        assert_eq!(
            relay_upd.relays,
            vec![
                "https://relay-1.example.com".to_owned(),
                "https://relay-2.example.com".to_owned(),
            ]
        );

        // 7. Independent transport support change emits a full snapshot without
        // touching the paused grant!
        let synth_support =
            TransportSupport::from_features([TransportFeature::SyntheticTestTransport]);
        serving.set_staged_transport_support(synth_support.clone());
        let transport_upd = next_line(&mut stream_a).await;
        assert_eq!(transport_upd.transport_support, synth_support);
        assert_eq!(transport_upd.grant.grant(), Some(paused.clone()));

        // 8. Equal-final grant edits (paused -> sessions:read -> paused coalesced
        // back to paused) MUST still emit a fresh snapshot because `grant_edits`
        // moved!
        let peer_a_id = peer_a.to_hex();
        serving
            .update_peer(
                &peer_a_id,
                &UpdatePeerRequest {
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    ..UpdatePeerRequest::default()
                },
            )
            .unwrap_or_else(|e| panic!("{}", e.message));
        serving
            .update_peer(
                &peer_a_id,
                &UpdatePeerRequest {
                    grant: paused.clone().into(),
                    ..UpdatePeerRequest::default()
                },
            )
            .unwrap_or_else(|e| panic!("{}", e.message));
        // Drain until we see the equal-final paused grant emitted after the edits.
        let mut saw_final_paused = false;
        for _ in 0..2 {
            let upd = next_line(&mut stream_a).await;
            if upd.grant.grant() == Some(paused.clone()) {
                saw_final_paused = true;
                break;
            }
        }
        assert!(
            saw_final_paused,
            "equal-final grant edit sequence must still emit a fresh snapshot"
        );

        // 9. Removing Peer B rotates the discovery secret: Peer B's stream ends
        // immediately without receiving the new secret, while Peer A receives
        // the rotated secret!
        let resp_b = open_updates(&router, Some(peer_b), PairingProtocol::CURRENT).await;
        assert_eq!(resp_b.status(), StatusCode::OK);
        let mut stream_b = PairingUpdateStream::new(resp_b.into_body());
        let b_first = next_line(&mut stream_b).await;
        assert_eq!(
            b_first.offer,
            Some(ToldOffer {
                id: offer_b,
                accepted: false
            }),
            "Peer B sees its own offer only"
        );

        serving
            .remove_peer(&peer_b.to_hex())
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Peer B's stream must terminate cleanly (Lost/EOF) without leaking secret_v2.
        let b_end = tokio::time::timeout(Duration::from_secs(2), stream_b.next())
            .await
            .expect("removed peer stream closes promptly");
        assert_eq!(b_end, Err(shaman_pairing::PairingUpdateStreamError::Lost));

        // Peer A receives the rotated discovery secret (may receive interim
        // suppression None first before Ready with secret_v2).
        let mut rotated_secret: Option<DiscoverySecret> = None;
        for _ in 0..3 {
            let upd = next_line(&mut stream_a).await;
            if let Some(secret) = upd.discovery_secret
                && secret != secret_v1
            {
                rotated_secret = Some(secret);
                break;
            }
        }
        assert!(
            rotated_secret.is_some(),
            "surviving Peer A receives rotated discovery secret after Peer B removal"
        );

        serving.shutdown().await;
    }

    #[tokio::test]
    async fn scan_errors_and_overflow_never_starve_hostnames_grants_relays_or_discovery() {
        let dir = tempfile::tempdir().unwrap();
        // Start with an initial OS scan error so the listener enters OpenUnavailable!
        let scanner = ScriptedScanner::err("simulated OS interface failure");
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        )
        .with_direct_address_scanner(scanner.clone())
        .with_direct_address_refresh_interval(Duration::from_secs(60));

        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();
        assert!(matches!(
            serving.direct_addresses.snapshot(),
            DirectAddressSnapshot::OpenUnavailable { .. }
        ));

        let peer_a = pin(b"peer-unavailable");
        enroll_peer(
            &serving,
            peer_a,
            "peer-a",
            PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask),
            None,
            vec![Way::Direct("192.0.2.1:7777".parse().unwrap())],
        )
        .await;

        let router = staged_router(&serving, MAX_PAIRING_UPDATE_LINE_BYTES);
        let resp = open_updates(&router, Some(peer_a), PairingProtocol::CURRENT).await;
        let mut stream = PairingUpdateStream::new(resp.into_body());

        // 1. Initial snapshot explicitly reports OpenUnavailable (NOT Closed and
        // NOT authoritative empty Open!).
        let initial = next_line(&mut stream).await;
        assert_eq!(
            initial.direct,
            DirectListenerOffer::OpenUnavailable {
                hostnames: Some(vec![]),
            }
        );

        // 2. While scan is STILL failing (OpenUnavailable), configured hostname,
        // relay, and grant updates all deliver immediately!
        serving
            .set_staged_configured_hostnames(vec![
                HostnameSpec::parse("StillWorks.Example:443").unwrap(),
            ])
            .unwrap();
        let host_upd = next_line(&mut stream).await;
        assert_eq!(
            host_upd.direct,
            DirectListenerOffer::OpenUnavailable {
                hostnames: Some(vec![DirectHostnameOffer::new(
                    DirectHostname::parse_exact("StillWorks.Example").unwrap(),
                    DirectPorts::from_tcp(443).unwrap(),
                )]),
            }
        );

        serving.offer_relays(vec!["https://relay.example.com".to_owned()]);
        let relay_upd = next_line(&mut stream).await;
        assert_eq!(
            relay_upd.relays,
            vec!["https://relay.example.com".to_owned()]
        );

        serving
            .update_peer(
                &peer_a.to_hex(),
                &UpdatePeerRequest {
                    grant: PeerGrant::new(
                        [
                            PeerCapability::SessionsRead,
                            PeerCapability::SessionsOperate,
                        ],
                        PostureCeiling::Ask,
                    )
                    .into(),
                    ..UpdatePeerRequest::default()
                },
            )
            .unwrap_or_else(|e| panic!("{}", e.message));
        let grant_upd = next_line(&mut stream).await;
        assert_eq!(
            grant_upd.grant.grant(),
            Some(PeerGrant::new(
                [
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate
                ],
                PostureCeiling::Ask,
            ))
        );

        // 3. >64 IP scan overflow (65 IPs): still OpenUnavailable, never
        // truncated, and subsequent relay/grant updates still flow!
        let ips_65: Vec<String> = (1..=65u8).map(|i| format!("198.51.100.{i}")).collect();
        let ip_refs: Vec<&str> = ips_65.iter().map(String::as_str).collect();
        scanner.set_ok(&ip_refs);
        serving.direct_addresses.refresh().await;
        assert!(matches!(
            serving.direct_addresses.snapshot(),
            DirectAddressSnapshot::OpenUnavailable { .. }
        ));

        serving.offer_relays(vec!["https://relay-overflow.example.com".to_owned()]);
        let after_overflow = next_line(&mut stream).await;
        assert_eq!(
            after_overflow.relays,
            vec!["https://relay-overflow.example.com".to_owned()]
        );
        assert!(matches!(
            after_overflow.direct,
            DirectListenerOffer::OpenUnavailable { .. }
        ));

        // 4. Now inject 64 valid IPs AND open a handler with a tight line_limit
        // smaller than the 64-IP JSON payload: producer degrades `direct` to
        // OpenUnavailable without truncating IPs and STILL delivers grant/relay!
        let ips_64: Vec<String> = (1..=MAX_DIRECT_ADDRESSES as u8)
            .map(|i| format!("198.51.100.{i}"))
            .collect();
        let ip_refs_64: Vec<&str> = ips_64.iter().map(String::as_str).collect();
        scanner.set_ok(&ip_refs_64);
        serving.direct_addresses.refresh().await;
        assert!(matches!(
            serving.direct_addresses.snapshot(),
            DirectAddressSnapshot::Open { ref addresses, .. } if addresses.len() == 64
        ));

        // 64 IPs in JSON is > 1,800 bytes, while OpenUnavailable + relay + grant
        // is ~350 bytes: setting line_limit = 512 proves non-truncating size
        // degradation delivers the update cleanly within budget!
        let tight_limit = 512;
        let tight_router = staged_router(&serving, tight_limit);
        let tight_resp = open_updates(&tight_router, Some(peer_a), PairingProtocol::CURRENT).await;
        let mut tight_stream = PairingUpdateStream::with_limit(tight_resp.into_body(), tight_limit);
        let degraded = tokio::time::timeout(Duration::from_secs(2), tight_stream.next())
            .await
            .expect("degraded snapshot arrived")
            .expect("degraded snapshot parses within tight limit");
        assert_eq!(
            degraded.direct,
            DirectListenerOffer::OpenUnavailable {
                hostnames: Some(vec![DirectHostnameOffer::new(
                    DirectHostname::parse_exact("StillWorks.Example").unwrap(),
                    DirectPorts::from_tcp(443).unwrap(),
                )]),
            },
            "line overflow degrades automatic IPs to OpenUnavailable without truncation and keeps hostnames + relays + grant"
        );
        assert_eq!(
            degraded.relays,
            vec!["https://relay-overflow.example.com".to_owned()]
        );
        assert_eq!(
            degraded.grant.grant(),
            Some(PeerGrant::new(
                [
                    PeerCapability::SessionsRead,
                    PeerCapability::SessionsOperate
                ],
                PostureCeiling::Ask,
            ))
        );

        // Verify a grant change STILL delivers under the tight line limit!
        serving
            .update_peer(
                &peer_a.to_hex(),
                &UpdatePeerRequest {
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    ..UpdatePeerRequest::default()
                },
            )
            .unwrap_or_else(|e| panic!("{}", e.message));
        let grant_under_overflow =
            tokio::time::timeout(Duration::from_secs(2), tight_stream.next())
                .await
                .expect("grant update arrived despite direct-size overflow")
                .expect("valid update");
        assert_eq!(
            grant_under_overflow.grant.grant(),
            Some(PeerGrant::new(
                [PeerCapability::SessionsRead],
                PostureCeiling::Ask
            ))
        );

        // Verify parse_pairing_update_line_with_limit enforces exact limit too.
        let oversized = vec![b' '; tight_limit + 1];
        assert!(parse_pairing_update_line_with_limit(&oversized, tight_limit).is_err());

        serving.shutdown().await;
    }

    #[tokio::test]
    async fn phase1_strips_explicit_udp_ports_deduplicates_and_initial_encode_failure_waits_without_spinning()
     {
        let dir = tempfile::tempdir().unwrap();
        let scanner = ScriptedScanner::ok(&["198.51.100.10"]);
        let serving = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        )
        .with_direct_address_scanner(scanner.clone())
        .with_direct_address_refresh_interval(Duration::from_secs(60));
        // Explicitly simulate Phase 1 TCP-only advertisement mode.
        serving.set_advertise_direct_quic(false);

        serving
            .adopt(ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                relays: Vec::new(),
                ..ServingSettings::default()
            })
            .await
            .unwrap();

        let peer_a = pin(b"peer-phase1-udp");
        enroll_peer(
            &serving,
            peer_a,
            "peer-a",
            PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask),
            None,
            vec![Way::Direct("192.0.2.1:7777".parse().unwrap())],
        )
        .await;

        // Stage two configured hostnames sharing TCP port 8443 with different
        // explicit UDP ports: Phase 1 MUST strip UDP and deduplicate to ONE
        // TCP-only hostname offer (no `udp` field emitted on the wire).
        let dual_a = HostnameSpec::parse("Dual.Example:8443")
            .unwrap()
            .with_explicit_udp(NonZeroU16::new(8443).unwrap())
            .unwrap();
        let dual_b = HostnameSpec::parse("dual.example:8443")
            .unwrap()
            .with_explicit_udp(NonZeroU16::new(9443).unwrap())
            .unwrap();
        serving
            .set_staged_configured_hostnames(vec![dual_a, dual_b])
            .unwrap();

        let snapshot = serving.staged_pairing_update(peer_a).unwrap();
        let DirectListenerOffer::Open {
            addresses,
            hostnames,
        } = &snapshot.direct
        else {
            panic!("expected Open snapshot");
        };
        assert_eq!(addresses.len(), 1);
        assert!(addresses[0].ports.udp.is_none());
        assert_eq!(
            hostnames.len(),
            1,
            "hostnames differing only by explicit UDP port must deduplicate after Phase 1 UDP strip"
        );
        assert_eq!(hostnames[0].ports.tcp.get(), 8443);
        assert!(
            hostnames[0].ports.udp.is_none(),
            "Phase 1 PairingUpdate must never emit a UDP port"
        );
        let serialized = serde_json::to_string(&snapshot).unwrap();
        assert!(
            !serialized.contains("\"udp\""),
            "serialized Phase 1 update must contain no udp field: {serialized}"
        );

        // Initial encode failure (relays overflow an absurdly tiny line limit)
        // must NOT spin-loop; once relays shrink back under the limit, the
        // stream emits cleanly on the next change!
        serving.offer_relays(vec![
            "https://relay-very-long-one.example.com".to_owned(),
            "https://relay-very-long-two.example.com".to_owned(),
            "https://relay-very-long-three.example.com".to_owned(),
            "https://relay-very-long-four.example.com".to_owned(),
        ]);
        let minimal_limit = serde_json::to_vec(&PairingUpdate {
            direct: DirectListenerOffer::OpenUnavailable { hostnames: None },
            relays: vec![],
            offer: None,
            grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: snapshot.discovery_secret.clone(),
            transport_support: TransportSupport::empty(),
            network_sharing: snapshot.network_sharing,
        })
        .unwrap()
        .len()
            + 16;
        let router = staged_router(&serving, minimal_limit);
        let resp = open_updates(&router, Some(peer_a), PairingProtocol::CURRENT).await;
        let mut stream = PairingUpdateStream::with_limit(resp.into_body(), minimal_limit);

        // Stream stays pending without spinning while oversized.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), stream.next())
                .await
                .is_err(),
            "initial encode failure must await the next state change instead of spinning"
        );

        // Shrinking relays below `minimal_limit` wakes the stream and delivers!
        serving.offer_relays(vec![]);
        let recovered = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("stream delivered once payload shrank under limit")
            .expect("valid update");
        assert!(recovered.relays.is_empty());

        serving.shutdown().await;
    }
}
