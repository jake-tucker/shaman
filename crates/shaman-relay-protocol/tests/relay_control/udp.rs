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
