//! Loopback aliases for two namespace sockets. The pipe carries datagrams
//! between the test host and Linux, never directly between the two endpoints.
use shaman_pairing::{network_report::RelayChecks, relay::PacketPort};
use shaman_quic::packet::shared::{RelayPort, SharedSockets};
use std::task::{Context, Poll};
use std::{
    net::SocketAddr,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    process::Command,
    task::JoinSet,
};

#[derive(Default)]
pub(super) struct Observations {
    pub sent: AtomicUsize,
    pub dropped_size: AtomicUsize,
}

fn lab(mode: &str, case: &str) -> Command {
    let mut command = if cfg!(windows) {
        let mut wsl = Command::new("wsl.exe");
        wsl.args(["--", "unshare"]);
        wsl
    } else {
        Command::new("unshare")
    };
    command
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "-Urn",
            "python3",
            "-u",
            "scripts/phase-4-nat.py",
            mode,
            case,
        ])
        .kill_on_drop(true);
    command
}

struct ViaNat {
    port: RelayPort,
    relay: SocketAddr,
    alias: SocketAddr,
    checks: std::sync::Mutex<RelayChecks>,
}

impl PacketPort for ViaNat {
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        self.port.bind_route(route)
    }

    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        assert_eq!(to, self.relay);
        self.port.send(self.alias, wire)
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        self.port.poll_recv(cx).map(|packet| {
            packet.map(|(from, wire)| {
                assert_eq!(from, self.alias);
                (self.relay, wire)
            })
        })
    }

    fn checked_echo(&self, relay: SocketAddr, observed: SocketAddr, full_size: bool) {
        self.checks
            .lock()
            .unwrap()
            .reflected(self.port.udp_source(), relay, observed, full_size);
    }

    fn unanswered(&self, relay: SocketAddr) {
        self.checks.lock().unwrap().unanswered(relay);
    }
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
#[ignore = "requires Linux user namespaces and nftables (WSL on Windows)"]
async fn linux_nat_local_report() {
    for (case, expected) in [
        ("independent", Some(false)),
        ("mapping", Some(true)),
        ("blocked", None),
    ] {
        tokio::time::timeout(super::TEST_TIMEOUT, report_through_nat(case, expected))
            .await
            .unwrap_or_else(|_| panic!("relay checks timed out for {case}"));
    }
}

#[cfg(any(target_os = "linux", windows))]
async fn report_through_nat(case: &str, expected: Option<bool>) {
    use super::{IdentityKind, deterministic_signer, packet_fixture::PacketFixture};
    use shaman_pairing::{network_report::NetworkObservations, relay::PacketDialer};
    use std::{collections::HashMap, time::Duration};

    let mut child = lab("--reflect", case)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let mut ready = [0; 6];
    output.read_exact(&mut ready).await.unwrap();
    assert_eq!(&ready, b"ready\n");

    let observations = NetworkObservations::default();
    let server = deterministic_signer(IdentityKind::SoftwareMlDsa87, [53; 32]);
    let peer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [54; 32]);
    let mut sockets = SharedSockets::default();
    let (_endpoint, _routes, port) = sockets
        .open(
            std::net::UdpSocket::bind(super::loopback_v4()).unwrap(),
            None,
            None,
            |_, addr| addr.ip().is_loopback(),
        )
        .unwrap();
    let mut mappings = HashMap::new();
    let mut first = None;
    for i in 0..2 {
        let (fixture, dialer) = PacketFixture::secure(server.identity(), peer.identity()).await;
        let relay = fixture.udp.unwrap();
        assert_ne!(first.replace(relay), Some(relay));
        let packets = PacketDialer::new(&dialer, &fixture.address, super::TEST_TIMEOUT)
            .with_udp_check_interval(Duration::from_millis(160));
        let mut wait = packets.wait(&server).await.unwrap();
        let (left, right) = tokio::try_join!(packets.join(&peer, server.fingerprint()), async {
            packets.accept(&server, wait.reach().await.unwrap()).await
        })
        .unwrap();

        let alias = UdpSocket::bind(super::loopback_v4()).await.unwrap();
        let mut checks = RelayChecks::default();
        checks.attach(observations.recorder(0));
        let test_port = ViaNat {
            port: port.relay_port().unwrap(),
            relay,
            alias: alias.local_addr().unwrap(),
            checks: std::sync::Mutex::new(checks),
        };
        let forward = async {
            let mut buf = [0; 2048];
            // Request/challenge followed by proof/observation.
            for _ in 0..2 {
                let (n, client) = alias.recv_from(&mut buf).await.unwrap();
                write_packet(&mut input, &buf[..n]).await;
                let mapped = read_packet(&mut output).await;
                if mapped.is_empty() {
                    assert!(expected.is_none());
                    return;
                }
                // Give each Linux source tuple one loopback socket. The relay
                // sees the same mapping relationship and authenticates its own echo.
                let (source, packet) = mapped.split_at(6);
                let public = mappings.entry(source.to_vec()).or_insert_with(|| {
                    let socket = std::net::UdpSocket::bind(super::loopback_v4()).unwrap();
                    socket.set_nonblocking(true).unwrap();
                    UdpSocket::from_std(socket).unwrap()
                });
                public.send_to(packet, relay).await.unwrap();
                let (n, from) = public.recv_from(&mut buf).await.unwrap();
                assert_eq!(from, relay);
                write_packet(&mut input, &buf[..n]).await;
                alias
                    .send_to(&read_packet(&mut output).await, client)
                    .await
                    .unwrap();
            }
        };
        let carrier = left.carrier();
        let (verified, ()) = tokio::join!(carrier.replace(Some(Box::new(test_port))), forward);
        assert_eq!(verified, expected.is_some());
        let family = observations.snapshot(server.fingerprint()).ipv4;
        assert_eq!(family.mapping_varies, if i == 0 { None } else { expected });
        assert_eq!(family.no_echo, expected.is_none());
        assert_eq!(family.full_size, expected.is_some());
        assert!(family.direct.is_none());
        drop((left, right, wait));
        fixture.listener.abort();
        fixture.relay.shutdown().await.unwrap();
    }
    assert!(child.wait().await.unwrap().success());
}

#[cfg(any(target_os = "linux", windows))]
async fn write_packet(input: &mut tokio::process::ChildStdin, bytes: &[u8]) {
    input
        .write_u16(bytes.len().try_into().unwrap())
        .await
        .unwrap();
    input.write_all(bytes).await.unwrap();
}

#[cfg(any(target_os = "linux", windows))]
async fn read_packet(output: &mut tokio::process::ChildStdout) -> Vec<u8> {
    let mut bytes = vec![0; usize::from(output.read_u16().await.unwrap())];
    output.read_exact(&mut bytes).await.unwrap();
    bytes
}

pub(super) async fn start(
    case: &str,
    endpoints: [SocketAddr; 2],
    tasks: &mut JoinSet<()>,
) -> ([SocketAddr; 2], Arc<Observations>) {
    let mut child = lab("--bridge", case)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let mut ready = [0; 6];
    output.read_exact(&mut ready).await.unwrap();
    assert_eq!(&ready, b"ready\n");
    let bind = async || Arc::new(UdpSocket::bind(super::loopback_v4()).await.unwrap());
    let aliases = [bind().await, bind().await];
    let addresses = aliases.each_ref().map(|s| s.local_addr().unwrap());
    let observations = Arc::new(Observations::default());
    let count = observations.clone();
    let sockets = aliases.clone();
    tasks.spawn(async move {
        let mut a = [0; 2048];
        let mut b = [0; 2048];
        loop {
            let (index, source, packet) = tokio::select! {
                Ok((n,from)) = sockets[1].recv_from(&mut a) => (0,from,&a[..n]),
                Ok((n,from)) = sockets[0].recv_from(&mut b) => (1,from,&b[..n]),
            };
            assert_eq!(endpoints[index], source);
            input.write_u8(index as u8).await.unwrap();
            input.write_u16(packet.len() as u16).await.unwrap();
            input.write_all(packet).await.unwrap();
            count.sent.fetch_add(1, Ordering::Relaxed);
        }
    });
    let count = observations.clone();
    tasks.spawn(async move {
        let _child = child;
        let mut buf = [0; 2048];
        loop {
            let dest = usize::from(output.read_u8().await.unwrap());
            let n = usize::from(output.read_u16().await.unwrap());
            if dest == 2 {
                count.dropped_size.store(n, Ordering::Relaxed);
                continue;
            }
            output.read_exact(&mut buf[..n]).await.unwrap();
            aliases[1 - dest]
                .send_to(&buf[..n], endpoints[dest])
                .await
                .unwrap();
        }
    });
    (addresses, observations)
}

// Map only the fixture relay to its namespace alias. The actual relay
// sends its full size-check response through the smaller router egress.
pub(super) async fn reject_oversized_return(
    carrier: &shaman_pairing::relay::PacketCarrier,
    relay: SocketAddr,
) {
    let socket = std::net::UdpSocket::bind(super::loopback_v4()).unwrap();
    let mut tasks = JoinSet::new();
    let ([alias, _], lab) = start(
        "relay-mtu",
        [relay, socket.local_addr().unwrap()],
        &mut tasks,
    )
    .await;
    let mut sockets = SharedSockets::default();
    let (_endpoint, _routes, port) = sockets
        .open(socket, None, None, move |_, to| to == alias)
        .unwrap();
    let test_port = ViaNat {
        port: port.relay_port().unwrap(),
        relay,
        alias,
        checks: Default::default(),
    };
    assert!(!carrier.replace(Some(Box::new(test_port))).await);
    assert_eq!(
        lab.dropped_size.load(Ordering::Relaxed),
        1232,
        "no relay MTU drop"
    );
    assert!(tasks.try_join_next().is_none(), "network lab exited");
}
