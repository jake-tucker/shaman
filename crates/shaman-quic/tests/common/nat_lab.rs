//! Loopback aliases for two namespace sockets. The pipe carries datagrams
//! between the test host and Linux, never directly between the two endpoints.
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

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
#[ignore = "requires Linux user namespaces and nftables (WSL on Windows)"]
async fn linux_nat_local_report() {
    use shaman_pairing::network_report::{NetworkObservations, RelayChecks, UdpSource};
    let peer = shaman_identity::Fingerprint::compute(b"lab");
    for (case, expected) in [
        ("independent", Some(false)),
        ("mapping", Some(true)),
        ("blocked", None),
    ] {
        let data = lab("--report", case).output().await.unwrap();
        assert!(data.status.success(), "lab case {case} failed");
        let observations = NetworkObservations::default();
        let mut checks = RelayChecks::default();
        checks.attach(observations.recorder(0));
        let mut count = 0;
        for line in std::str::from_utf8(&data.stdout).unwrap().lines() {
            let (relay, mapped) = line.split_once(' ').unwrap();
            if mapped == "-" {
                checks.unanswered(relay.parse().unwrap());
                continue;
            }
            let source = UdpSource {
                local: "10.0.1.2".parse().unwrap(),
                interface: Some(1),
                socket: 1,
            };
            checks.reflected(
                Some(source),
                relay.parse().unwrap(),
                mapped.parse().unwrap(),
                true,
            );
            count += 1;
            if count == 1 {
                assert_eq!(observations.snapshot(peer).ipv4.mapping_varies, None);
            }
        }
        let report = observations.snapshot(peer);
        assert_eq!(count, if expected.is_some() { 2 } else { 0 });
        assert_eq!(report.ipv4.mapping_varies, expected);
        assert_eq!(report.ipv4.no_echo, expected.is_none());
        assert_eq!(report.ipv4.full_size, expected.is_some());
        assert_eq!(report.ipv4.reflected, expected.is_some());
        assert!(report.ipv4.direct.is_none());
    }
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
    use shaman_pairing::relay::PacketPort;
    use shaman_quic::packet::shared::{RelayPort, SharedSockets};
    use std::task::{Context, Poll};

    struct ViaNat(RelayPort, SocketAddr, SocketAddr);
    impl PacketPort for ViaNat {
        fn bind_route(&mut self, route: [u8; 11]) -> bool {
            self.0.bind_route(route)
        }

        fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
            assert_eq!(to, self.1);
            self.0.send(self.2, wire)
        }

        fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
            self.0.poll_recv(cx).map(|packet| {
                packet.map(|(from, wire)| {
                    assert_eq!(from, self.2);
                    (self.1, wire)
                })
            })
        }
    }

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
    let test_port = ViaNat(port.relay_port().unwrap(), relay, alias);
    assert!(!carrier.replace(Some(Box::new(test_port))).await);
    assert_eq!(
        lab.dropped_size.load(Ordering::Relaxed),
        1232,
        "no relay MTU drop"
    );
    assert!(tasks.try_join_next().is_none(), "network lab exited");
}
