//! Authenticated reflection and an ordinary QUIC stream share one bound port.
mod common;
use common::{AllowAll, loopback_v4};
use shaman_identity::{IdentityKind, IdentitySigner, SignContext, testing::deterministic_signer};
use shaman_pairing::SERVING_IDENTITY_NAME;
use shaman_quic::{
    QuicCipherSuitePolicy, QuicPinnedClient, QuicTlsServerConfig, packet::shared::SharedSockets,
};
use shaman_relay_protocol::v3::{
    Account, Challenge, Control, Opening, RelayMessage as R, ServerMessage as S, UdpRoutes,
};
use std::{sync::Arc, time::Duration};
use tokio::net::UdpSocket;

const NOW: u64 = 2_099_999_400;

async fn proven(signer: &IdentitySigner) -> (Control, Control) {
    const ADDRESS: &str = "https://relay.example";
    let (opening, hello) = Opening::start(signer, ADDRESS, true);
    let (issued, challenge) =
        Challenge::issue(ADDRESS, Some(&signer.fingerprint().to_hex()), &hello, true).unwrap();
    let (pending, proof) = opening
        .answer(&challenge, &SignContext::local())
        .await
        .unwrap();
    let (relay, reply) = issued.verify(&proof).unwrap().proven(Some(Account {
        provider: "test".into(),
        username: "fixture".into(),
    }));
    (pending.finish(&reply).unwrap(), relay)
}

async fn joined(client: &IdentitySigner, server: &IdentitySigner, port: u16) -> (Control, Control) {
    let (mut endpoint, mut relay) = proven(client).await;
    let (_, mut wait) = proven(server).await;
    wait.server(&S::PacketWait).unwrap();
    wait.relay(&R::PacketWaiting).unwrap();
    let join = S::PacketJoin {
        server: server.fingerprint(),
    };
    endpoint.server(&join).unwrap();
    relay.server(&join).unwrap();
    let R::PacketReach { join } = relay.reach(&wait).unwrap() else {
        panic!()
    };
    let (_, mut accept) = proven(server).await;
    accept.server(&S::PacketAccept { join }).unwrap();
    let (joined, _) = relay.accept(&mut accept).unwrap();
    for side in [&mut endpoint, &mut relay] {
        side.relay(&joined).unwrap();
        side.stage_udp(true).unwrap();
    }
    let formats = endpoint.formats();
    let offer = S::Offer {
        formats: formats.clone(),
    };
    endpoint.server(&offer).unwrap();
    relay.server(&offer).unwrap();
    let selection = relay.selection(&formats);
    relay.relay(&selection).unwrap();
    endpoint.relay(&selection).unwrap();
    let grant = UdpRoutes::default()
        .issue(&mut relay, 7, "udp.example", port.try_into().unwrap(), NOW)
        .unwrap();
    endpoint.relay(&grant).unwrap();
    (endpoint, relay)
}

#[tokio::test]
async fn echo_and_quic_share_the_port_and_denied_attempts_spend_nothing() {
    tokio::time::timeout(Duration::from_secs(5), exercise())
        .await
        .unwrap();
}

async fn exercise() {
    let client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [3; 32]);
    let server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [4; 32]);
    let reflector = UdpSocket::bind(loopback_v4()).await.unwrap();
    let addr = reflector.local_addr().unwrap();
    let (mut control, mut relay) = joined(&client, &server, addr.port()).await;

    let policy = QuicCipherSuitePolicy::Standard;
    let tls = QuicTlsServerConfig::new(&server, Arc::new(AllowAll), policy).unwrap();
    let peer = noq::Endpoint::server(tls.into_noq_server_config(), loopback_v4()).unwrap();
    let (config, _) = QuicPinnedClient::new(server.fingerprint(), &client, None, policy)
        .unwrap()
        .for_attempt()
        .unwrap()
        .into_noq_client_config();
    let socket = std::net::UdpSocket::bind(loopback_v4()).unwrap();
    let local = socket.local_addr().unwrap();
    let mut sockets = SharedSockets::default();
    let (endpoint, _, mut port) = sockets
        .open(socket, None, None, |_, addr| addr.ip().is_loopback())
        .unwrap();
    let connecting = endpoint
        .connect_with(config, peer.local_addr().unwrap(), SERVING_IDENTITY_NAME)
        .unwrap();
    let (outgoing, incoming) = tokio::join!(connecting, async {
        let initial = peer.accept().await.unwrap();
        assert_eq!(initial.remote_address(), local);
        initial.await.unwrap()
    });
    let outgoing = outgoing.unwrap();

    assert_eq!(
        port.begin_echo(&mut control, addr, NOW).unwrap().unwrap(),
        72
    );
    // Both destinations match the credential port. Neither a route
    // denial nor a retired socket may replace the live attempt.
    let denied = std::net::SocketAddr::new("192.0.2.1".parse().unwrap(), addr.port());
    let mut stale = SharedSockets::default();
    let (_old, _, invalid) = stale
        .open(
            std::net::UdpSocket::bind(loopback_v4()).unwrap(),
            None,
            None,
            |_, _| true,
        )
        .unwrap();
    stale.invalidate();
    for _ in 0..8 {
        for (socket, destination) in [(&port, denied), (&invalid, addr)] {
            assert_eq!(
                socket
                    .begin_echo(&mut control, destination, NOW)
                    .unwrap()
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
    }

    let mut buf = [0; 128];
    for seq in 1..=2u32 {
        let (len, source) = reflector.recv_from(&mut buf).await.unwrap();
        assert_eq!(source, local);
        assert_eq!(buf[12..16], seq.to_be_bytes());
        let reply = relay
            .relay_echo(source, &buf[..len], NOW, <[u8]>::to_vec)
            .unwrap();
        reflector.send_to(&reply, source).await.unwrap();
        let packet = port.recv().await.unwrap();
        let observed = port.receive_echo(&mut control, &packet, NOW);
        assert_eq!(observed, (seq == 2).then_some(local));
    }
    // The first request spent exactly one of this second's eight slots.
    for _ in 0..7 {
        port.begin_echo(&mut control, addr, NOW).unwrap().unwrap();
    }
    assert!(port.begin_echo(&mut control, addr, NOW).is_none());
    let mut stream = outgoing.open_uni().await.unwrap();
    stream.write_all(b"still connected").await.unwrap();
    stream.finish().unwrap();
    let mut read = incoming.accept_uni().await.unwrap();
    assert_eq!(read.read_to_end(32).await.unwrap(), b"still connected");
}

#[tokio::test]
async fn only_a_completed_reflection_can_stage_the_port_on_the_same_network() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let client = deterministic_signer(IdentityKind::SoftwareMlDsa87, [5; 32]);
        let server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [6; 32]);
        let reflector = UdpSocket::bind(loopback_v4()).await.unwrap();
        let addr = reflector.local_addr().unwrap();
        let (mut control, mut relay) = joined(&client, &server, addr.port()).await;
        let socket = std::net::UdpSocket::bind(loopback_v4()).unwrap();
        let local = socket.local_addr().unwrap();
        let mut sockets = SharedSockets::default();
        let (_endpoint, _routes, mut port) = sockets
            .open(socket, None, None, move |_, to| to == addr)
            .unwrap();
        let mut owner = sockets.probes(client.fingerprint(), server.fingerprint(), || true);
        port.begin_echo(&mut control, addr, NOW).unwrap().unwrap();
        let mut buf = [0; 128];
        for step in 0..2 {
            let (n, from) = reflector.recv_from(&mut buf).await.unwrap();
            assert_eq!(from, local);
            // Model the NAT's external mapping only inside the reflector.
            let mapped = "192.0.2.4:44300".parse().unwrap();
            let reply = relay
                .relay_echo(mapped, &buf[..n], NOW, <[u8]>::to_vec)
                .unwrap();
            reflector.send_to(&reply, from).await.unwrap();
            let packet = port.recv().await.unwrap();
            let now = std::time::Instant::now();
            let observed = port.receive_reflection(&mut control, &packet, NOW, now);
            if step == 0 {
                assert!(observed.is_none());
            } else {
                assert!(owner.stage(observed.unwrap(), now));
                assert!(
                    port.receive_reflection(&mut control, &packet, NOW, now)
                        .is_none()
                );
            }
        }
        sockets.invalidate();
        let offer = shaman_pairing::probes::ProbeOffer {
            attempt: [2; 16],
            ready: true,
            lifetime_ms: shaman_pairing::probes::LIFETIME_MS,
            ipv4: Some("192.0.2.5:44301".parse().unwrap()),
            ipv6: None,
        };
        assert!(
            owner
                .accept(offer, std::time::Instant::now(), || true)
                .is_none()
        );
    })
    .await
    .unwrap();
}
