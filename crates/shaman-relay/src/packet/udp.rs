//! Staged listener. Activation supplies the configured, already-bound
//! socket and uses its single route table for all account shards.
use super::*;
use shaman_relay_protocol::v3::UdpRoutes;
use std::{io, time::UNIX_EPOCH};
use tokio::net::UdpSocket;

pub(super) struct Listener {
    socket: UdpSocket,
    buffer: Box<[u8]>,
    pub(super) routes: UdpRoutes,
    second: u64,
    remaining: u32,
}

impl Listener {
    pub(super) fn new(socket: UdpSocket) -> Self {
        Self {
            socket,
            // Read even oversized datagrams whole. Windows can otherwise
            // surface WSAEMSGSIZE as a listener error on untrusted input.
            buffer: vec![0; 65536].into_boxed_slice(),
            routes: UdpRoutes::default(),
            second: 0,
            remaining: 0,
        }
    }

    /// No per-source allocations, background tasks or waiting for a busy
    /// shard. One receive, at most one synchronous write under ownership.
    pub(super) async fn receive(&mut self, relay: &Relay) -> io::Result<()> {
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
            return Ok(());
        }
        self.remaining -= 1;
        let packet = &self.buffer[..len];
        let Some(target) = self.routes.lookup(packet) else {
            return Ok(());
        };
        let Ok(standing) = relay.standing.try_lock() else {
            return Ok(());
        };
        if check_standing(relay, &standing, target.account).is_err() {
            return Ok(());
        }
        let Ok(mut state) = relay.packets.0.try_lock() else {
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
        // Data stays on WebSocket until the bidirectional size gate (#1205).
        owner.control.relay_echo(source, packet, now, |reply| {
            let _ = self.socket.try_send_to(reply, source);
        });
        Ok(())
    }
}
