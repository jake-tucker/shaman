use super::*;

fn owner() -> Recovery {
    Recovery {
        leg: Leg::Caller,
        association: Token([2; 32]),
        generation: 3.try_into().unwrap(),
        credential: Token([9; 32]),
    }
}

fn grant() -> Credentials {
    Credentials {
        format: UDP_FORMAT,
        serial: 4.try_into().unwrap(),
        route: Token([5; 11]),
        host: "udp.example".into(),
        port: 443.try_into().unwrap(),
        expires_unix_seconds: 2100000000.try_into().unwrap(),
        to_relay: Token([6; 32]),
        to_endpoint: Token([7; 32]),
    }
}

fn binding(owner: &Recovery) -> Binding<'_> {
    Binding {
        address: "https://relay.example",
        identity: Fingerprint::from_bytes([1; 32]),
        owner,
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}

#[test]
fn independent_grant_and_envelope_vectors() {
    let owner = owner();
    let binding = binding(&owner);
    let mut grant = grant();
    binding.bind_seeds(&mut grant, 7, Fingerprint::from_bytes([8; 32]));
    let [up, down] = binding.ciphers(&grant);
    for (seed, cipher, line) in [(grant.to_relay, up, 0), (grant.to_endpoint, down, 1)] {
        let wire = cipher.seal(envelope::DATA, grant.route.0, 1, b"hello");
        assert_eq!(
            format!("{} {}", hex(&seed.0), hex(&wire)),
            include_str!("../../../../tests/fixtures/udp.txt")
                .lines()
                .nth(line)
                .unwrap()
        );
    }
}

#[test]
fn changing_either_private_or_shared_binding_breaks_authentication() {
    let original = owner();
    let mut issued = grant();
    let peer = Fingerprint::from_bytes([8; 32]);
    binding(&original).bind_seeds(&mut issued, 7, peer);
    let wire =
        binding(&original).ciphers(&issued)[0].seal(envelope::DATA, issued.route.0, 1, b"hello");
    for change in 0..12 {
        let mut owner = original;
        match change {
            0 => owner.generation = NonZeroU64::MIN,
            1 => owner.association = Token([0; 32]),
            2 => owner.leg = Leg::Serving,
            _ => (),
        }
        let mut b = binding(&owner);
        let mut changed = grant();
        match change {
            3 => b.address = "https://other.example",
            4 => b.identity = peer,
            5 => changed.serial = NonZeroU64::MIN,
            6 => changed.host = "other.example".into(),
            7 => changed.port = NonZeroU16::MIN,
            8 => changed.expires_unix_seconds = NonZeroU64::MIN,
            9 => changed.route = Token([9; 11]),
            _ => (),
        }
        if change == 10 {
            b.bind_seeds(&mut changed, 8, peer);
        } else if change == 11 {
            b.bind_seeds(&mut changed, 7, Fingerprint::from_bytes([9; 32]));
        } else {
            changed.to_relay = issued.to_relay;
        }
        assert!(b.ciphers(&changed)[0].open(&wire, 1).is_none());
    }
}

#[test]
fn a_collision_cannot_replace_another_accounts_route() {
    let routes = UdpRoutes::default();
    let target = UdpTarget {
        account: 7,
        association: owner().association,
        leg: Leg::Caller,
        generation: owner().generation,
    };
    let other = UdpTarget {
        account: 8,
        ..target
    };
    let first = routes.reserve(target, || Ok([1; 11])).unwrap();
    assert!(routes.reserve(other, || Ok([1; 11])).is_err());
    let mut draw = 0;
    let second = routes
        .reserve(other, || {
            draw += 1;
            Ok([draw; 11])
        })
        .unwrap();
    let wire =
        binding(&owner()).ciphers(&grant())[0].seal(envelope::DATA, first.route, 1, b"hello");
    assert_eq!(routes.lookup(&wire).unwrap().account, 7);
    assert_eq!(second.route, [2; 11]);
    drop(first);
    assert!(routes.lookup(&wire).is_none());
}

fn initial_grant() -> Credentials {
    Credentials {
        serial: NonZeroU64::MIN,
        ..grant()
    }
}

fn endpoint_with_credentials() -> Control {
    let mut c = Control::new(
        binding(&owner()).identity,
        true,
        "https://relay.example",
        Side::Server,
    );
    c.phase = Joined(owner(), Box::default());
    c.stage_udp(true).unwrap();
    c.server(&S::Offer {
        formats: c.formats(),
    })
    .unwrap();
    c.relay(&c.selection(&c.formats())).unwrap();
    c.relay(&R::Credentials {
        grant: initial_grant(),
    })
    .unwrap();
    c
}

#[test]
fn mapped_ipv6_observation_returns_a_canonical_ipv4_address() {
    let mut endpoint = endpoint_with_credentials();
    let grant = initial_grant();
    let relay = "192.0.2.2:443".parse().unwrap();
    let [up, down] = binding(&owner()).ciphers(&grant);
    let request = endpoint.begin_echo(relay, 1, 1, <[u8]>::to_vec).unwrap();
    let mut body = up.open(&request, 1).unwrap();
    body[16..32].fill(1);
    let challenge = down.seal(0x12, grant.route.0, 1, &body);
    let mut answered = false;
    endpoint.receive_echo(relay, 1, &challenge, 1, |_| answered = true);
    assert!(answered);
    body[16] = 6;
    body[17..19].copy_from_slice(&4040u16.to_be_bytes());
    body[19..35].copy_from_slice(
        &"::ffff:192.0.2.1"
            .parse::<std::net::Ipv6Addr>()
            .unwrap()
            .octets(),
    );
    let answer = down.seal(0x14, grant.route.0, 2, &body);
    assert_eq!(
        endpoint.receive_echo(relay, 1, &answer, 1, |_| panic!()),
        Some("192.0.2.1:4040".parse().unwrap())
    );
}

#[test]
fn final_sequence_retires_both_keys_without_wrapping() {
    let mut c = endpoint_with_credentials();
    c.active().unwrap().live(1).unwrap().sent = PACKET_LIMIT - 1;
    assert_eq!(c.udp_rekey_due(1), Some(NonZeroU64::MIN));
    let last = c.queue_udp(b"x", 1).unwrap();
    let extra = c.queue_udp(b"x", 1).unwrap();
    let wire = c.send_udp(last, 1, <[u8]>::to_vec).unwrap();
    assert_eq!(header(&wire).unwrap().1, 1 << 24);
    assert!(c.send_udp(extra, 1, |_| panic!()).is_none());
    assert!(c.queue_udp(b"x", 1).is_none());
    assert!(c.permits_binary(1200));
}
