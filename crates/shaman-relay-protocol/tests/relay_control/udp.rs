use super::*;
const NOW: u64 = 2_099_999_400;

fn negotiate(endpoint: &mut Control, relay: &mut Control) {
    endpoint.stage_udp(true).unwrap();
    relay.stage_udp(true).unwrap();
    let formats = endpoint.formats();
    let offer = S::Offer {
        formats: formats.clone(),
    };
    endpoint.server(&offer).unwrap();
    relay.server(&offer).unwrap();
    let select = relay.selection(&formats);
    relay.relay(&select).unwrap();
    endpoint.relay(&select).unwrap();
}

fn rotate(routes: &UdpRoutes, endpoint: &mut Control, relay: &mut Control) {
    let frame = routes
        .issue(relay, 7, "udp.example", 443.try_into().unwrap(), NOW)
        .unwrap();
    endpoint
        .relay(&R::decode(&frame.encode().unwrap()).unwrap())
        .unwrap();
}

fn packet(sender: &mut Control, bytes: &[u8]) -> Vec<u8> {
    let queued = sender.queue_udp(bytes, NOW).unwrap();
    sender.send_udp(queued, NOW, <[u8]>::to_vec).unwrap()
}

#[test]
fn authenticated_packets_are_directional_and_accepted_only_once() {
    let [a, ..] = all_deterministic_signers([7; 32]);
    let (mut endpoint, mut relay, recovery) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    let data = [42; 1200];
    let wire = packet(&mut endpoint, &data);
    assert_eq!(wire.len(), 1232);
    assert!(routes.lookup(&wire).unwrap().association == recovery.association);
    assert!(UdpRoutes::default().lookup(&wire).is_none());
    assert!(endpoint.open_udp(&wire, NOW).is_none());
    for index in [0, 1, 11, 12, 15, 16, 1216, 1231] {
        let mut corrupt = wire.clone();
        corrupt[index] ^= 1;
        assert!(relay.open_udp(&corrupt, NOW).is_none());
    }
    assert_eq!(relay.open_udp(&wire, NOW).unwrap(), data);
    assert!(relay.open_udp(&wire, NOW).is_none());
    let reply = packet(&mut relay, &data);
    assert_ne!(wire, reply);
    assert_eq!(endpoint.open_udp(&reply, NOW).unwrap(), data);
}

#[test]
fn reordered_packets_and_concurrent_duplicates_share_one_authenticated_window() {
    use std::sync::{Barrier, Mutex};
    let [a, ..] = all_deterministic_signers([8; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    negotiate(&mut endpoint, &mut relay);
    rotate(&UdpRoutes::default(), &mut endpoint, &mut relay);
    let packets: Vec<_> = (1..=130).map(|n| packet(&mut endpoint, &[n])).collect();
    let mut forged = packets[0].clone();
    forged[12..16].copy_from_slice(&(1u32 << 24).to_be_bytes());
    assert!(relay.open_udp(&forged, NOW).is_none());
    assert_eq!(relay.open_udp(&packets[0], NOW).unwrap(), [1]);
    assert_eq!(relay.open_udp(&packets[129], NOW).unwrap(), [130]);
    assert!(relay.open_udp(&packets[1], NOW).is_none());
    assert_eq!(relay.open_udp(&packets[2], NOW).unwrap(), [3]);
    assert!(relay.open_udp(&packets[2], NOW).is_none());

    let lock = Mutex::new(relay);
    let ready = Barrier::new(8);
    std::thread::scope(|scope| {
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    ready.wait();
                    lock.lock().unwrap().open_udp(&packets[128], NOW)
                })
            })
            .collect();
        assert_eq!(
            tasks.into_iter().filter_map(|t| t.join().unwrap()).count(),
            1
        );
    });
}

#[test]
fn withdrawal_fences_queued_and_in_flight_work_on_just_one_leg() {
    let [a, ..] = all_deterministic_signers([9; 32]);
    let (mut caller, mut serving) = both_legs(&a);
    let routes = UdpRoutes::default();
    for (endpoint, relay, _) in [&mut caller, &mut serving] {
        negotiate(endpoint, relay);
        rotate(&routes, endpoint, relay);
    }
    for initiated_by_relay in [true, false] {
        let (endpoint, relay, _) = &mut caller;
        let (other, forward, _) = &mut serving;
        let up = packet(endpoint, b"old");
        let down = packet(relay, b"old");
        let queued: Vec<_> = (0..64)
            .map(|_| {
                (
                    endpoint.queue_udp(b"x", NOW).unwrap(),
                    relay.queue_udp(b"y", NOW).unwrap(),
                )
            })
            .collect();
        let survivor = other.queue_udp(b"survivor", NOW).unwrap();
        if initiated_by_relay {
            let frame = R::Withdraw { format: UDP_FORMAT };
            relay.relay(&frame).unwrap();
            assert!(relay.open_udp(&up, NOW).is_none());
            endpoint.relay(&frame).unwrap();
        } else {
            let frame = S::Withdraw { format: UDP_FORMAT };
            endpoint.server(&frame).unwrap();
            assert!(endpoint.open_udp(&down, NOW).is_none());
            relay.server(&frame).unwrap();
        }
        assert!(routes.lookup(&up).is_none());
        assert!(endpoint.permits_binary(1200) && relay.permits_binary(1200));
        assert!(endpoint.queue_udp(b"x", NOW).is_none());
        assert!(relay.queue_udp(b"y", NOW).is_none());
        let still_live = other.send_udp(survivor, NOW, <[u8]>::to_vec).unwrap();
        assert_eq!(forward.open_udp(&still_live, NOW).unwrap(), b"survivor");
        for (idx, (x, y)) in queued.into_iter().enumerate() {
            if idx == 32 {
                negotiate(endpoint, relay);
                rotate(&routes, endpoint, relay);
            }
            assert!(endpoint.send_udp(x, NOW, |_| panic!()).is_none());
            assert!(relay.send_udp(y, NOW, |_| panic!()).is_none());
            assert!(relay.open_udp(&up, NOW).is_none());
            assert!(endpoint.open_udp(&down, NOW).is_none());
            let wire = packet(forward, &[42; 1200]);
            assert_eq!(other.open_udp(&wire, NOW).unwrap(), [42; 1200]);
        }
        let wire = packet(endpoint, b"fresh");
        assert_eq!(relay.open_udp(&wire, NOW).unwrap(), b"fresh");
        std::mem::swap(&mut caller, &mut serving);
    }
}

#[test]
fn rekey_replaces_routes_and_expiry_cannot_be_undone_by_clock_rollback() {
    let [a, ..] = all_deterministic_signers([10; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    assert!(endpoint.queue_udp(&[], NOW).is_none());
    assert!(endpoint.queue_udp(&[0; 1201], NOW).is_none());
    let old = packet(&mut endpoint, b"x");
    let pending = relay.queue_udp(b"old", NOW).unwrap();
    assert!(endpoint.udp_rekey_due(NOW + 539).is_none());
    let serial = endpoint.udp_rekey_due(NOW + 540).unwrap();
    let request = S::Rekey { serial };
    endpoint.server(&request).unwrap();
    assert!(endpoint.udp_rekey_due(NOW + 541).is_none());
    relay.server(&request).unwrap();
    rotate(&routes, &mut endpoint, &mut relay);
    assert!(routes.lookup(&old).is_none());
    assert!(relay.send_udp(pending, NOW, |_| panic!()).is_none());
    assert!(relay.open_udp(&old, NOW).is_none());
    let fresh = packet(&mut endpoint, b"x");
    assert_ne!(old, fresh);
    assert!(relay.open_udp(&fresh, NOW + 599).is_some());
    let late = packet(&mut endpoint, b"late");
    assert!(relay.open_udp(&late, NOW + 600).is_none());
    assert!(routes.lookup(&late).is_none());
    assert!(relay.open_udp(&late, NOW).is_none());
    assert!(endpoint.queue_udp(b"x", NOW + 601).is_none());
    assert!(relay.permits_binary(1200));
}

#[test]
fn alternating_rekeys_fence_queued_packets_without_stalling_the_other_leg() {
    let [device, ..] = all_deterministic_signers([12; 32]);
    let (mut rotating, mut survivor) = both_legs(&device);
    let routes = UdpRoutes::default();
    for (endpoint, relay, _) in [&mut rotating, &mut survivor] {
        negotiate(endpoint, relay);
        rotate(&routes, endpoint, relay);
    }
    for generation in 0..100u8 {
        let (endpoint, relay, _) = &mut rotating;
        let (peer, forward, _) = &mut survivor;
        let stale = packet(endpoint, &[generation; 1200]);
        let backlog: Vec<_> = (0..64u8)
            .map(|seq| {
                let marker = [generation, seq];
                (
                    endpoint.queue_udp(&marker, NOW).unwrap(),
                    relay.queue_udp(&marker, NOW).unwrap(),
                    peer.queue_udp(&marker, NOW).unwrap(),
                )
            })
            .collect();
        rotate(&routes, endpoint, relay);
        assert!(routes.lookup(&stale).is_none());
        assert!(relay.open_udp(&stale, NOW).is_none());
        for (seq, (up, down, live)) in backlog.into_iter().enumerate() {
            assert!(endpoint.send_udp(up, NOW, |_| panic!()).is_none());
            assert!(relay.send_udp(down, NOW, |_| panic!()).is_none());
            let wire = peer.send_udp(live, NOW, <[u8]>::to_vec).unwrap();
            let marker = forward.open_udp(&wire, NOW).unwrap();
            assert_eq!(marker, [generation, seq as u8]);
            let delivered = packet(relay, &marker);
            assert_eq!(endpoint.open_udp(&delivered, NOW).unwrap(), marker);
        }
        std::mem::swap(&mut rotating, &mut survivor);
    }
}

#[test]
fn failed_opens_retire_the_grant_at_the_budget() {
    let [a, ..] = all_deterministic_signers([10; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    let good = packet(&mut endpoint, b"x");
    let mut corrupt = good.clone();
    corrupt[16] ^= 1;
    for failure in 1..=4096 {
        assert!(relay.open_udp(&corrupt, NOW).is_none());
        if failure < 4096 {
            assert_eq!(relay.udp_rekey_due(NOW).is_some(), failure >= 2048);
            assert!(routes.lookup(&good).is_some());
        }
    }
    assert!(routes.lookup(&good).is_none());
    assert_eq!(relay.udp_rekey_due(NOW).unwrap().get(), 1);
    assert!(relay.open_udp(&good, NOW).is_none());
    assert!(relay.queue_udp(b"x", NOW).is_none());
    assert!(relay.permits_binary(1));
}

#[test]
fn recovery_and_restart_start_without_udp_authority() {
    use std::time::{Duration, Instant};
    let [a, ..] = all_deterministic_signers([11; 32]);
    let (mut endpoint, mut relay, recovery) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    let stale = packet(&mut endpoint, b"old");
    let pending = relay.queue_udp(b"old", NOW).unwrap();
    let now = Instant::now();
    relay.lost(now + Duration::from_millis(10)).unwrap();
    assert!(routes.lookup(&stale).is_none());
    let (mut fresh, mut replacement) = open(&a, true, true);
    for c in [&mut fresh, &mut replacement] {
        c.server(&S::PacketRecover { recovery }).unwrap();
    }
    let reply = relay.replace(&mut replacement, now).unwrap();
    for c in [&mut fresh, &mut replacement] {
        c.relay(&reply).unwrap();
        assert_eq!(c.selected(), None);
        assert!(c.permits_binary(1));
        assert!(c.queue_udp(b"x", NOW).is_none());
    }
    negotiate(&mut fresh, &mut replacement);
    rotate(&routes, &mut fresh, &mut replacement);
    assert!(replacement.send_udp(pending, NOW, |_| panic!()).is_none());
    assert!(replacement.open_udp(&stale, NOW).is_none());
    let current = packet(&mut fresh, b"new");
    assert_eq!(routes.lookup(&current).unwrap().generation.get(), 2);
    assert_eq!(replacement.open_udp(&current, NOW).unwrap(), b"new");
    drop(replacement);
    assert!(routes.lookup(&current).is_none());
    let (mut restarted, mut owner, _) = joined(&a);
    negotiate(&mut restarted, &mut owner);
    rotate(&UdpRoutes::default(), &mut restarted, &mut owner);
    assert!(owner.open_udp(&current, NOW).is_none());
}

#[test]
fn each_leg_carries_a_full_datagram_both_ways_over_loopback() {
    use std::{
        net::{Ipv4Addr, UdpSocket},
        time::Duration,
    };
    let [a, ..] = all_deterministic_signers([12; 32]);
    let (caller, serving) = both_legs(&a);
    let routes = UdpRoutes::default();
    let bind = || {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        socket
    };
    let listener = bind();
    for (mut endpoint, mut relay, owner) in [caller, serving] {
        let client = bind();
        negotiate(&mut endpoint, &mut relay);
        let credentials = routes
            .issue(
                &mut relay,
                7,
                "127.0.0.1",
                listener.local_addr().unwrap().port().try_into().unwrap(),
                NOW,
            )
            .unwrap();
        endpoint.relay(&credentials).unwrap();
        let queued = endpoint.queue_udp(&[42; 1200], NOW).unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(
            endpoint
                .send_udp(queued, NOW, |bytes| client.send_to(bytes, addr))
                .unwrap()
                .unwrap(),
            1232
        );
        let mut buf = [0; 1233];
        let (len, origin) = listener.recv_from(&mut buf).unwrap();
        assert_eq!(len, 1232);
        let target = routes.lookup(&buf[..len]).unwrap();
        assert!(target.leg == owner.leg && target.association == owner.association);
        let payload = relay.open_udp(&buf[..len], NOW).unwrap();
        let reply = relay.queue_udp(&payload, NOW).unwrap();
        assert_eq!(
            relay
                .send_udp(reply, NOW, |bytes| listener.send_to(bytes, origin))
                .unwrap()
                .unwrap(),
            1232
        );
        let n = client.recv(&mut buf).unwrap();
        assert_eq!(n, 1232);
        assert_eq!(endpoint.open_udp(&buf[..n], NOW).unwrap(), [42; 1200]);
    }
}

#[test]
fn crossed_rotation_cannot_reactivate_a_withdrawn_format() {
    let [a, ..] = all_deterministic_signers([13; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    let routes = UdpRoutes::default();
    relay.stage_udp(true).unwrap();
    let unknown = Formats::try_from(vec![255]).unwrap();
    relay
        .server(&S::Offer {
            formats: unknown.clone(),
        })
        .unwrap();
    relay.relay(&relay.selection(&unknown)).unwrap();
    assert_eq!(relay.selected(), None);
    assert!(
        routes
            .issue(&mut relay, 7, "udp.example", 443.try_into().unwrap(), NOW)
            .is_err()
    );
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    let crossed = routes
        .issue(&mut relay, 7, "udp.example", 443.try_into().unwrap(), NOW)
        .unwrap();
    let wire = packet(&mut relay, b"late");
    let withdrawal = S::Withdraw { format: UDP_FORMAT };
    endpoint.server(&withdrawal).unwrap();
    assert_eq!(endpoint.relay(&crossed), Ok(Disposition::Ignore));
    assert!(endpoint.open_udp(&wire, NOW).is_none());
    relay.server(&withdrawal).unwrap();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    assert!(endpoint.open_udp(&wire, NOW).is_none());
    assert_eq!(
        endpoint
            .open_udp(&packet(&mut relay, b"fresh"), NOW)
            .unwrap(),
        b"fresh"
    );
}

#[test]
fn echo_only_reports_the_proven_source_to_the_requesting_leg() {
    let [a, ..] = all_deterministic_signers([11; 32]);
    for (source, server) in [
        ("192.0.2.1:4040", "192.0.2.2:443"),
        ("[2001:db8::1]:4040", "[2001:db8::2]:443"),
    ] {
        let source = source.parse().unwrap();
        let server = server.parse().unwrap();
        let (mut endpoint, mut relay, _) = joined(&a);
        let routes = UdpRoutes::default();
        negotiate(&mut endpoint, &mut relay);
        rotate(&routes, &mut endpoint, &mut relay);
        let mut wire = vec![];
        endpoint
            .begin_echo(server, 1, NOW, |w| wire = w.to_vec())
            .unwrap();
        let target = routes.lookup(&wire).unwrap();
        assert!(relay.owns_udp(target));
        assert!(!relay.owns_udp(UdpTarget {
            account: 8,
            ..target
        }));
        assert!(!relay.owns_udp(UdpTarget {
            generation: 2.try_into().unwrap(),
            ..target
        }));
        assert!(!relay.owns_udp(UdpTarget {
            leg: Leg::Serving,
            ..target
        }));
        let mut challenge = vec![];
        relay
            .relay_echo(source, &wire, NOW, |w| challenge = w.to_vec())
            .unwrap();
        assert!(challenge.len() <= wire.len());
        assert!(relay.validated_source(NOW).is_none());
        assert!(relay.relay_echo(source, &wire, NOW, |_| panic!()).is_none());
        let mut proof = vec![];
        assert_eq!(
            endpoint.receive_echo(server, 1, &challenge, NOW, |w| proof = w.to_vec()),
            None
        );
        let mut answer = vec![];
        relay
            .relay_echo(source, &proof, NOW, |w| answer = w.to_vec())
            .unwrap();
        assert!(answer.len() <= proof.len());
        assert_eq!(relay.validated_source(NOW), Some(source));
        assert_eq!(
            endpoint.receive_echo(server, 1, &answer, NOW, |_| panic!()),
            Some(source)
        );
        assert_eq!(
            endpoint.receive_echo(server, 1, &answer, NOW, |_| panic!()),
            None
        );
    }
}

#[test]
fn changes_cannot_rebind_by_replay_or_delayed_proof() {
    let [a, ..] = all_deterministic_signers([12; 32]);
    let ((mut endpoint, mut relay, _), (mut other, mut wrong, _)) = both_legs(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    negotiate(&mut other, &mut wrong);
    rotate(&routes, &mut endpoint, &mut relay);
    rotate(&routes, &mut other, &mut wrong);
    let old = "192.0.2.1:5000".parse().unwrap();
    let new = "192.0.2.1:5001".parse().unwrap();
    let server = "192.0.2.2:443".parse().unwrap();
    assert!(endpoint.begin_echo(old, 1, NOW, |_| panic!()).is_none());
    for (offset, source, proof_from, delay, expected) in [
        (0, old, old, 0, old),
        (1, new, old, 0, old),
        (2, new, new, 5, old),
        (8, new, new, 4, new),
    ] {
        let now = NOW + offset;
        let request = endpoint.begin_echo(server, 1, now, <[u8]>::to_vec).unwrap();
        assert!(
            wrong
                .relay_echo(source, &request, now, |_| panic!())
                .is_none()
        );
        assert!(relay.open_udp(&request, now).is_none());
        let challenge = relay
            .relay_echo(source, &request, now, <[u8]>::to_vec)
            .unwrap();
        assert!(
            endpoint
                .receive_echo(server, 2, &challenge, now, |_| panic!())
                .is_none()
        );
        assert!(
            endpoint
                .receive_echo(old, 1, &challenge, now, |_| panic!())
                .is_none()
        );
        let mut proof = vec![];
        endpoint.receive_echo(server, 1, &challenge, now, |w| proof = w.to_vec());
        let reply = relay.relay_echo(proof_from, &proof, now + delay, <[u8]>::to_vec);
        assert_eq!(reply.is_some(), source == expected);
        assert_eq!(relay.validated_source(now + delay), Some(expected));
        let other_addr = if expected == old { new } else { old };
        let data = packet(&mut endpoint, b"quic");
        assert!(
            relay
                .open_validated_udp(other_addr, &data, now + delay)
                .is_none()
        );
        assert_eq!(
            relay
                .open_validated_udp(expected, &data, now + delay)
                .unwrap(),
            b"quic"
        );
        assert!(
            relay
                .relay_echo(source, &proof, now + delay, |_| panic!())
                .is_none()
        );
    }
    assert_eq!(relay.validated_source(NOW + 600), None);
}

#[test]
fn malformed_and_excess_echoes_do_not_elicit_replies() {
    let [a, ..] = all_deterministic_signers([13; 32]);
    let (mut endpoint, mut relay, _) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    let server = "192.0.2.2:443".parse().unwrap();
    let source = "192.0.2.1:5050".parse().unwrap();
    for n in 0..9 {
        let request = endpoint
            .begin_echo(server, 1, NOW + n, <[u8]>::to_vec)
            .unwrap();
        assert_eq!(request.len(), 72);
        assert!(routes.lookup(&request[..71]).is_none());
        let mut forged = request.clone();
        forged[0] = 0x13;
        assert!(
            relay
                .relay_echo(source, &forged, NOW, |_| panic!())
                .is_none()
        );
        assert_eq!(
            relay.relay_echo(source, &request, NOW, |w| w.len()),
            (n < 8).then_some(72)
        );
    }
    let request = endpoint
        .begin_echo(server, 1, NOW + 9, <[u8]>::to_vec)
        .unwrap();
    assert!(
        relay
            .relay_echo(source, &request, NOW + 1, |_| ())
            .is_some()
    );
    rotate(&routes, &mut endpoint, &mut relay);
    assert!(routes.lookup(&request).is_none());
    assert!(
        relay
            .relay_echo(source, &request, NOW + 1, |_| panic!())
            .is_none()
    );
}

#[test]
fn full_size_path_requires_both_directions_and_expires_on_silence() {
    let [a, ..] = all_deterministic_signers([21; 32]);
    let source = "192.0.2.1:4040".parse().unwrap();
    let server = "192.0.2.2:443".parse().unwrap();
    let (mut endpoint, mut relay, _) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);
    let request = endpoint
        .begin_size_check(server, 1, NOW, <[u8]>::to_vec)
        .unwrap();
    assert_eq!(request.len(), 1232);
    assert!(
        relay
            .relay_echo(source, &request[..1231], NOW, |_| panic!())
            .is_none()
    );
    let challenge = relay
        .relay_echo(source, &request, NOW, <[u8]>::to_vec)
        .unwrap();
    assert_eq!(challenge.len(), 1232);
    endpoint.receive_echo(server, 1, &challenge[..1231], NOW, |_| panic!());
    assert_eq!(relay.data_path(NOW), None);
    assert_eq!(endpoint.data_path(NOW), None);
    let mut proof = vec![];
    endpoint.receive_echo(server, 1, &challenge, NOW, |w| proof = w.to_vec());
    assert_eq!(proof.len(), 1232);
    let reply = relay
        .relay_echo(source, &proof, NOW, <[u8]>::to_vec)
        .unwrap();
    assert_eq!(reply.len(), 1232);
    assert_eq!(endpoint.data_path(NOW), None);
    endpoint.receive_echo(server, 1, &reply, NOW, |_| panic!());
    assert_eq!(endpoint.data_path(NOW), Some(server));
    assert_eq!(relay.data_path(NOW), Some(source));
    assert_eq!(relay.data_path(NOW + 4), Some(source));
    assert_eq!(endpoint.data_path(NOW + 4), Some(server));
    assert!(routes.issued_to(&relay));
    assert!(!UdpRoutes::default().issued_to(&relay));
    endpoint.begin_echo(server, 2, NOW + 4, |_| ()).unwrap();
    assert_eq!(endpoint.data_path(NOW + 4), None);
    assert_eq!(relay.data_path(NOW + 5), None);
    assert_eq!(endpoint.data_path(NOW + 5), None);
}

#[test]
fn reflect_echo_observes_secondary_family_without_disturbing_active_data_path() {
    let [a, ..] = all_deterministic_signers([22; 32]);
    let v6_server = "[2001:db8::1]:443".parse().unwrap();
    let v6_source = "[2001:db8::2]:7777".parse().unwrap();
    let v4_server = "198.51.100.1:443".parse().unwrap();
    let v4_source = "203.0.113.5:7777".parse().unwrap();
    let (mut endpoint, mut relay, _) = joined(&a);
    let routes = UdpRoutes::default();
    negotiate(&mut endpoint, &mut relay);
    rotate(&routes, &mut endpoint, &mut relay);

    // Establish an active IPv6 UDP data path.
    let request = endpoint
        .begin_size_check(v6_server, 1, NOW, <[u8]>::to_vec)
        .unwrap();
    let challenge = relay
        .relay_echo(v6_source, &request, NOW, <[u8]>::to_vec)
        .unwrap();
    let mut proof = vec![];
    endpoint.receive_echo(v6_server, 1, &challenge, NOW, |w| proof = w.to_vec());
    let reply = relay
        .relay_echo(v6_source, &proof, NOW, <[u8]>::to_vec)
        .unwrap();
    assert_eq!(
        endpoint.receive_echo(v6_server, 1, &reply, NOW, |_| panic!()),
        Some(v6_source)
    );
    assert_eq!(endpoint.data_path(NOW), Some(v6_server));
    assert_eq!(relay.data_path(NOW), Some(v6_source));

    // Run a reflection-only echo on IPv4 while IPv6 remains the active data path.
    let reflect_req = endpoint
        .begin_reflect_echo(v4_server, 1, NOW, <[u8]>::to_vec)
        .unwrap();
    let reflect_chal = relay
        .relay_echo(v4_source, &reflect_req, NOW, <[u8]>::to_vec)
        .unwrap();
    let mut reflect_proof = vec![];
    assert_eq!(
        endpoint.receive_echo(v4_server, 1, &reflect_chal, NOW, |w| {
            reflect_proof = w.to_vec()
        }),
        None
    );
    let reflect_obs = relay
        .relay_echo(v4_source, &reflect_proof, NOW, <[u8]>::to_vec)
        .unwrap();
    assert_eq!(
        endpoint.receive_echo(v4_server, 1, &reflect_obs, NOW, |_| panic!()),
        Some(v4_source)
    );

    // Primary IPv6 data path is untouched on both endpoint and relay.
    assert_eq!(endpoint.data_path(NOW), Some(v6_server));
    assert_eq!(relay.data_path(NOW), Some(v6_source));
    let pending = endpoint.queue_udp(b"hello", NOW).unwrap();
    let datagram = endpoint.send_udp(pending, NOW, <[u8]>::to_vec).unwrap();
    assert_eq!(
        relay.open_validated_udp(v6_source, &datagram, NOW),
        Some(b"hello".to_vec())
    );
}
