//! One rendezvous per active pairing on this network. The packet owner
//! supplies live connection/work permission, drives tick and dispatches
//! demultiplexed arrivals. No task, persistent way or route change here.
use super::*;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use shaman_identity::Fingerprint;
use shaman_pairing::traversal_event;
use shaman_pairing::{
    DirectAddressPolicy,
    probes::{LIFETIME_MS, ProbeAnswer, ProbeOffer},
};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(LIFETIME_MS as u64);
const PACE: Duration = Duration::from_millis(250);
const ROUNDS: usize = 12;

/// The wire bounds remain fixed even when a test shortens the timers.
#[derive(Clone, Copy)]
pub struct ProbeTimings {
    pub window: Duration,
    pub pace: Duration,
    pub rounds: usize,
    pub readiness_retry: Duration,
    pub exchange_retry: Duration,
    pub punch_retry: [Duration; 4],
    pub reflection_ttl: Duration,
}

impl ProbeTimings {
    pub(crate) fn valid(&self) -> bool {
        !(self.window.is_zero()
            || self.window > WINDOW
            || !self.window.subsec_nanos().is_multiple_of(1_000_000)
            || self.pace.is_zero()
            || self.pace > WINDOW
            || !(1..=ROUNDS).contains(&self.rounds)
            || self.reflection_ttl.is_zero()
            || self.readiness_retry.is_zero()
            || self.exchange_retry.is_zero()
            || self.punch_retry.iter().any(Duration::is_zero))
    }
}

impl Default for ProbeTimings {
    fn default() -> Self {
        Self {
            window: WINDOW,
            pace: PACE,
            rounds: ROUNDS,
            readiness_retry: Duration::from_secs(2),
            exchange_retry: Duration::from_secs(5),
            punch_retry: [10, 30, 60, 300].map(Duration::from_secs),
            reflection_ttl: Duration::from_secs(10),
        }
    }
}

/// Linear proof of reflection. Does not keep a port or admission alive.
pub struct Reflection {
    // The local source of the authenticated exchange. The public observation
    // may be translated and must never be used for source selection.
    pub(in crate::packet) source: Option<PinnedSource>,
    observed: SocketAddr,
    recorded_at: Instant,
    binding: Weak<Binding>,
    socket: Weak<UdpSocket>,
    admission: Weak<()>,
    network: Weak<()>,
}

impl Port {
    pub fn receive_reflection(
        &self,
        control: &mut Control,
        packet: &Received,
        relay_time: u64,
        now: Instant,
    ) -> Option<Reflection> {
        let observed = self.receive_echo(control, packet, relay_time)?;
        if !eligible(observed) {
            return None;
        }
        self.reflected(observed, now)
    }

    /// Synthetic reflector for cross-crate listener tests.
    #[cfg(feature = "test-support")]
    pub fn test_reflection(&self, observed: SocketAddr, now: Instant) -> Option<Reflection> {
        if !eligible(observed) {
            return None;
        }
        self.reflected(observed, now)
    }

    pub(in crate::packet) fn reflected(
        &self,
        observed: SocketAddr,
        now: Instant,
    ) -> Option<Reflection> {
        let access = self.binding.access.lock().unwrap();
        let admission = access.as_ref()?.direct.as_ref()?;
        (self.binding.supports_addr(observed)).then(|| Reflection {
            source: None,
            observed,
            recorded_at: now,
            binding: Arc::downgrade(&self.binding),
            socket: Arc::downgrade(&self.socket),
            admission: Arc::downgrade(admission),
            network: self.network.clone(),
        })
    }
}

pub(in crate::packet) fn eligible(addr: SocketAddr) -> bool {
    !virtual_remote(addr) && DirectAddressPolicy::STANDARD.normalize_socket_addr(addr) == Ok(addr)
}

#[derive(Debug)]
pub(crate) enum ProbeError {
    Unavailable,
    Denied,
}

impl Reflection {
    pub(in crate::packet) fn is_ipv4(&self) -> bool {
        self.observed.is_ipv4()
    }

    pub(in crate::packet) fn accepts(&self, offer: &ProbeOffer) -> bool {
        let target = if self.observed.is_ipv4() {
            offer.ipv4.map(SocketAddr::V4)
        } else {
            offer.ipv6.map(SocketAddr::V6)
        };
        target.is_some_and(|addr| self.permitted(addr, None).is_ok())
    }

    fn fresh(&self, now: Instant, ttl: Duration) -> bool {
        now.checked_duration_since(self.recorded_at)
            .is_some_and(|age| age < ttl)
            && self.admission.upgrade().is_some()
            && self.source.as_ref().is_none_or(PinnedSource::is_live)
    }

    // Keep the same lock as network and listener cuts through the write.
    fn permitted(&self, target: SocketAddr, send: Option<&[u8]>) -> Result<(), ProbeError> {
        use ProbeError::{Denied, Unavailable};
        let binding = self.binding.upgrade().ok_or(Unavailable)?;
        let access = binding.access.lock().unwrap();
        self.admission.upgrade().ok_or(Unavailable)?;
        if self.source.as_ref().is_some_and(|s| !s.is_live()) {
            return Err(Unavailable);
        }
        let access = access.as_ref().ok_or(Unavailable)?;
        if access.direct.is_none()
            || self.observed.is_ipv4() != target.is_ipv4()
            || !binding.supports_addr(target)
        {
            return Err(Unavailable);
        }
        if !binding.permitted(access, Kind::Probe, target)
            || !binding.permitted(access, Kind::Quic, target)
        {
            return Err(Denied);
        }
        if let Some(bytes) = send {
            binding
                .send_from(
                    self.socket.upgrade().ok_or(Unavailable)?.as_ref(),
                    self.source.as_ref(),
                    target,
                    bytes,
                )
                .inspect_err(|error| {
                    traversal_event!("probe send failed remote={target} error={error}")
                })
                .map_err(|_| Unavailable)?;
        }
        Ok(())
    }
}

pub struct Probes {
    client: Fingerprint,
    server: Fingerprint,
    network: Weak<()>,
    live: Box<dyn Fn() -> bool + Send + Sync>,
    retry: Option<Instant>,
    next_offer: Option<Instant>,
    sockets: Vec<Reflection>,
    timings: ProbeTimings,
    pending: Option<(ProbeOffer, Instant)>,
    running: Option<Attempt>,
    responder: Option<u64>,
    pub(in crate::packet) dispatch: Option<mpsc::Sender<Received>>,
    pub(crate) ready: Arc<tokio::sync::Notify>,

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::packet) loopback: bool,
}

struct Attempt {
    started: Instant,
    role: &'static str,
    deadline: Instant,
    permitted: Box<dyn Fn() -> bool + Send + Sync>,
    tx: hmac::Key,
    rx: hmac::Key,
    paths: Vec<Path>,
    next: Instant,
    round: usize,
}

// Emit one summary even if a network change drops the future mid-attempt.
// Never log packet contents or per-round nonces.
impl Drop for Attempt {
    fn drop(&mut self) {
        for path in &self.paths {
            traversal_event!(
                "{} probe summary remote={} elapsed_ms={} rounds={} sent={} received={} auth_failed={} authenticated={} replies_sent={} return_verified={}",
                self.role,
                path.remote,
                self.started.elapsed().as_millis(),
                self.round,
                path.sent_count,
                path.received,
                path.auth_failed,
                path.authenticated,
                path.replies_sent,
                path.verified
            );
        }
    }
}

struct Path {
    sent_count: usize,
    received: usize,
    auth_failed: usize,
    authenticated: usize,
    replies_sent: usize,
    index: usize,
    remote: SocketAddr,
    sent: [Option<[u8; 16]>; ROUNDS],
    answered: [bool; ROUNDS],
    next_reply: Instant,
    deferred: Option<(usize, [u8; 16])>,
    verified: bool,
}

impl SharedSockets {
    /// Keep this owner across attempts for the same pair. Recreate only
    /// after invalidation. The predicate must include cancellation, removal,
    /// active work and listener/route generation, and must never block.
    pub fn probes(
        &self,
        client: Fingerprint,
        server: Fingerprint,
        live: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Probes {
        Probes {
            client,
            server,
            network: Arc::downgrade(&self.network),
            live: Box::new(live),
            retry: None,
            next_offer: None,
            sockets: vec![],
            pending: None,
            running: None,
            responder: None,
            dispatch: None,
            ready: Arc::default(),
            timings: ProbeTimings::default(),
            #[cfg(any(test, feature = "test-support"))]
            loopback: false,
        }
    }
}

impl Probes {
    /// Configure before staging. Windows must be representable on the wire.
    pub fn with_timings(mut self, timings: ProbeTimings) -> Option<Self> {
        if !self.sockets.is_empty() || self.retry.is_some() || !timings.valid() {
            return None;
        }
        self.timings = timings;
        Some(self)
    }

    pub(crate) fn expires(&self) -> Option<Instant> {
        self.sockets
            .iter()
            .filter_map(|s| s.recorded_at.checked_add(self.timings.reflection_ttl))
            .min()
    }

    pub fn window(&self) -> Duration {
        self.timings.window
    }

    /// Use the actual bound loopback address as a synthetic observation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stage_test_loopback(&mut self, port: &Port, now: Instant) -> bool {
        let Ok(addr) = port.socket.local_addr() else {
            return false;
        };
        self.stage_test_alias(port, addr, now)
    }

    /// A loopback forwarder stands in for the tuple observed beyond a test NAT.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stage_test_alias(&mut self, port: &Port, addr: SocketAddr, now: Instant) -> bool {
        if !port
            .socket
            .local_addr()
            .is_ok_and(|local| local.ip().is_loopback())
            || !addr.ip().is_loopback()
        {
            return false;
        }
        let Some(socket) = port.reflected(addr, now) else {
            return false;
        };
        if !self.stage(socket, now) {
            return false;
        }
        self.loopback = true;
        true
    }

    pub fn matches(&self, client: Fingerprint, server: Fingerprint) -> bool {
        self.client == client && self.server == server
    }

    pub(crate) fn bind_responder(&mut self, routes: &PacketRoutes) -> Option<()> {
        if self.responder.is_some() || self.running.is_some() {
            return None;
        }
        self.responder = Some(routes.binding()?.epoch);
        Some(())
    }

    /// Consume one matching response only on the endpoint that received it.
    pub(crate) fn claim(&mut self, tuple: noq::FourTuple, now: Instant) -> Option<RouteOwner> {
        let remote = SocketAddr::new(tuple.remote().ip().to_canonical(), tuple.remote().port());
        if self.current(now)
            && let Some(path) = self.running.as_ref().and_then(|attempt| {
                attempt
                    .paths
                    .iter()
                    .find(|p| p.remote == remote && p.verified)
            })
        {
            // A different local destination must neither consume the
            // verified return nor bypass punched-path policy as direct.
            if self.sockets[path.index].source.as_ref().is_some_and(|s| {
                !s.matches_destination(tuple.local_ip().map(|ip| ip.to_canonical()))
            }) {
                return None;
            }
            self.cancel();
            self.retry = None;
            return Some(RouteOwner::PunchedDirect);
        }
        Some(RouteOwner::Direct)
    }

    pub(crate) fn withdraw(&mut self) {
        self.cancel();
        self.live = Box::new(|| false);
        self.ready.notify_one();
    }

    pub fn cancel(&mut self) {
        self.sockets.clear();
        self.pending = None;
        self.running = None;
    }

    fn current(&mut self, now: Instant) -> bool {
        if !self.live()
            || self
                .pending
                .as_ref()
                .is_some_and(|(_, started)| now >= *started + self.timings.window)
            || self
                .sockets
                .iter()
                .any(|s| !s.fresh(now, self.timings.reflection_ttl))
            || self.running.as_ref().is_some_and(|a| {
                now >= a.deadline
                    || !(a.permitted)()
                    || a.paths
                        .iter()
                        .any(|p| self.sockets[p.index].permitted(p.remote, None).is_err())
            })
        {
            self.cancel();
            return false;
        }
        true
    }

    pub fn stage(&mut self, socket: Reflection, now: Instant) -> bool {
        self.current(now);
        if !self.live()
            || !socket.network.ptr_eq(&self.network)
            || !socket.fresh(now, self.timings.reflection_ttl)
            || self.retry.is_some_and(|at| now < at)
            || self.pending.is_some()
            || self.running.is_some()
            || self
                .sockets
                .iter()
                .any(|s| s.observed.is_ipv4() == socket.observed.is_ipv4())
        {
            return false;
        }
        self.sockets.push(socket);
        self.ready.notify_one();
        true
    }

    fn offer(&mut self, attempt: [u8; 16], now: Instant) -> Option<ProbeOffer> {
        if !self.current(now)
            || self.sockets.is_empty()
            || self.pending.is_some()
            || self.running.is_some()
            || self.retry.is_some_and(|at| now < at)
            || attempt == [0; 16]
        {
            return None;
        }
        let mut offer = ProbeOffer {
            attempt,
            ready: true,
            lifetime_ms: self.timings.window.as_millis() as u16,
            ..Default::default()
        };
        for s in &self.sockets {
            match s.observed {
                SocketAddr::V4(ip) => offer.ipv4 = Some(ip),
                SocketAddr::V6(ip) => offer.ipv6 = Some(ip),
            }
        }
        Some(offer)
    }

    pub(crate) fn begin(&mut self, now: Instant) -> Option<ProbeOffer> {
        let mut attempt = [0; 16];
        SystemRandom::new().fill(&mut attempt).ok()?;
        let offer = self.offer(attempt, now)?;
        self.pending = Some((offer.clone(), now));
        Some(offer)
    }

    /// Called only by the enrolled listener route on this connection.
    pub fn accept(
        &mut self,
        request: ProbeOffer,
        now: Instant,
        permitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Option<ProbeAnswer> {
        if !permitted() || self.next_offer.is_some_and(|at| now < at) || !self.valid(&request) {
            return None;
        }
        let mut answer = ProbeAnswer::default();
        SystemRandom::new().fill(&mut answer.secret).ok()?;
        answer.offer = self.offer(request.attempt, now)?;
        self.start(&request, &answer, None, now, permitted).ok()?;
        Some(answer)
    }

    pub(crate) fn finish(&mut self, answer: ProbeAnswer, now: Instant) -> Result<(), ProbeError> {
        if !self.current(now)
            || !self.valid(&answer.offer)
            || self
                .pending
                .as_ref()
                .is_none_or(|(o, _)| o.attempt != answer.offer.attempt)
        {
            return Err(ProbeError::Unavailable);
        }
        let (request, started) = self.pending.take().unwrap();
        self.start(&request, &answer, Some(started), now, || true)
    }

    pub(in crate::packet) fn occupied(&mut self, now: Instant) -> bool {
        self.current(now);
        !self.sockets.is_empty() || self.next_offer.is_some_and(|until| now < until)
    }

    fn valid(&self, o: &ProbeOffer) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let loopback = self.loopback;
        #[cfg(not(any(test, feature = "test-support")))]
        let loopback = false;
        Self::valid_offer(o, loopback)
    }

    pub(in crate::packet) fn valid_offer(o: &ProbeOffer, loopback: bool) -> bool {
        o.ready
            && (1..=LIFETIME_MS).contains(&o.lifetime_ms)
            && o.attempt != [0; 16]
            && (o.ipv4.is_some() || o.ipv6.is_some())
            && [o.ipv4.map(SocketAddr::V4), o.ipv6.map(SocketAddr::V6)]
                .into_iter()
                .flatten()
                .all(|addr| (loopback && addr.ip().is_loopback()) || eligible(addr))
    }

    fn start(
        &mut self,
        request: &ProbeOffer,
        answer: &ProbeAnswer,
        initiated_at: Option<Instant>,
        now: Instant,
        permitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(), ProbeError> {
        // Time spent awaiting the answer counts against the shorter window.
        let client = initiated_at.is_some();
        let lifetime = request.lifetime_ms.min(answer.offer.lifetime_ms);
        let deadline = initiated_at.unwrap_or(now) + Duration::from_millis(lifetime.into());
        let remote = if client { &answer.offer } else { request };
        if now >= deadline || answer.secret == [0; 32] {
            if client {
                self.cancel();
            }
            return Err(ProbeError::Unavailable);
        }
        let mut paths = vec![];
        let mut denied = false;
        let mut unavailable = false;
        for (index, s) in self.sockets.iter().enumerate() {
            let target = if s.observed.is_ipv4() {
                remote.ipv4.map(SocketAddr::V4)
            } else {
                remote.ipv6.map(SocketAddr::V6)
            };
            if let Some(remote) = target
                && self
                    .responder
                    .is_none_or(|epoch| s.binding.upgrade().is_some_and(|b| b.epoch == epoch))
            {
                match s.permitted(remote, None) {
                    Ok(()) => {}
                    Err(ProbeError::Denied) => {
                        denied = true;
                        continue;
                    }
                    Err(ProbeError::Unavailable) => {
                        unavailable = true;
                        continue;
                    }
                }
                paths.push(Path {
                    sent_count: 0,
                    received: 0,
                    auth_failed: 0,
                    authenticated: 0,
                    replies_sent: 0,
                    index,
                    remote,
                    sent: [None; ROUNDS],
                    answered: [false; ROUNDS],
                    next_reply: now,
                    deferred: None,
                    verified: false,
                });
            }
        }
        let role = if client { "client" } else { "server" };
        traversal_event!(
            "{role} probe start client={} server={} peer_v4={:?} peer_v6={:?} usable_paths={} remaining_ms={}",
            self.client.short_hex(),
            self.server.short_hex(),
            remote.ipv4,
            remote.ipv6,
            paths.len(),
            deadline.saturating_duration_since(now).as_millis()
        );
        if paths.is_empty() {
            if client {
                // Only the initiator has disclosed its candidates so far.
                self.cancel();
            }
            return Err(if denied && !unavailable {
                ProbeError::Denied
            } else {
                ProbeError::Unavailable
            });
        }
        let key = |from_client: bool| {
            let root = hmac::Key::new(hmac::HMAC_SHA256, &answer.secret);
            let mut context = hmac::Context::with_key(&root);
            context.update(b"shaman/direct-probes/1");
            context.update(&[u8::from(from_client)]);
            context.update(self.client.as_bytes());
            context.update(self.server.as_bytes());
            context.update(&request.attempt);
            // Canonical client then server order, v4 then v6. Absent
            // candidates use the impossible all-zero address and port.
            for o in [request, &answer.offer] {
                context.update(&o.lifetime_ms.to_be_bytes());
                context.update(&o.ipv4.map_or([0; 4], |a| a.ip().octets()));
                context.update(&o.ipv4.map_or(0, |a| a.port()).to_be_bytes());
                context.update(&o.ipv6.map_or([0; 16], |a| a.ip().octets()));
                context.update(&o.ipv6.map_or(0, |a| a.port()).to_be_bytes());
            }
            hmac::Key::new(hmac::HMAC_SHA256, context.sign().as_ref())
        };
        // Space starts on a reused owner. Only the traversal driver knows
        // how much eligible relay time has passed across fresh owners.
        if client {
            self.retry = Some(now + self.timings.pace);
        } else {
            self.next_offer = Some(now + self.timings.pace);
        }
        self.ready.notify_one();
        if let Some(tx) = &self.dispatch {
            for path in &paths {
                if let Some(binding) = self.sockets[path.index].binding.upgrade()
                    && let Some(access) = binding.access.lock().unwrap().as_mut()
                {
                    access.probes.retain(|(_, weak)| {
                        weak.upgrade().is_some_and(|old| !old.same_channel(tx))
                    });
                    access.probes.push((path.remote, tx.downgrade()));
                }
            }
        }
        self.running = Some(Attempt {
            started: now,
            role,
            deadline,
            permitted: Box::new(permitted),
            tx: key(client),
            rx: key(!client),
            paths,
            next: now,
            round: 0,
        });
        Ok(())
    }

    /// Report a missing reply only when the full window elapsed and the
    /// socket actually sent a challenge on a still-permitted path.
    pub(in crate::packet) fn unanswered(&self, now: Instant) -> impl Iterator<Item = IpAddr> {
        self.running
            .iter()
            .filter(move |a| now >= a.deadline && self.live() && (a.permitted)())
            .flat_map(|a| &a.paths)
            .filter(move |path| {
                path.sent_count > 0
                    && !path.verified
                    && self.sockets[path.index]
                        .permitted(path.remote, None)
                        .is_ok()
            })
            .map(|path| path.remote.ip())
    }

    /// Drive once on readiness and at each returned instant. No catch-up
    /// bursts. Expiry also drops unanswered offers and staged reflections.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        if !self.current(now) {
            return None;
        }
        let a = self.running.as_mut()?;
        if now >= a.next && a.round < self.timings.rounds {
            for path in &mut a.paths {
                let mut nonce = [0; 16];
                if SystemRandom::new().fill(&mut nonce).is_err() {
                    continue;
                }
                let wire = packet(&a.tx, path.remote, false, a.round, nonce);
                if self.sockets[path.index]
                    .permitted(path.remote, Some(&wire))
                    .is_ok()
                {
                    path.sent_count += 1;
                    path.sent[a.round] = Some(nonce);
                }
            }
            a.round += 1;
            a.next = now + self.timings.pace;
        }
        Some(if a.round == self.timings.rounds {
            a.deadline
        } else {
            a.next.min(a.deadline)
        })
    }

    /// Bind the validation to the same socket, listener generation and
    /// network even after receive discards the candidate set and keys.
    pub(crate) fn candidate(
        &mut self,
        routes: &PacketRoutes,
        input: &Received,
        now: Instant,
    ) -> Option<(noq::FourTuple, impl Fn() -> bool + use<>)> {
        let binding = routes.binding()?;
        if input.epoch != binding.epoch {
            return None;
        }
        let deadline = self.running.as_ref()?.deadline;
        let admission = binding.access.lock().unwrap().as_ref()?.direct.clone()?;
        let admission = Arc::downgrade(&admission);
        let source = self
            .sockets
            .iter()
            .find(|s| s.observed.is_ipv6() == input.source.is_ipv6())?
            .source
            .clone();
        let remote = self.receive(input, now)?;
        let tuple = noq::FourTuple::new(remote, source.as_ref().map(|s| s.ip));
        let binding = Arc::downgrade(&binding);
        Some((tuple, move || {
            source.as_ref().is_none_or(PinnedSource::is_live)
                && tokio::time::Instant::now().into_std() < deadline
                && binding.upgrade().is_some_and(|b| {
                    b.access.lock().unwrap().as_ref().is_some_and(|a| {
                        admission.upgrade().is_some()
                            && b.permitted(a, Kind::Probe, remote)
                            && b.permitted(a, Kind::Quic, remote)
                    })
                })
        }))
    }

    pub(crate) fn live(&self) -> bool {
        (self.live)() && self.network.upgrade().is_some()
    }

    /// A successful return is only a hint for independent bilateral QUIC
    /// validation. No packet can redirect traffic or grant access.
    pub fn receive(&mut self, input: &Received, now: Instant) -> Option<SocketAddr> {
        if !self.current(now) || input.kind != Kind::Probe {
            return None;
        }
        let a = self.running.as_mut()?;
        let path = a.paths.iter_mut().find(|p| p.remote == input.source)?;
        path.received += 1;
        let socket = &self.sockets[path.index];
        let b: &[u8; 52] = input.bytes.as_slice().try_into().ok()?;
        let round = usize::from(b[3]);
        if socket
            .source
            .as_ref()
            .is_some_and(|s| !s.matches_destination(input.destination))
            || input.epoch != socket.binding.upgrade()?.epoch
            || b[0] != 0x20
            || b[1] > 1
            || b[2] != family(path.remote)
            || round >= ROUNDS
        {
            return None;
        }
        if hmac::verify(&a.rx, &b[..20], &b[20..]).is_err() {
            path.auth_failed += 1;
            return None;
        }
        path.authenticated += 1;
        let nonce = b[4..20].try_into().ok()?;
        if b[1] == 0 {
            if !path.answered[round] && now >= path.next_reply {
                path.answered[round] = true;
                // The initiator stops probing on its first answer. Hold one
                // challenge until we have authenticated our own return too.
                if self.responder.is_some() && !path.verified {
                    path.deferred = Some((round, nonce));
                    return None;
                }
                path.next_reply = now + self.timings.pace;
                let reply = packet(&a.tx, path.remote, true, round, nonce);
                socket.permitted(path.remote, Some(&reply)).ok()?;
                path.replies_sent += 1;
            }
        } else if path.sent[round] == Some(nonce) {
            path.verified = true;
            if self.responder.is_some() {
                path.sent[round] = None;
                if let Some((round, nonce)) = path.deferred.take() {
                    path.next_reply = now + self.timings.pace;
                    let reply = packet(&a.tx, path.remote, true, round, nonce);
                    socket.permitted(path.remote, Some(&reply)).ok()?;
                    path.replies_sent += 1;
                }
                return None;
            }
            self.cancel();
            return Some(input.source);
        }
        None
    }
}

fn family(addr: SocketAddr) -> u8 {
    if addr.is_ipv4() { 4 } else { 6 }
}

fn packet(
    key: &hmac::Key,
    addr: SocketAddr,
    response: bool,
    round: usize,
    nonce: [u8; 16],
) -> [u8; 52] {
    let mut wire = [0; 52];
    wire[..4].copy_from_slice(&[0x20, u8::from(response), family(addr), round as u8]);
    wire[4..20].copy_from_slice(&nonce);
    let tag = hmac::sign(key, &wire[..20]);
    wire[20..].copy_from_slice(tag.as_ref());
    wire
}

#[cfg(test)]
mod tests;
