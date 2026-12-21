//! Rotating UDP grant used by the mixed-load harness and its regression test.
use shaman_pairing::relay::PacketPort;
use shaman_quic::packet::shared::RelayPort;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll},
};

#[derive(Default)]
pub(crate) struct Rotation {
    pub(super) serial: AtomicU64,
    pub(super) held: std::sync::Mutex<Option<(SocketAddr, Vec<u8>)>>,
    pub(super) validated: tokio::sync::Notify,
    pub(super) fresh_send: AtomicBool,
    pub(super) fresh_receive: AtomicBool,
}

pub(super) struct RotatingPort {
    pub(super) port: RelayPort,
    pub(super) rotation: Arc<Rotation>,
}

impl PacketPort for RotatingPort {
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        self.port.bind_route(route)
    }

    fn poll_before_expiry(&self, serial: u64) -> bool {
        self.rotation.serial.store(serial, Ordering::Relaxed);
        serial == 1 && self.rotation.held.lock().unwrap().is_some()
    }

    fn checked_echo(&self, relay: SocketAddr, observed: SocketAddr, full_size: bool) {
        self.port.checked_echo(relay, observed, full_size);
        if full_size && self.rotation.serial.load(Ordering::Relaxed) == 2 {
            self.rotation.validated.notify_one();
        }
    }

    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        if wire[0] == 0x10 && wire.len() == 33 {
            *self.rotation.held.lock().unwrap() = Some((to, wire.to_vec()));
            return true;
        }
        let sent = self.port.send(to, wire);
        if sent && wire[0] == 0x10 && self.rotation.serial.load(Ordering::Relaxed) == 2 {
            self.rotation.fresh_send.store(true, Ordering::Relaxed);
        }
        sent
    }

    fn poll_recv(&mut self, cx: &mut TaskContext<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        let packet = self.port.poll_recv(cx);
        if matches!(&packet, Poll::Ready(Some((_, wire))) if wire[0] == 0x10)
            && self.rotation.serial.load(Ordering::Relaxed) == 2
        {
            self.rotation.fresh_receive.store(true, Ordering::Relaxed);
        }
        packet
    }
}

#[tokio::test]
async fn rotation_waits_for_a_full_size_echo_under_the_new_grant() {
    use futures_util::FutureExt;
    let mut sockets = shaman_quic::packet::shared::SharedSockets::default();
    let (_endpoint, _routes, port) = sockets
        .open(
            std::net::UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap(),
            None,
            None,
            |_, _| false,
        )
        .unwrap();
    let rotation = Arc::new(Rotation::default());
    let rotating = RotatingPort {
        port: port.relay_port().unwrap(),
        rotation: rotation.clone(),
    };
    let validated = || rotation.validated.notified().now_or_never().is_some();
    let relay = "127.0.0.1:4000".parse().unwrap();
    let observed = "127.0.0.1:6000".parse().unwrap();
    rotating.poll_before_expiry(1);
    rotating.checked_echo(relay, observed, true);
    assert!(!validated());
    rotating.poll_before_expiry(2);
    rotating.checked_echo(relay, observed, false);
    assert!(!validated());
    rotating.checked_echo(relay, observed, true);
    assert!(validated());
}
