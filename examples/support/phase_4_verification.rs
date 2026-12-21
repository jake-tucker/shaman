//! Mixed load on the phase 3 TLS proxy and release relay.
use super::*;
use shaman_pairing::relay::PacketPort;
use shaman_quic::packet::shared::{Port, RelayPort};
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    task::{Context as TaskContext, Poll},
};

// The last caller-only pair keeps its association, tunnel and socket. Hold
// back a previously unseen one-byte marker until the next full validation.
pub(super) const ROTATING: usize = 253;

#[derive(Default)]
pub(super) struct Rotation {
    serial: AtomicU64,
    held: std::sync::Mutex<Option<(SocketAddr, Vec<u8>)>>,
    validated: tokio::sync::Notify,
    fresh_send: AtomicBool,
    fresh_receive: AtomicBool,
}

struct RotatingPort {
    port: RelayPort,
    rotation: Arc<Rotation>,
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
            std::net::UdpSocket::bind(LOCAL).unwrap(),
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

impl Rotation {
    pub(super) async fn rotate(&self, leg: &PacketLeg, socket: &std::net::UdpSocket) -> Result<()> {
        let before = leg.recovery();
        ensure!(self.serial.load(Ordering::Relaxed) == 1);
        ensure!(leg.try_send(&[0xff]));
        // Control rejects a repeated serial or a reused directional key.
        // The new grant also needs a full-sized round trip before data.
        self.validated.notified().await;
        ensure!(self.serial.load(Ordering::Relaxed) == 2);
        ensure!(leg.recovery() == before);
        let (to, stale) = self
            .held
            .lock()
            .unwrap()
            .take()
            .context("missing delayed marker")?;
        // Release from the very same source tuple, bypassing the local
        // route fence. The peer rejects any non-workload marker in round_trip.
        ensure!(socket.send_to(&stale, to)? == stale.len());
        Ok(())
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            self.fresh_send.load(Ordering::Relaxed) && self.fresh_receive.load(Ordering::Relaxed),
            "no bidirectional UDP after rekey"
        );
        Ok(())
    }
}

type Pair = (PacketLeg, PacketLeg);
type Cut = tokio::sync::oneshot::Sender<()>;

pub(super) async fn activate(
    legs: &mut [Pair],
    port: &Port,
    rotation: &Arc<Rotation>,
) -> Result<()> {
    // Bound concurrent echo requests on the shared socket. Pair zero
    // starts with UDP on both legs and loses both tunnels during load.
    for (batch, group) in legs.chunks_mut(8).enumerate() {
        try_join_all(
            group
                .iter_mut()
                .enumerate()
                .map(|(offset, (a, b))| async move {
                    let i = batch * 8 + offset;
                    for (leg, bit) in [(&*a, 1), (&*b, 2)] {
                        if i == 0 || i & bit != 0 {
                            let port = port.relay_port()?;
                            let observed: Box<dyn PacketPort> = if i == ROTATING {
                                Box::new(RotatingPort {
                                    port,
                                    rotation: rotation.clone(),
                                })
                            } else {
                                Box::new(port)
                            };
                            ensure!(
                                leg.carrier().replace(Some(observed)).await,
                                "UDP validation at pair {i}"
                            );
                        }
                    }
                    Ok::<_, anyhow::Error>(())
                }),
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn recover(
    (mut a, mut b): Pair,
    (caller, serving): (Cut, Cut),
    runs: u32,
) -> Result<Pair> {
    let old = [a.recovery(), b.recovery()];
    let start = Instant::now();
    caller
        .send(())
        .map_err(|_| anyhow!("caller already lost"))?;
    serving
        .send(())
        .map_err(|_| anyhow!("server already lost"))?;
    tokio::join!(a.closed(), b.closed());
    ensure!(!a.try_send(&[0]) && !b.try_send(&[0]));
    (a, b) = tokio::try_join!(a.reprove(), b.reprove()).map_err(proof)?;
    for (before, after) in old.into_iter().zip([a.recovery(), b.recovery()]) {
        ensure!(
            before.association == after.association
                && before.leg == after.leg
                && before.generation.checked_add(1) == Some(after.generation)
                && before.credential != after.credential
        );
    }
    for seq in 0..runs {
        exchange(&mut a, &mut b, seq).await?;
        if seq == 0 {
            println!("both_recovered_us {}", start.elapsed().as_micros());
        }
    }
    Ok((a, b))
}

pub(super) async fn withdraw(legs: &mut [Pair]) -> Result<()> {
    let times = try_join_all(
        legs.iter_mut()
            .enumerate()
            .map(|(index, (a, b))| async move {
                let start = Instant::now();
                let (left, right) = (a.carrier(), b.carrier());
                ensure!(tokio::join!(left.replace(None), right.replace(None)) == (true, true));
                round_trip(a, b, index as u8, u32::MAX, &Default::default()).await?;
                Ok::<_, anyhow::Error>(start.elapsed().as_micros())
            }),
    )
    .await?;
    println!("withdraw_roundtrip {}", distribution(times));
    Ok(())
}

// Opaque packet forwarding is unreliable. Retry just the missing direction,
// count every resend, reject corruption or future markers, and ignore late
// duplicates. This is a benchmark protocol, never a retry of user work.
pub(super) async fn round_trip(
    a: &mut PacketLeg,
    b: &mut PacketLeg,
    pair: u8,
    seq: u32,
    retries: &std::sync::atomic::AtomicUsize,
) -> Result<()> {
    async fn deliver(
        from: &PacketLeg,
        to: &mut PacketLeg,
        seq: u32,
        side: u8,
        pair: u8,
        retries: &std::sync::atomic::AtomicUsize,
    ) -> Result<()> {
        let mut buf = [0; 1200];
        buf[..4].copy_from_slice(&seq.to_be_bytes());
        buf[4] = side;
        buf[5] = pair;
        for _ in 0..40 {
            ensure!(from.try_send(&buf));
            let received = timeout(Duration::from_millis(60), async {
                loop {
                    let packet = to.recv().await.context("leg closed")?;
                    ensure!(packet.len() == buf.len() && packet[4..] == buf[4..]);
                    let n = u32::from_be_bytes(packet[..4].try_into()?);
                    ensure!(n <= seq);
                    if n == seq {
                        return Ok::<_, anyhow::Error>(());
                    }
                }
            })
            .await;
            if let Ok(done) = received {
                return done;
            }
            retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        anyhow::bail!("loss persisted at sequence {seq}")
    }
    deliver(a, b, seq, 0, pair, retries).await?;
    deliver(b, a, seq, 1, pair, retries).await
}

pub(super) async fn combinations(
    a: &mut PacketLeg,
    b: &mut PacketLeg,
    port: &Port,
    shard: &Shard,
) -> Result<()> {
    // Before saturation a single association makes each ingress counter
    // unambiguous. Withdraw independently and verify framed delivery again.
    let mut active = [0, 0];
    for (seq, (joining, serving)) in [(0, 0), (1, 0), (1, 1), (0, 1), (0, 0)]
        .into_iter()
        .enumerate()
    {
        for ((leg, enabled), current) in [(&*a, joining), (&*b, serving)]
            .into_iter()
            .zip(&mut active)
        {
            if *current == enabled {
                continue;
            }
            *current = enabled;
            let next = if enabled == 1 {
                Some(Box::new(port.relay_port()?) as Box<dyn shaman_pairing::relay::PacketPort>)
            } else {
                None
            };
            ensure!(leg.carrier().replace(next).await);
        }
        exchange(a, b, seq as u32).await?;
        ensure!(
            shard.status().await?["udp"]["last_data_from"]
                == json!({"joining":joining,"serving":serving})
        );
    }
    Ok(())
}

// Real older relay, new TLS clients, nonempty offer. Empty selection must
// preserve framed delivery and leave the store usable by the new process.
pub(super) async fn old_relay(
    packets: &PacketDialer<'_>,
    caller: &IdentitySigner,
    server: &IdentitySigner,
) -> Result<()> {
    let mut wait = packets.wait(server).await.map_err(proof)?;
    let (mut a, mut b) = tokio::try_join!(packets.join(caller, server.fingerprint()), async {
        packets.accept(server, wait.reach().await?).await
    })
    .map_err(proof)?;
    let mut sockets = shaman_quic::packet::shared::SharedSockets::default();
    let (_endpoint, _routes, port) =
        sockets.open(std::net::UdpSocket::bind(LOCAL)?, None, None, |_, _| false)?;
    ensure!(
        !a.carrier()
            .replace(Some(Box::new(port.relay_port()?)))
            .await
    );
    exchange(&mut a, &mut b, 0).await?;
    a.release().await.map_err(proof)?;
    b.closed().await;
    println!("phase 3 empty selection retained framed delivery");
    Ok(())
}
