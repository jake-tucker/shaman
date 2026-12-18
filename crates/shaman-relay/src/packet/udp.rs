//! One configured socket and one in-memory route table for all account shards.
use super::*;
use shaman_relay_protocol::v3::UdpRoutes;
use std::{io, time::UNIX_EPOCH};
use tokio::net::UdpSocket;

pub(super) struct Gateway {
    socket: Arc<UdpSocket>,
    host: String,
    port: std::num::NonZeroU16,
    pub(super) routes: UdpRoutes,
}

pub(super) fn now(relay: &Relay) -> Option<u64> {
    Some(relay.clock.now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

impl Gateway {
    pub(super) fn local_addr(&self) -> Option<std::net::SocketAddr> {
        self.socket.local_addr().ok()
    }
    pub(super) fn issue(
        &self,
        owner: &mut Endpoint,
        account: i64,
        now: u64,
    ) -> Result<(), Refusal> {
        // Reserve space before spending a serial. Under backpressure a
        // packet-triggered rotation can retry on the next packet or tick.
        let slot = owner
            .replies
            .try_reserve()
            .map_err(|_| Refusal::Unavailable)?;
        match self
            .routes
            .issue(&mut owner.control, account, &self.host, self.port, now)
        {
            Ok(frame) => {
                slot.send(frame);
                Ok(())
            }
            Err(_) => {
                drop(slot);
                owner.send(R::Withdraw {
                    format: shaman_relay_protocol::v3::UDP_FORMAT,
                })
            }
        }
    }

    pub(super) fn rotate_if_due(&self, owner: &mut Endpoint, account: i64, now: u64) {
        if owner.control.udp_rekey_due(now).is_some() {
            let _ = self.issue(owner, account, now);
        }
    }

    pub(super) fn send(&self, control: &mut Control, bytes: &[u8], now: u64) -> Option<()> {
        if !self.routes.issued_to(control) {
            return None;
        }
        let to = control.data_path(now)?;
        let pending = control.queue_udp(bytes, now)?;
        control.send_udp(pending, now, |wire| self.socket.try_send_to(wire, to).ok())??;
        Some(())
    }
}

pub(crate) struct Listener {
    socket: Arc<UdpSocket>,
    buffer: Box<[u8]>,
    pub(super) routes: UdpRoutes,
    second: u64,
    remaining: u32,
}

impl Listener {
    pub(crate) fn start(mut self, relay: Arc<Relay>, public: crate::UdpDestination) {
        let gateway = self.install(&relay, public);
        let mut stopping = relay.stopping.clone();
        tokio::spawn(async move {
            // The last strong reference disappears on failure. Pumps withdraw
            // the old grants while continuing to carry framed traffic.
            let _gateway = gateway;
            loop {
                let result = tokio::select! {
                    biased;
                    _ = stopping.wait_for(|stop| *stop) => break,
                    result = self.receive(&relay) => result,
                };
                if let Err(error) = result {
                    tracing::warn!(kind=?error.kind(),"UDP listener stopped, continuing over WebSocket");
                    break;
                }
            }
        });
    }

    pub(crate) fn new(socket: UdpSocket) -> Self {
        Self {
            socket: Arc::new(socket),
            // Read even oversized datagrams whole. Windows can otherwise
            // surface WSAEMSGSIZE as a listener error on untrusted input.
            buffer: vec![0; 65536].into_boxed_slice(),
            routes: UdpRoutes::default(),
            second: 0,
            remaining: 0,
        }
    }

    /// Install before accepting joins. Only this listener holds the strong
    /// reference between operations. Losing it restores framed delivery.
    pub(super) fn install(&self, relay: &Relay, public: crate::UdpDestination) -> Arc<Gateway> {
        let gateway = Arc::new(Gateway {
            socket: self.socket.clone(),
            routes: self.routes.clone(),
            host: public.host,
            port: public.port,
        });
        let mut state = relay.packets.0.lock().unwrap();
        state.advertised = Some(public.advertised);
        state.udp = Arc::downgrade(&gateway);
        gateway
    }

    /// No per-source allocations, background tasks or waiting for a busy
    /// shard. One receive, at most one synchronous write under ownership.
    pub(super) async fn receive(&mut self, relay: &Relay) -> io::Result<()> {
        match self.receive_one(relay).await {
            // Windows can surface an ICMP error for one former destination
            // on the shared socket after that leg detaches.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionRefused
                ) =>
            {
                tokio::task::yield_now().await;
                Ok(())
            }
            result => result,
        }
    }

    async fn receive_one(&mut self, relay: &Relay) -> io::Result<()> {
        self.socket.writable().await?;
        let (len, source) = self.socket.recv_from(&mut self.buffer).await?;
        let Ok(elapsed) = relay.clock.now().duration_since(UNIX_EPOCH) else {
            return Ok(());
        };
        let now = elapsed.as_secs();
        if now > self.second {
            self.second = now;
            self.remaining = 4096;
        }
        if self.remaining == 0 || self.second != now {
            relay
                .workload
                .udp_datagrams_shed
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        self.remaining -= 1;
        let packet = &self.buffer[..len];
        let Some(target) = self.routes.lookup(packet) else {
            return Ok(());
        };
        let Ok(standing) = relay.standing.try_lock() else {
            relay
                .workload
                .udp_datagrams_shed
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        };
        if check_standing(relay, &standing, target.account).is_err() {
            return Ok(());
        }
        let Ok(mut state) = relay.packets.0.try_lock() else {
            relay
                .workload
                .udp_datagrams_shed
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        };
        let Some(gateway) = state
            .udp
            .upgrade()
            .filter(|g| Arc::ptr_eq(&g.socket, &self.socket))
        else {
            return Ok(());
        };
        let Some(pair) = state
            .accounts
            .get_mut(&target.account)
            .and_then(|s| s.associations.get_mut(&target.association.0))
            .filter(|a| !a.expired(Instant::now()))
        else {
            return Ok(());
        };
        let owner = pair.owner(target.leg);
        if owner.lost.is_some() || !owner.control.owns_udp(target) {
            return Ok(());
        }
        if packet[0] == 0x10 {
            if owner.control.data_path(now) == Some(source)
                && let Some(inner) = owner.control.open_validated_udp(source, packet, now)
            {
                let _ = pair.forward(
                    target.leg,
                    Carrier::Udp,
                    &inner,
                    Some((&gateway, target.account, now)),
                );
            }
        } else {
            owner.control.relay_echo(source, packet, now, |reply| {
                let _ = self.socket.try_send_to(reply, source);
            });
        }
        // Includes failed authentication and echo replies. Check while
        // standing and the exact owner are still fenced on this shard.
        gateway.rotate_if_due(pair.owner(target.leg), target.account, now);
        Ok(())
    }
}
