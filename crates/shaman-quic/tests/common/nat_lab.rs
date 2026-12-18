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

pub(super) async fn start(
    case: &str,
    endpoints: [SocketAddr; 2],
    tasks: &mut JoinSet<()>,
) -> ([SocketAddr; 2], Arc<AtomicUsize>) {
    let mut command = if cfg!(windows) {
        let mut wsl = Command::new("wsl.exe");
        wsl.args(["--", "unshare"]);
        wsl
    } else {
        Command::new("unshare")
    };
    let mut child = command
        .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "-Urn",
            "python3",
            "-u",
            "scripts/phase-4-nat.py",
            "--bridge",
            case,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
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
    let sent = Arc::new(AtomicUsize::default());
    let count = sent.clone();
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
            count.fetch_add(1, Ordering::Relaxed);
        }
    });
    tasks.spawn(async move {
        let _child = child;
        let mut buf = [0; 2048];
        loop {
            let dest = usize::from(output.read_u8().await.unwrap());
            let n = usize::from(output.read_u16().await.unwrap());
            output.read_exact(&mut buf[..n]).await.unwrap();
            aliases[1 - dest]
                .send_to(&buf[..n], endpoints[dest])
                .await
                .unwrap();
        }
    });
    (addresses, sent)
}
