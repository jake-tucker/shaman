//! Staged data format. All key use and revocation serialize on the socket's
//! Control. Neither the routing table nor pending work owns a traffic key.
use super::*;
use std::{
    collections::HashMap,
    num::NonZeroU16,
    sync::{Arc, Mutex, Weak},
};

mod echo;
mod envelope;
use envelope::{Binding, Cipher, header};
pub use envelope::{DATA as UDP_DATA, FULL_UDP_LEN};

const LIFETIME: u64 = 600;
const REKEY_MARGIN: u64 = 60;
const FAILURE_LIMIT: u32 = 4096;
const PACKET_LIMIT: u32 = 1 << 24;

/// Untrusted dispatch hint. Recheck standing, ownership and path validation
/// on the authoritative shard before forwarding any authenticated packet.
#[derive(Clone, Copy)]
pub struct UdpTarget {
    pub account: i64,
    pub association: Token<32>,
    pub leg: Leg,
    pub generation: NonZeroU64,
}

/// Share one namespace across all accounts behind a UDP listener.
#[derive(Clone, Default)]
pub struct UdpRoutes(Arc<Mutex<HashMap<[u8; 11], UdpTarget>>>);

struct Lease {
    account: i64,
    routes: UdpRoutes,
    route: [u8; 11],
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.routes.0.lock().unwrap().remove(&self.route);
    }
}

/// Structural dispatch only. Authentication still requires the current grant.
pub fn udp_envelope(packet: &[u8]) -> bool {
    header(packet).is_some()
}

impl UdpRoutes {
    /// A replaced listener must never transmit with the retired namespace.
    pub fn issued_to(&self, control: &Control) -> bool {
        let Joined(_, active) = &control.phase else {
            return false;
        };
        active
            .traffic
            .as_ref()
            .and_then(|t| t.lease.as_ref())
            .is_some_and(|lease| Arc::ptr_eq(&lease.routes.0, &self.0))
    }

    pub fn lookup(&self, datagram: &[u8]) -> Option<UdpTarget> {
        let (route, _) = header(datagram)?;
        self.0.lock().unwrap().get(&route).copied()
    }

    fn reserve(
        &self,
        target: UdpTarget,
        mut draw: impl FnMut() -> Result<[u8; 11], Refusal>,
    ) -> Result<Lease, Refusal> {
        for _ in 0..8 {
            let route = draw()?;
            if let std::collections::hash_map::Entry::Vacant(slot) =
                self.0.lock().unwrap().entry(route)
            {
                slot.insert(target);
                return Ok(Lease {
                    account: target.account,
                    routes: self.clone(),
                    route,
                });
            }
        }
        Err(Refusal::Unavailable)
    }

    /// Under the shard lock after checking both logins for this stable
    /// account. Like a successful relay transition, this consumes the serial.
    /// Write the returned frame directly and drop the owner on write failure.
    pub fn issue(
        &self,
        control: &mut Control,
        account: i64,
        host: &str,
        port: NonZeroU16,
        now: u64,
    ) -> Result<R, Refusal> {
        let Joined(owner, active) = &mut control.phase else {
            return Err(Refusal::Unexpected);
        };
        if control.side != Side::Relay
            || !control.address.starts_with("https://")
            || active.udp.selected() != Some(UDP_FORMAT)
        {
            return Err(Refusal::Unexpected);
        }
        let peer = control.peer.ok_or(Refusal::Unexpected)?;
        let target = UdpTarget {
            account,
            association: owner.association,
            leg: owner.leg,
            generation: owner.generation,
        };
        let lease = self.reserve(target, random_bytes)?;
        let mut grant = Credentials {
            format: UDP_FORMAT,
            serial: active.udp.next_serial()?,
            route: Token(lease.route),
            host: host.to_owned(),
            port,
            expires_unix_seconds: now
                .checked_add(LIFETIME)
                .and_then(NonZeroU64::new)
                .ok_or(Refusal::Unavailable)?,
            to_relay: random_token()?,
            to_endpoint: random_token()?,
        };
        let binding = Binding {
            address: &control.address,
            identity: control.identity,
            owner,
        };
        binding.bind_seeds(&mut grant, account, peer);
        active.udp.issue(Side::Relay, &grant)?;
        active.traffic = Some(Box::new(Traffic::new(binding, &grant, Some(lease))));
        Ok(R::Credentials { grant })
    }
}

impl Active {
    pub(super) fn withdraw(
        &mut self,
        side: Side,
        sender: Side,
        format: u8,
    ) -> Result<Disposition, Refusal> {
        let outcome = self.udp.withdraw(side, sender, format)?;
        if outcome == Apply {
            self.traffic = None;
        }
        Ok(outcome)
    }

    fn live(&mut self, now: u64) -> Option<&mut Traffic> {
        if self.traffic.as_ref()?.expires <= now {
            self.traffic = None;
        }
        self.traffic.as_deref_mut()
    }
}

/// One use only. Keep in a bounded queue. A weak reference fences even
/// identical serials on different sockets and after recovery.
pub struct PendingUdp {
    epoch: Weak<()>,
    payload: Vec<u8>,
}

pub(super) struct Traffic {
    epoch: Arc<()>,
    lease: Option<Lease>,
    expires: u64,
    route: [u8; 11],
    send: Cipher,
    receive: Cipher,
    echo: echo::State,
    port: NonZeroU16,
    sent: u32,
    failures: u32,
    window: Window,
}

impl Traffic {
    pub(super) fn endpoint(
        address: &str,
        identity: Fingerprint,
        owner: &Recovery,
        grant: &Credentials,
    ) -> Self {
        Self::new(
            Binding {
                address,
                identity,
                owner,
            },
            grant,
            None,
        )
    }

    fn new(binding: Binding<'_>, grant: &Credentials, lease: Option<Lease>) -> Self {
        let [up, down] = binding.ciphers(grant);
        let (send, receive) = if lease.is_some() {
            (down, up)
        } else {
            (up, down)
        };
        Self {
            epoch: Arc::new(()),
            lease,
            expires: grant.expires_unix_seconds.get(),
            route: grant.route.0,
            send,
            receive,
            echo: Default::default(),
            port: grant.port,
            sent: 0,
            failures: 0,
            window: Window::default(),
        }
    }
}

impl Control {
    /// Recheck the untrusted lookup under the shard lock. Route and tag
    /// verification still run against the current grant on every packet.
    pub fn owns_udp(&self, target: UdpTarget) -> bool {
        let Joined(owner, active) = &self.phase else {
            return false;
        };
        owner.association == target.association
            && owner.generation == target.generation
            && owner.leg == target.leg
            && active
                .traffic
                .as_ref()
                .and_then(|t| t.lease.as_ref())
                .is_some_and(|lease| lease.account == target.account)
    }

    fn active(&mut self) -> Option<&mut Active> {
        match &mut self.phase {
            Joined(_, active) => Some(active),
            _ => None,
        }
    }

    /// Poll on the control timer and after each packet. Rotate on the relay
    /// or request this serial once on the endpoint. All times are Unix seconds.
    pub fn udp_rekey_due(&mut self, now: u64) -> Option<NonZeroU64> {
        let side = self.side;
        let active = self.active()?;
        let serial = active.udp.rotation(side);
        let Some(traffic) = active.live(now) else {
            // Keep rotation possible even if the hard stop won the race.
            return serial;
        };
        let due = traffic.expires.saturating_sub(now) <= REKEY_MARGIN
            || traffic.sent >= PACKET_LIMIT - 1024
            || traffic.window.high >= PACKET_LIMIT - 1024
            || traffic.failures >= FAILURE_LIMIT / 2;
        if due { serial } else { None }
    }

    pub fn queue_udp(&mut self, data: &[u8], now: u64) -> Option<PendingUdp> {
        let traffic = self.active()?.live(now)?;
        (1..=MAX_PACKET_LEN)
            .contains(&data.len())
            .then(|| PendingUdp {
                epoch: Arc::downgrade(&traffic.epoch),
                payload: data.to_vec(),
            })
    }

    /// Invoke a synchronous, nonblocking socket write inside the ownership
    /// fence. Never enqueue the resulting ciphertext for a later write.
    pub fn send_udp<T>(
        &mut self,
        pending: PendingUdp,
        now: u64,
        write: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        let active = self.active()?;
        let traffic = active.live(now)?;
        if !Arc::ptr_eq(&pending.epoch.upgrade()?, &traffic.epoch) {
            return None;
        }
        self.send_frame(envelope::DATA, &pending.payload, now, write)
    }

    fn send_frame<T>(
        &mut self,
        kind: u8,
        data: &[u8],
        now: u64,
        write: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        let active = self.active()?;
        let traffic = active.live(now)?;
        // Spend even on write failure. No key ever seals sequence zero.
        traffic.sent += 1;
        let wire = traffic.send.seal(kind, traffic.route, traffic.sent, data);
        if traffic.sent == PACKET_LIMIT {
            active.traffic = None;
        }
        Some(write(&wire))
    }

    /// A successful open proves only the grant, never the return address.
    pub fn open_udp(&mut self, wire: &[u8], now: u64) -> Option<Vec<u8>> {
        if *wire.first()? != envelope::DATA {
            return None;
        }
        self.open_frame(wire, now)
    }

    fn open_frame(&mut self, wire: &[u8], now: u64) -> Option<Vec<u8>> {
        let active = self.active()?;
        let traffic = active.live(now)?;
        let (route, seq) = header(wire)?;
        if route != traffic.route {
            return None;
        }
        let next = traffic.window.accept(seq)?;
        let Some(data) = traffic.receive.open(wire, seq) else {
            traffic.failures += 1;
            if traffic.failures == FAILURE_LIMIT {
                active.traffic = None;
            }
            return None;
        };
        traffic.window = next;
        if seq == PACKET_LIMIT {
            active.traffic = None;
        }
        Some(data)
    }
}

#[derive(Default, Copy, Clone)]
struct Window {
    high: u32,
    seen: u128,
}

impl Window {
    // Speculate on a copy. Commit only on a valid tag under the owner lock.
    fn accept(self, seq: u32) -> Option<Self> {
        if seq > self.high {
            let seen = self.seen.checked_shl(seq - self.high).unwrap_or(0) | 1;
            return Some(Self { high: seq, seen });
        }
        let bit = 1u128.checked_shl(self.high - seq)?;
        (self.seen & bit == 0).then_some(Self {
            seen: self.seen | bit,
            ..self
        })
    }
}

#[cfg(test)]
mod tests;
