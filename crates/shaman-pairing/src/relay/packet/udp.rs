//! Optional per-owner carrier. Only the socket driver owns the control,
//! grant and port. QUIC continues to see the original bounded queues.
use super::*;
use shaman_relay_protocol::v3::Credentials;
use std::{
    net::SocketAddr,
    task::{Context, Poll},
    time::SystemTime,
};

/// One policy-bound port for a single network generation. Implementations
/// must synchronously recheck permission on both send and receive.
pub trait PacketPort: Send + Sync {
    /// Advance only the rotation poll for a live test grant.
    #[cfg(feature = "test-support")]
    fn poll_before_expiry(&self, _serial: u64) -> bool {
        false
    }
    fn bind_route(&mut self, route: [u8; 11]) -> bool;
    /// A proven grant supplies the destination. Never infer one from HTTPS.
    fn bind_relay(&mut self, _relay: SocketAddr, route: [u8; 11]) -> bool {
        self.bind_route(route)
    }
    /// Another initial size check on this destination. Keep the socket and grant.
    fn retry_source(&mut self) {}
    /// The local source disappeared. A missed echo alone never sets this.
    fn source_lost(&self) -> bool {
        false
    }
    /// A previously verified leg is falling back to WebSocket until its
    /// next full-size check. Do not offer the old address to new attempts.
    fn missed_check(&self) {}
    /// Only called after the authenticated round trip on this specific port.
    fn reflected(&self, _observed: SocketAddr) {}
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>>;
    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool;
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) struct Change {
    port: Option<Box<dyn PacketPort>>,
    ready: oneshot::Sender<bool>,
}

pub(super) type Changes = mpsc::Receiver<Change>;

#[derive(Clone)]
pub struct PacketCarrier {
    secure: bool,
    tx: mpsc::Sender<Change>,
}

pub(super) fn channel(address: &str) -> (PacketCarrier, Changes) {
    let (tx, rx) = mpsc::channel(1);
    (
        PacketCarrier {
            secure: address.starts_with("https://"),
            tx,
        },
        rx,
    )
}

impl PacketCarrier {
    /// Replace or withdraw the port. Completion means a full-sized check
    /// succeeded (or withdrawal was acknowledged), never end-to-end validation.
    pub async fn replace(&self, port: Option<Box<dyn PacketPort>>) -> bool {
        let Some(rx) = self.request(port) else {
            return false;
        };
        rx.await.unwrap_or(false)
    }

    /// Queue in ownership order even when the caller has no reason to wait
    /// for the grant. Dropping the receipt does not cancel the change.
    pub fn request(&self, port: Option<Box<dyn PacketPort>>) -> Option<oneshot::Receiver<bool>> {
        if port.is_some() && !self.secure {
            return None;
        }
        let (ready, rx) = oneshot::channel();
        self.tx.try_send(Change { port, ready }).ok()?;
        Some(rx)
    }
}

#[derive(Default)]
pub(super) struct Path {
    port: Option<Box<dyn PacketPort>>,
    relay: Option<SocketAddr>,
    lookup: Option<futures_util::future::BoxFuture<'static, Vec<SocketAddr>>>,
    route: [u8; 11],
    remaining: std::vec::IntoIter<SocketAddr>,
    ready: Option<oneshot::Sender<bool>>,
    unanswered: u8,
    echo_network: u64,
    // Retry eligibility can survive rotation at the same destination.
    // Only checked records size evidence for the current grant.
    verified_destination: Option<SocketAddr>,
    checked: Option<Instant>,
    // Correlate a missed check with the local probe offer when several
    // connections share the same relay destination.
    last_observed: Option<SocketAddr>,
    #[cfg(feature = "test-support")]
    grant_clock: (u64, u64),
}

pub(super) enum Event {
    Resolved,
    Datagram((SocketAddr, Vec<u8>)),
}

impl Path {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn acknowledge(&mut self) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(true);
        }
    }

    pub(super) fn retire(&mut self, control: &mut Control, queue: &mpsc::Sender<S>) -> Result<()> {
        if let Some(addr) = self.relay {
            crate::traversal_event!(
                "relay UDP retired relay={addr} observed={:?} unanswered={} size_checked={}",
                self.last_observed,
                self.unanswered,
                self.checked.is_some()
            );
        }
        self.clear();
        if let Some(format) = control.selected() {
            queue_control(control, queue, S::Withdraw { format })?;
        }
        Ok(())
    }

    pub(super) fn replace(
        &mut self,
        change: Change,
        control: &mut Control,
        queue: &mpsc::Sender<S>,
    ) -> Result<()> {
        self.retire(control, queue)?;
        control.stage_udp(change.port.is_some())?;
        self.ready = Some(change.ready);
        if change.port.is_none() {
            // The ordered pong confirms the shard retired the old keys.
            return queue_control(control, queue, S::Ping { id: 1 });
        }
        self.port = change.port;
        queue_control(
            control,
            queue,
            S::Offer {
                formats: control.formats(),
            },
        )
    }

    // Poll DNS alongside the WebSocket. Replacement, withdrawal and release
    // drop the pending lookup with the grant, even if DNS has not replied.
    pub(super) fn grant(&mut self, grant: Credentials, budget: Duration) {
        if self.checked.is_some()
            && self.unanswered <= 1
            && let Some(port) = &self.port
        {
            port.missed_check();
        }
        self.relay = None;
        self.route = grant.route.0;
        #[cfg(feature = "test-support")]
        {
            self.grant_clock = (grant.serial.get(), grant.expires_unix_seconds.get());
        }
        self.remaining = Default::default();
        self.checked = None;
        self.last_observed = None;
        self.unanswered = 0;
        let host = grant.host;
        let port = grant.port.get();
        self.lookup = Some(Box::pin(async move {
            if let Ok(ip) = host.parse() {
                return vec![SocketAddr::new(ip, port)];
            }
            let Ok(Ok(addrs)) = timeout(budget, tokio::net::lookup_host((host, port))).await else {
                return vec![];
            };
            // Bound setup to one candidate per family, preserving resolver order.
            let mut candidates = Vec::<SocketAddr>::new();
            for addr in addrs {
                if !candidates.iter().any(|a| a.is_ipv4() == addr.is_ipv4()) {
                    candidates.push(addr);
                }
            }
            candidates
        }));
    }

    fn next_destination(&mut self) -> bool {
        self.unanswered = 0;
        self.relay = self.remaining.find(|&addr| {
            self.port
                .as_mut()
                .is_some_and(|p| p.bind_relay(addr, self.route))
        });
        if self.relay != self.verified_destination {
            self.verified_destination = None;
        }
        self.relay.is_some()
    }

    pub(super) fn rekey_time(&self) -> u64 {
        #[cfg(feature = "test-support")]
        if let Some(port) = &self.port
            && port.poll_before_expiry(self.grant_clock.0)
        {
            return self.grant_clock.1 - 1;
        }
        now()
    }

    pub(super) fn receiving(&self) -> bool {
        self.lookup.is_some() || self.enabled()
    }

    pub(super) fn enabled(&self) -> bool {
        self.relay.is_some() && self.port.is_some()
    }

    pub(super) fn retrying(&self) -> bool {
        self.verified_destination.is_some() && self.unanswered > 1
    }

    pub(super) fn retry_delay(&self, interval: Duration) -> Option<Duration> {
        // Give the complete challenge exchange 1, 2, then 4 seconds at
        // normal cadence. Stay within the protocol's five-second lifetime.
        self.retrying()
            .then(|| (interval * (1 << (self.unanswered - 1).min(3))).min(Duration::from_secs(4)))
    }

    pub(super) fn check(
        &mut self,
        control: &mut Control,
        queue: &mpsc::Sender<S>,
        size_recheck: Duration,
    ) -> Result<()> {
        // Losing an assigned address invalidates the old return proof. Keep
        // the grant and run bounded initial checks on the same shared socket.
        // A failed initial send still consumes one of those checks.
        if self.verified_destination.is_some()
            && let (Some(addr), Some(port)) = (self.relay, &mut self.port)
            && port.source_lost()
        {
            self.verified_destination = None;
            self.checked = None;
            self.last_observed = None;
            self.unanswered = 0;
            self.echo_network = self.echo_network.wrapping_add(1);
            if !port.bind_relay(addr, self.route) && !self.next_destination() {
                return self.retire(control, queue);
            }
        }
        // Initial discovery is bounded. Once verified, keep this port owned
        // by the driver so traversal waits for proof instead of racing a new offer.
        if self.verified_destination.is_none() && self.unanswered >= 3 && !self.next_destination() {
            return self.retire(control, queue);
        }
        if let (Some(addr), Some(port)) = (self.relay, &mut self.port) {
            if self.verified_destination.is_none() && self.unanswered > 0 {
                port.retry_source();
            }
            // Port replacement always withdraws the grant first.
            self.unanswered = self.unanswered.saturating_add(1);
            let now = now();
            if self.unanswered == 1
                && self.checked.is_some_and(|at| at.elapsed() < size_recheck)
                && control.data_path(now) == Some(addr)
            {
                control.begin_echo(addr, self.echo_network, now, |wire| port.send(addr, wire));
            } else {
                if self.checked.is_some() && self.unanswered == 2 {
                    port.missed_check();
                    crate::traversal_event!(
                        "relay UDP check missed relay={addr} observed={:?}, rechecking over same port",
                        self.last_observed
                    );
                }
                control
                    .begin_size_check(addr, self.echo_network, now, |wire| port.send(addr, wire));
            }
        }
        Ok(())
    }

    pub(super) async fn recv(&mut self) -> Option<Event> {
        if let Some(lookup) = &mut self.lookup {
            let mut destinations = lookup.await;
            destinations.sort_by_key(|addr| Some(*addr) != self.verified_destination);
            self.remaining = destinations.into_iter();
            crate::traversal_event!("relay UDP destinations {:?}", self.remaining.as_slice());
            self.lookup = None;
            return self.next_destination().then_some(Event::Resolved);
        }
        std::future::poll_fn(|cx| self.port.as_mut().unwrap().poll_recv(cx))
            .await
            .map(Event::Datagram)
    }

    pub(super) fn receive(
        &mut self,
        control: &mut Control,
        (source, wire): (SocketAddr, Vec<u8>),
    ) -> Option<Bytes> {
        if source != self.relay? {
            return None;
        }
        let now = now();
        let port = self.port.as_ref()?;
        if wire.first() == Some(&0x10) {
            if self.checked.is_none() || control.data_path(now)? != source {
                return None;
            }
            return control.open_udp(&wire, now).map(Bytes::from);
        }
        if self.unanswered > 1 && wire.len() != MAX_PACKET_LEN + 32 {
            return None;
        }
        let observed = control.receive_echo(source, self.echo_network, &wire, now, |proof| {
            port.send(source, proof);
        })?;
        if control.data_path(now) == Some(source) {
            if wire.len() == MAX_PACKET_LEN + 32 {
                if self.checked.is_none() || self.unanswered > 1 {
                    crate::traversal_event!(
                        "relay UDP size check passed relay={source} observed={observed} bytes={}",
                        wire.len()
                    );
                }
                self.verified_destination = Some(source);
                self.checked = Some(Instant::now());
            }
            self.unanswered = 0;
            self.last_observed = Some(observed);
            port.reflected(observed);
            self.acknowledge();
        }
        None
    }

    pub(super) fn send(&self, control: &mut Control, bytes: &[u8]) -> bool {
        let (Some(to), Some(port)) = (self.relay, &self.port) else {
            return false;
        };
        let now = now();
        if self.checked.is_none() || self.unanswered > 1 || control.data_path(now) != Some(to) {
            return false;
        }
        control
            .queue_udp(bytes, now)
            .and_then(|pending| control.send_udp(pending, now, |wire| port.send(to, wire)))
            .unwrap_or(false)
    }
}
