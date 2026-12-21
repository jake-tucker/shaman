//! Optional per-owner carrier. Only the socket driver owns the control,
//! grant and port. QUIC continues to see the original bounded queues.
use super::*;
use shaman_relay_protocol::v3::{
    Credentials, FULL_UDP_LEN, PING_ALLOW_UDP, PING_PREFER_FRAMED, UDP_DATA,
};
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
    /// UDP is no longer eligible for local sends on this leg.
    #[cfg(feature = "test-support")]
    fn framed_send_selected(&self) {}
    /// The return-path preference was queued for the relay.
    #[cfg(feature = "test-support")]
    fn framed_return_requested(&self) {}
    /// The relay processed our request to return data over the stream.
    #[cfg(feature = "test-support")]
    fn framed_return_confirmed(&self) {}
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
    fn suspend_reflection(&self) {}
    /// Called only during loss. A shared endpoint can distinguish application
    /// traffic on its primary path from QUIC maintenance and standby packets.
    fn application_active(&self) -> bool {
        true
    }
    /// A verified echo from a granted destination. A short echo proves
    /// reachability but cannot establish that a QUIC datagram fits.
    fn checked_echo(&self, _relay: SocketAddr, _observed: SocketAddr, _full_size: bool) {}
    /// A full-size request left the port, but the discovery round
    /// finished without a reply. A failed local send gives no evidence.
    fn unanswered(&self, _relay: SocketAddr) {}
    /// True when this port can also send and receive UDP on another IP family
    /// (for example a dual-stack `[::]` socket) for secondary-family reflection.
    fn supports_family(&self, _addr: SocketAddr) -> bool {
        false
    }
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
    viewers: tokio::sync::watch::Sender<usize>,
}

pub(super) fn channel(address: &str) -> (PacketCarrier, Changes) {
    let (tx, rx) = mpsc::channel(1);
    (
        PacketCarrier {
            secure: address.starts_with("https://"),
            tx,
            viewers: Default::default(),
        },
        rx,
    )
}

impl PacketCarrier {
    pub(super) fn viewers(&self) -> tokio::sync::watch::Receiver<usize> {
        self.viewers.subscribe()
    }

    /// Keep recovery eligible while a viewer needs this primary relay,
    /// even if the subscription has no new output. Dropping cancels demand.
    pub fn watch_udp(&self) -> impl Drop + use<> {
        struct Viewer(tokio::sync::watch::Sender<usize>);
        impl Drop for Viewer {
            fn drop(&mut self) {
                self.0.send_modify(|n| *n -= 1);
            }
        }
        self.viewers.send_modify(|n| *n += 1);
        Viewer(self.viewers.clone())
    }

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

const INITIAL_CHECKS: u8 = 3;

/// A relay acknowledged framed returns after a verified UDP check failed.
/// This is a local transport hint. Only QUIC can confirm peer progress.
pub struct FramedFallback {
    round: std::sync::Weak<()>,
    expires: u64,
}

impl FramedFallback {
    /// Replacing the port or grant, restoring UDP or ending this round
    /// invalidates even a notification already queued at the scheduler.
    pub fn is_current(&self) -> bool {
        self.round.strong_count() != 0 && now() < self.expires
    }
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Unbound,
    Discovering {
        sent: u8,
        wrote: bool,
    },
    Verified {
        sized: Instant,
        pending: bool,
    },
    Rechecking {
        deadline: Instant,
        delay: Duration,
        wrote: bool,
        fallback_round: Option<Arc<()>>,
    },
    Cooling,
    Idle,
}

#[derive(Default)]
pub(super) struct Path {
    port: Option<Box<dyn PacketPort>>,
    relay: Option<SocketAddr>,
    lookup: Option<futures_util::future::BoxFuture<'static, Vec<SocketAddr>>>,
    route: [u8; 11],
    remaining: std::vec::IntoIter<SocketAddr>,
    ready: Option<oneshot::Sender<bool>>,
    phase: Phase,
    activity: bool,
    destinations: Vec<SocketAddr>,
    echo_network: u64,
    // Retry eligibility can survive rotation at the same destination.
    // Only Phase::Verified proves this grant and binding.
    verified_destination: Option<SocketAddr>,
    // Correlate a missed check with the local probe offer when several
    // connections share the same relay destination.
    last_observed: Option<SocketAddr>,
    grant_expires: u64,
    #[cfg(feature = "test-support")]
    grant_serial: u64,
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

    #[cfg(feature = "test-support")]
    pub(super) fn framed_return_port(&self, id: u64) -> Option<&dyn PacketPort> {
        self.port.as_deref().filter(|_| id == PING_PREFER_FRAMED)
    }

    pub(super) fn retire(&mut self, control: &mut Control, queue: &mpsc::Sender<S>) -> Result<()> {
        if let Some(addr) = self.relay {
            crate::traversal_event!(
                "relay UDP retired relay={addr} observed={:?} phase={:?}",
                self.last_observed,
                self.phase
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
            // ReturnPath orders the withdrawal barrier after any outstanding ping.
            return Ok(());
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
        if self.verified()
            && let Some(port) = &self.port
        {
            port.suspend_reflection();
        }
        self.relay = None;
        self.route = grant.route.0;
        self.grant_expires = grant.expires_unix_seconds.get();
        #[cfg(feature = "test-support")]
        {
            self.grant_serial = grant.serial.get();
        }
        self.remaining = Default::default();
        self.phase = Phase::Unbound;
        self.activity = false;
        self.last_observed = None;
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

    fn bind(&mut self, addr: SocketAddr) -> bool {
        self.echo_network = self.echo_network.wrapping_add(1);
        if !self
            .port
            .as_mut()
            .is_some_and(|p| p.bind_relay(addr, self.route))
        {
            return false;
        }
        self.relay = Some(addr);
        self.phase = Phase::Discovering {
            sent: 0,
            wrote: false,
        };
        true
    }

    fn next_destination(&mut self) -> bool {
        while let Some(addr) = self.remaining.next() {
            if self.bind(addr) {
                return true;
            }
        }
        false
    }

    pub(super) fn rekey_time(&self) -> u64 {
        #[cfg(feature = "test-support")]
        if let Some(port) = &self.port
            && port.poll_before_expiry(self.grant_serial)
        {
            return self.grant_expires - 1;
        }
        now()
    }

    pub(super) fn receiving(&self) -> bool {
        self.lookup.is_some() || self.enabled()
    }

    pub(super) fn enabled(&self) -> bool {
        self.relay.is_some() && self.port.is_some()
    }

    pub(super) fn idle(&self) -> bool {
        matches!(self.phase, Phase::Idle)
    }

    pub(super) fn traffic(&mut self) {
        if !self.verified() && self.verified_destination.is_some() && !self.activity {
            self.activity = self
                .port
                .as_ref()
                .is_some_and(|port| port.application_active());
        }
    }

    pub(super) fn should_resume(&self, viewing: bool) -> bool {
        self.idle() && (viewing || self.activity)
    }

    pub(super) fn resume(&mut self, control: &mut Control, queue: &mpsc::Sender<S>) -> Result<()> {
        self.activity = false;
        self.phase = Phase::Unbound;
        control.stage_udp(true)?;
        queue_control(
            control,
            queue,
            S::Offer {
                formats: control.formats(),
            },
        )
    }

    pub(super) fn verified(&self) -> bool {
        matches!(self.phase, Phase::Verified { .. })
    }

    fn framed_fallback(&self) -> Option<FramedFallback> {
        let Phase::Rechecking {
            fallback_round: Some(round),
            ..
        } = &self.phase
        else {
            return None;
        };
        Some(FramedFallback {
            round: Arc::downgrade(round),
            expires: self.grant_expires,
        })
    }

    pub(super) fn source_live(&self) -> bool {
        self.port.as_ref().is_some_and(|port| !port.source_lost())
    }

    fn begin_round(&mut self, interval: Duration) {
        self.echo_network = self.echo_network.wrapping_add(1);
        self.phase = Phase::Rechecking {
            // Rotation and cooling can also start a round. Only a missed
            // check on a verified leg changed the transport under QUIC.
            fallback_round: self.verified().then(|| Arc::new(())),
            deadline: Instant::now() + 8 * interval,
            delay: interval,
            wrote: false,
        };
    }

    fn record_miss(&self, wrote: bool) {
        if wrote && let (Some(port), Some(relay)) = (&self.port, self.relay) {
            port.unanswered(relay);
        }
    }

    // Give the last working binding the whole round before rebinding. DNS
    // supplies at most one other family. Every bind rechecks local policy.
    fn finish_round(
        &mut self,
        viewing: bool,
        control: &mut Control,
        queue: &mpsc::Sender<S>,
    ) -> Result<()> {
        let Some(previous) = self.verified_destination else {
            return self.retire(control, queue);
        };
        if self.relay != Some(previous) && !self.bind(previous) {
            return self.retire(control, queue);
        }
        self.echo_network = self.echo_network.wrapping_add(1);
        let active = std::mem::take(&mut self.activity);
        if active || viewing {
            self.phase = Phase::Cooling;
        } else {
            // Release keys and the relay's rotation timer, retaining only
            // the local port and the address to prefer on the next grant.
            self.phase = Phase::Idle;
            self.relay = None;
            if let Some(format) = control.selected() {
                queue_control(control, queue, S::Withdraw { format })?;
            }
        }
        Ok(())
    }

    pub(super) fn delay(&self, interval: Duration) -> Duration {
        match self.phase {
            Phase::Rechecking {
                deadline, delay, ..
            } => delay.min(deadline.saturating_duration_since(Instant::now())),
            Phase::Cooling => 8 * interval,
            _ => interval,
        }
    }

    pub(super) fn check(
        &mut self,
        control: &mut Control,
        queue: &mpsc::Sender<S>,
        timings: UdpTimings,
        viewing: bool,
    ) -> Result<()> {
        if self.verified_destination.is_some()
            && let (Some(addr), Some(port)) = (self.relay, &mut self.port)
            && port.source_lost()
        {
            port.suspend_reflection();
            self.last_observed = None;
            self.verified_destination = None;
            self.remaining = self
                .destinations
                .iter()
                .copied()
                .filter(|a| *a != addr)
                .collect::<Vec<_>>()
                .into_iter();
            if !self.bind(addr) && !self.next_destination() {
                return self.retire(control, queue);
            }
        }
        match self.phase {
            Phase::Verified { pending: true, .. } => {
                if let Some(port) = &self.port {
                    port.suspend_reflection();
                }
                crate::traversal_event!(
                    "relay UDP check missed relay={:?} observed={:?}",
                    self.relay,
                    self.last_observed.take()
                );
                self.begin_round(timings.interval);
                #[cfg(feature = "test-support")]
                if let Some(port) = &self.port {
                    port.framed_send_selected();
                }
            }
            Phase::Rechecking {
                deadline, wrote, ..
            } if Instant::now() >= deadline => {
                self.record_miss(wrote);
                if let Some(other) = self
                    .destinations
                    .iter()
                    .copied()
                    .find(|a| Some(*a) != self.relay)
                {
                    if !self.bind(other) {
                        // A failed open may have detached the original transport.
                        self.relay = None;
                        return self.finish_round(viewing, control, queue);
                    }
                } else {
                    return self.finish_round(viewing, control, queue);
                }
            }
            Phase::Discovering {
                sent: INITIAL_CHECKS,
                wrote,
            } => {
                self.record_miss(wrote);
                if self.verified_destination.is_none() {
                    if !self.next_destination() {
                        return self.retire(control, queue);
                    }
                } else if self.relay == self.verified_destination {
                    // Rotation tried the available sources under the fresh grant.
                    self.begin_round(timings.interval);
                } else {
                    return self.finish_round(viewing, control, queue);
                }
            }
            Phase::Cooling => self.begin_round(timings.interval),
            _ => {}
        }
        let (Some(addr), Some(port)) = (self.relay, &mut self.port) else {
            return Ok(());
        };
        let now = now();
        match &mut self.phase {
            Phase::Discovering { sent, .. } => {
                if *sent > 0 {
                    port.retry_source();
                }
                *sent += 1;
            }
            Phase::Verified { sized, pending } => {
                *pending = true;
                if sized.elapsed() < timings.size_recheck && control.data_path(now) == Some(addr) {
                    control.begin_echo(addr, self.echo_network, now, |wire| port.send(addr, wire));
                    self.begin_secondary_reflect(control, now);
                    return Ok(());
                }
            }
            Phase::Rechecking { delay, .. } => *delay = (*delay * 2).min(Duration::from_secs(4)),
            Phase::Unbound | Phase::Cooling | Phase::Idle => return Ok(()),
        }
        let sent =
            control.begin_size_check(addr, self.echo_network, now, |wire| port.send(addr, wire));
        if let Phase::Discovering { wrote, .. } | Phase::Rechecking { wrote, .. } = &mut self.phase
        {
            *wrote |= sent == Some(true);
        }
        if self.verified() {
            self.begin_secondary_reflect(control, now);
        }
        Ok(())
    }

    fn secondary_relay(&self) -> Option<SocketAddr> {
        let primary = self.relay?;
        self.destinations
            .iter()
            .copied()
            .find(|addr| addr.is_ipv4() != primary.is_ipv4())
    }

    fn begin_secondary_reflect(&self, control: &mut Control, now: u64) {
        let (Some(secondary), Some(port)) = (self.secondary_relay(), &self.port) else {
            return;
        };
        if port.supports_family(secondary) {
            control.begin_reflect_echo(secondary, self.echo_network, now, |wire| {
                port.send(secondary, wire)
            });
        }
    }

    pub(super) async fn recv(&mut self) -> Option<Event> {
        if let Some(lookup) = &mut self.lookup {
            let mut destinations = lookup.await;
            destinations.sort_by_key(|addr| Some(*addr) != self.verified_destination);
            if self
                .verified_destination
                .is_some_and(|a| !destinations.contains(&a))
            {
                self.verified_destination = None;
            }
            self.destinations.clone_from(&destinations);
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
        let primary = self.relay?;
        let now = now();
        let port = self.port.as_ref()?;
        if source != primary {
            if self.secondary_relay() == Some(source)
                && wire.first() != Some(&UDP_DATA)
                && let Some(observed) =
                    control.receive_echo(source, self.echo_network, &wire, now, |proof| {
                        port.send(source, proof);
                    })
            {
                port.checked_echo(source, observed, wire.len() == FULL_UDP_LEN);
            }
            return None;
        }
        if wire.first() == Some(&UDP_DATA) {
            if !self.verified() || control.data_path(now)? != source {
                return None;
            }
            return control.open_udp(&wire, now).map(Bytes::from);
        }
        if !self.verified() && wire.len() != FULL_UDP_LEN {
            return None;
        }
        let observed = control.receive_echo(source, self.echo_network, &wire, now, |proof| {
            port.send(source, proof);
        })?;
        if control.data_path(now) == Some(source) {
            let was_verified = self.verified();
            let sized = if wire.len() == FULL_UDP_LEN {
                if !was_verified {
                    crate::traversal_event!(
                        "relay UDP size check passed relay={source} observed={observed} bytes={}",
                        wire.len()
                    );
                }
                self.verified_destination = Some(source);
                Instant::now()
            } else if let Phase::Verified { sized, .. } = self.phase {
                sized
            } else {
                return None;
            };
            self.activity = false;
            self.phase = Phase::Verified {
                sized,
                pending: false,
            };
            self.last_observed = Some(observed);
            port.checked_echo(source, observed, wire.len() == FULL_UDP_LEN);
            if !was_verified {
                self.begin_secondary_reflect(control, now);
            }
            self.acknowledge();
        }
        None
    }

    pub(super) fn send(&self, control: &mut Control, bytes: &[u8]) -> bool {
        let (Some(to), Some(port)) = (self.relay, &self.port) else {
            return false;
        };
        let now = now();
        if !self.verified() || control.data_path(now) != Some(to) {
            return false;
        }
        control
            .queue_udp(bytes, now)
            .and_then(|pending| control.send_udp(pending, now, |wire| port.send(to, wire)))
            .unwrap_or(false)
    }
}

/// One outstanding endpoint ping across port changes. Coalesce preferences
/// while waiting, but never let a hint's pong acknowledge a withdrawal.
#[derive(Default)]
pub(super) struct ReturnPath {
    pending: Option<ReturnRequest>,
    framed: bool,
}

pub(super) enum ReturnRequest {
    Withdraw,
    PreferFramed(Option<FramedFallback>),
    AllowUdp,
}

impl ReturnRequest {
    fn id(&self) -> u64 {
        match self {
            Self::Withdraw => 1,
            Self::PreferFramed(_) => PING_PREFER_FRAMED,
            Self::AllowUdp => PING_ALLOW_UDP,
        }
    }
}

impl ReturnPath {
    pub(super) fn update(
        &mut self,
        path: &Path,
        control: &mut Control,
        queue: &mpsc::Sender<S>,
    ) -> Result<()> {
        if self.pending.is_some() {
            return Ok(());
        }
        let request = if path.port.is_none() && path.ready.is_some() {
            ReturnRequest::Withdraw
        } else if path.verified_destination.is_some() && !path.verified() && !self.framed {
            self.framed = true;
            ReturnRequest::PreferFramed(path.framed_fallback())
        } else if path.verified() && self.framed {
            self.framed = false;
            ReturnRequest::AllowUdp
        } else {
            return Ok(());
        };
        let id = request.id();
        queue_control(control, queue, S::Ping { id })?;
        self.pending = Some(request);
        #[cfg(feature = "test-support")]
        if let Some(port) = path.framed_return_port(id) {
            port.framed_return_requested();
        }
        Ok(())
    }

    pub(super) fn pong(&mut self, id: u64) -> Option<ReturnRequest> {
        self.pending.take_if(|request| request.id() == id)
    }
}
