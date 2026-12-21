use super::*;
#[tokio::test]
async fn ipv6_shared_reflection_retries_another_source_without_rebinding() {
    let Ok(reflector) = tokio::net::UdpSocket::bind("[::1]:0").await else {
        return;
    };
    let relay = reflector.local_addr().unwrap();
    let socket = UdpSocket::bind("[::]:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let (_endpoint, routes) = PacketRoutes::websocket(None).unwrap();
    routes.attach_listener(socket).unwrap();
    // Model an unavailable default address without changing host networking.
    let default = "2001:db8::1".parse().unwrap();
    let local = std::net::Ipv6Addr::LOCALHOST;
    let other = "2001:db8::2".parse().unwrap();
    routes.set_test_sources(default, vec![local, other]);
    let mut leg = Negotiated {
        routes: Arc::downgrade(&routes.0),
        observation: Arc::default(),
        transport: None,
    };
    let wire = [1; 72];
    assert!(leg.bind_relay(relay, [1; 11]));
    assert!(!leg.send(relay, &wire));
    leg.retry_source();
    assert!(leg.send(relay, &wire));
    let mut buf = [0; 72];
    let (_, from) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        reflector.recv_from(&mut buf),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(from, SocketAddr::from((local, port)));
    // A translated public address is not a local source.
    leg.record_reflection("[2001:db8::ffff]:31220".parse().unwrap());
    // macOS may change its first choice without changing any address.
    routes.set_test_sources(other, vec![default, local]);
    assert!(leg.bind_relay(relay, [1; 11]));
    assert!(leg.send(relay, &wire), "reuse the validated local address");
    let old = leg;
    let mut leg = Negotiated {
        routes: Arc::downgrade(&routes.0),
        observation: Arc::default(),
        transport: None,
    };
    routes.set_test_sources(default, vec![local, other, "2001:db8::3".parse().unwrap()]);
    assert!(leg.bind_relay(relay, [2; 11]));
    assert!(
        !leg.send(relay, &[2; 72]),
        "new address set starts with the OS choice"
    );
    old.record_reflection("[2001:db8::ffff]:31220".parse().unwrap());
    assert!(
        old.send(relay, &wire),
        "another leg discovering a new privacy address must not kill a working source"
    );

    routes.set_test_sources(default, vec![]);
    assert!(leg.bind_relay(relay, [2; 11]));
    assert!(!old.send(relay, &wire), "a removed address must be fenced");
}

#[tokio::test]
async fn ipv6_shared_retries_return_to_default_and_rotate_through_longer_lists() {
    let Ok(socket) = UdpSocket::bind("[::]:0") else {
        return;
    };
    let reflector = UdpSocket::bind("[::1]:0").unwrap();
    let relay = reflector.local_addr().unwrap();
    let (_endpoint, routes) = PacketRoutes::websocket(None).unwrap();
    routes.attach_listener(socket).unwrap();
    let local = Ipv6Addr::LOCALHOST;
    let a = "2001:db8::1".parse().unwrap();
    let b = "2001:db8::2".parse().unwrap();
    let c = "2001:db8::3".parse().unwrap();
    let mut leg = Negotiated {
        routes: Arc::downgrade(&routes.0),
        observation: Arc::default(),
        transport: None,
    };
    let mut checks = |default, alternatives| {
        routes.set_test_sources(default, alternatives);
        assert!(leg.bind_relay(relay, [1; 11]));
        std::array::from_fn::<_, 3, _>(|i| {
            if i != 0 {
                leg.retry_source();
            }
            leg.send(relay, &[1; 72])
        })
    };
    assert_eq!(checks(local, vec![a]), [true, false, true]);
    assert_eq!(checks(a, vec![b, c, local]), [false; 3]);
    assert!(
        checks(a, vec![b, c, local]).contains(&true),
        "third alternative starved"
    );
}

#[tokio::test]
async fn ipv6_shared_server_claim_requires_the_verified_local_destination() {
    let Ok(reflector) = UdpSocket::bind("[::1]:0") else {
        return;
    };
    let relay = reflector.local_addr().unwrap();
    let open = || {
        let socket = UdpSocket::bind("[::]:0").unwrap();
        let local = SocketAddr::from((Ipv6Addr::LOCALHOST, socket.local_addr().unwrap().port()));
        let (endpoint, routes) = PacketRoutes::websocket(None).unwrap();
        routes.attach_listener(socket).unwrap();
        routes.set_test_sources(Ipv6Addr::LOCALHOST, vec![]);
        let observation = Arc::new(Observation::default());
        let mut leg = Negotiated {
            routes: Arc::downgrade(&routes.0),
            observation: observation.clone(),
            transport: None,
        };
        assert!(leg.bind_relay(relay, [1; 11]));
        leg.record_reflection(local);
        let mut probes = routes
            .0
            .listener
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .shared
            .as_ref()
            .unwrap()
            .probes(
                &observation,
                Fingerprint::from_bytes([1; 32]),
                Fingerprint::from_bytes([2; 32]),
            )
            .unwrap();
        assert!(
            probes.stage(
                observation
                    .reflections
                    .lock()
                    .unwrap()
                    .take_for(None)
                    .pop()
                    .unwrap(),
                Instant::now().into_std()
            )
        );
        (endpoint, routes, leg, local, dispatch(probes))
    };
    let (_client, calling, _left, remote, (mut client, mut replies)) = open();
    let (_server, serving, _right, local, (mut server, mut requests)) = open();
    let now = Instant::now().into_std();
    server.bind_responder(&serving).unwrap();
    let answer = server
        .accept(client.begin(now).unwrap(), now, || true)
        .unwrap();
    assert!(client.finish(answer, now).is_ok());
    server.tick(now).unwrap();
    client.tick(now).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            tokio::select! {
                Some(packet) = requests.recv() => { server.receive(&packet,now); }
                Some(packet) = replies.recv() => if client.candidate(&calling,&packet,now).is_some() { break; },
            }
        }
    }).await.unwrap();
    let registry = ServerRouteRegistry::default();
    let server = Mutex::new(server);
    registry.set_classifier(move |path| server.lock().unwrap().claim(path, now));
    for destination in [Some("2001:db8::2".parse().unwrap()), None] {
        assert_eq!(
            registry.classify(noq::FourTuple::new(remote, destination)),
            None
        );
    }
    assert_eq!(
        registry.classify(noq::FourTuple::new(remote, Some(local.ip()))),
        Some(RouteOwner::PunchedDirect)
    );
}
