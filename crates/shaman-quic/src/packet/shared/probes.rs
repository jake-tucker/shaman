//! One rendezvous per active pairing on this network. The packet owner
//! supplies live connection/work permission, drives tick and dispatches
//! demultiplexed arrivals. No task, persistent way or route change here.
use super::*;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    DirectAddressPolicy,
    probes::{LIFETIME_MS, ProbeAnswer, ProbeOffer},
};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(LIFETIME_MS as u64);
const PACE: Duration = Duration::from_millis(250);
const ROUNDS: usize = 12;
const RETRY: Duration = Duration::from_secs(300);

/// Linear proof of reflection. Does not keep a port or admission alive.
pub struct Reflection {
    observed: SocketAddr,
    expires: Instant,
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
        now: u64,
    ) -> Option<Reflection> {
        let observed = self.receive_echo(control, packet, now)?;
        if !eligible(observed) {
            return None;
        }
        self.reflected(observed)
    }

    /// Synthetic reflector for cross-crate listener tests.
    #[cfg(feature = "test-support")]
    pub fn test_reflection(&self, observed: SocketAddr) -> Option<Reflection> {
        if !eligible(observed) {
            return None;
        }
        self.reflected(observed)
    }

    fn reflected(&self, observed: SocketAddr) -> Option<Reflection> {
        let access = self.binding.access.lock().unwrap();
        let admission = access.as_ref()?.direct.as_ref()?;
        (observed.is_ipv4() == self.binding.local.is_ipv4()).then(|| Reflection {
            observed,
            expires: Instant::now() + Duration::from_secs(10),
            binding: Arc::downgrade(&self.binding),
            socket: Arc::downgrade(&self.socket),
            admission: Arc::downgrade(admission),
            network: self.network.clone(),
        })
    }
}

fn eligible(addr: SocketAddr) -> bool {
    !virtual_remote(addr) && DirectAddressPolicy::STANDARD.normalize_socket_addr(addr) == Ok(addr)
}

impl Reflection {
    // Keep the same lock as network and listener cuts through the write.
    fn permitted(&self, target: SocketAddr, send: Option<&[u8]>) -> Option<()> {
        let binding = self.binding.upgrade()?;
        let access = binding.access.lock().unwrap();
        self.admission.upgrade()?;
        if !binding.permitted(access.as_ref()?, Kind::Probe, target) {
            return None;
        }
        if let Some(bytes) = send {
            self.socket.upgrade()?.send_to(bytes, target).ok()?;
        }
        Some(())
    }
}

pub struct Probes {
    client: Fingerprint,
    server: Fingerprint,
    network: Weak<()>,
    live: Box<dyn Fn() -> bool + Send + Sync>,
    retry: Option<Instant>,
    sockets: Vec<Reflection>,
    pending: Option<ProbeOffer>,
    running: Option<Attempt>,
    deadline: Option<Instant>,
    #[cfg(test)]
    loopback: bool,
}

struct Attempt {
    permitted: Box<dyn Fn() -> bool + Send + Sync>,
    tx: hmac::Key,
    rx: hmac::Key,
    paths: Vec<Path>,
    next: Instant,
    round: usize,
}

struct Path {
    index: usize,
    remote: SocketAddr,
    sent: [Option<[u8; 16]>; ROUNDS],
    answered: [bool; ROUNDS],
    next_reply: Instant,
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
            sockets: vec![],
            pending: None,
            running: None,
            deadline: None,
            #[cfg(test)]
            loopback: false,
        }
    }
}

impl Probes {
    pub fn matches(&self, client: Fingerprint, server: Fingerprint) -> bool {
        self.client == client && self.server == server
    }

    pub fn cancel(&mut self) {
        self.sockets.clear();
        self.pending = None;
        self.running = None;
        self.deadline = None;
    }

    fn current(&mut self, now: Instant) -> bool {
        if !(self.live)()
            || self.network.upgrade().is_none()
            || self.deadline.is_some_and(|end| now >= end)
            || self
                .sockets
                .iter()
                .any(|s| now >= s.expires || s.admission.upgrade().is_none())
            || self.running.as_ref().is_some_and(|a| {
                !(a.permitted)()
                    || a.paths
                        .iter()
                        .any(|p| self.sockets[p.index].permitted(p.remote, None).is_none())
            })
        {
            self.cancel();
            return false;
        }
        true
    }

    pub fn stage(&mut self, socket: Reflection, now: Instant) -> bool {
        self.current(now);
        if !(self.live)()
            || self.network.upgrade().is_none()
            || !socket.network.ptr_eq(&self.network)
            || socket.admission.upgrade().is_none()
            || socket.expires <= now
            || self.retry.is_some_and(|at| now < at)
            || self.deadline.is_some()
            || self
                .sockets
                .iter()
                .any(|s| s.observed.is_ipv4() == socket.observed.is_ipv4())
        {
            return false;
        }
        self.sockets.push(socket);
        true
    }

    fn offer(&mut self, attempt: [u8; 16], now: Instant) -> Option<ProbeOffer> {
        if !self.current(now)
            || self.sockets.is_empty()
            || self.deadline.is_some()
            || self.retry.is_some_and(|at| now < at)
            || attempt == [0; 16]
        {
            return None;
        }
        let mut offer = ProbeOffer {
            attempt,
            ready: true,
            lifetime_ms: LIFETIME_MS,
            ..Default::default()
        };
        for s in &self.sockets {
            match s.observed {
                SocketAddr::V4(ip) => offer.ipv4 = Some(ip),
                SocketAddr::V6(ip) => offer.ipv6 = Some(ip),
            }
        }
        self.deadline = Some(now + WINDOW);
        self.retry = Some(now + RETRY);
        Some(offer)
    }

    pub(crate) fn begin(&mut self, now: Instant) -> Option<ProbeOffer> {
        let mut attempt = [0; 16];
        SystemRandom::new().fill(&mut attempt).ok()?;
        let offer = self.offer(attempt, now)?;
        self.pending = Some(offer.clone());
        Some(offer)
    }

    /// Called only by the enrolled listener route on this connection.
    pub fn accept(
        &mut self,
        request: ProbeOffer,
        now: Instant,
        permitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Option<ProbeAnswer> {
        if !permitted() || !self.valid(&request) {
            return None;
        }
        let mut answer = ProbeAnswer::default();
        SystemRandom::new().fill(&mut answer.secret).ok()?;
        answer.offer = self.offer(request.attempt, now)?;
        self.start(&request, &answer, false, now, permitted)
            .then_some(answer)
    }

    pub(crate) fn finish(&mut self, answer: ProbeAnswer, now: Instant) -> bool {
        if !self.current(now)
            || !self.valid(&answer.offer)
            || self
                .pending
                .as_ref()
                .is_none_or(|o| o.attempt != answer.offer.attempt)
        {
            return false;
        }
        let request = self.pending.take().unwrap();
        self.start(&request, &answer, true, now, || true)
    }

    fn valid(&self, o: &ProbeOffer) -> bool {
        o.ready
            && o.lifetime_ms == LIFETIME_MS
            && o.attempt != [0; 16]
            && (o.ipv4.is_some() || o.ipv6.is_some())
            && [o.ipv4.map(SocketAddr::V4), o.ipv6.map(SocketAddr::V6)]
                .into_iter()
                .flatten()
                .all(|addr| {
                    #[cfg(test)]
                    if self.loopback && addr.ip().is_loopback() {
                        return true;
                    }
                    eligible(addr)
                })
    }

    fn start(
        &mut self,
        request: &ProbeOffer,
        answer: &ProbeAnswer,
        client: bool,
        now: Instant,
        permitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> bool {
        let remote = if client { &answer.offer } else { request };
        let mut paths = vec![];
        for (index, s) in self.sockets.iter().enumerate() {
            let target = if s.observed.is_ipv4() {
                remote.ipv4.map(SocketAddr::V4)
            } else {
                remote.ipv6.map(SocketAddr::V6)
            };
            if let Some(remote) = target
                && s.permitted(remote, None).is_some()
            {
                paths.push(Path {
                    index,
                    remote,
                    sent: [None; ROUNDS],
                    answered: [false; ROUNDS],
                    next_reply: now,
                });
            }
        }
        if paths.is_empty() || answer.secret == [0; 32] {
            self.cancel();
            return false;
        }
        let key = |from_client: bool| {
            let root = hmac::Key::new(hmac::HMAC_SHA256, &answer.secret);
            let mut context = hmac::Context::with_key(&root);
            context.update(b"shaman/direct-probes/1");
            context.update(&[u8::from(from_client)]);
            context.update(self.client.as_bytes());
            context.update(self.server.as_bytes());
            context.update(&request.attempt);
            context.update(&LIFETIME_MS.to_be_bytes());
            // Canonical client then server order, v4 then v6. Absent
            // candidates use the impossible all-zero address and port.
            for o in [request, &answer.offer] {
                context.update(&o.ipv4.map_or([0; 4], |a| a.ip().octets()));
                context.update(&o.ipv4.map_or(0, |a| a.port()).to_be_bytes());
                context.update(&o.ipv6.map_or([0; 16], |a| a.ip().octets()));
                context.update(&o.ipv6.map_or(0, |a| a.port()).to_be_bytes());
            }
            hmac::Key::new(hmac::HMAC_SHA256, context.sign().as_ref())
        };
        self.running = Some(Attempt {
            permitted: Box::new(permitted),
            tx: key(client),
            rx: key(!client),
            paths,
            next: now,
            round: 0,
        });
        true
    }

    /// Drive once on readiness and at each returned instant. No catch-up
    /// bursts. Expiry also drops unanswered offers and staged reflections.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        if !self.current(now) {
            return None;
        }
        let a = self.running.as_mut()?;
        let deadline = self.deadline?;
        if now >= a.next && a.round < ROUNDS {
            for path in &mut a.paths {
                let mut nonce = [0; 16];
                if SystemRandom::new().fill(&mut nonce).is_err() {
                    continue;
                }
                let wire = packet(&a.tx, path.remote, false, a.round, nonce);
                if self.sockets[path.index]
                    .permitted(path.remote, Some(&wire))
                    .is_some()
                {
                    path.sent[a.round] = Some(nonce);
                }
            }
            a.round += 1;
            a.next = now + PACE;
        }
        Some(a.next.min(deadline))
    }

    /// A successful return is only a hint for independent bilateral QUIC
    /// validation. No packet can redirect traffic or grant access.
    pub fn receive(&mut self, input: &Received, now: Instant) -> Option<SocketAddr> {
        if !self.current(now) || input.kind != Kind::Probe {
            return None;
        }
        let a = self.running.as_mut()?;
        let path = a.paths.iter_mut().find(|p| p.remote == input.source)?;
        let socket = &self.sockets[path.index];
        let b: &[u8; 52] = input.bytes.as_slice().try_into().ok()?;
        let round = usize::from(b[3]);
        if input.epoch != socket.binding.upgrade()?.epoch
            || b[0] != 0x20
            || b[1] > 1
            || b[2] != family(path.remote)
            || round >= ROUNDS
        {
            return None;
        }
        hmac::verify(&a.rx, &b[..20], &b[20..]).ok()?;
        let nonce = b[4..20].try_into().ok()?;
        if b[1] == 0 {
            if !path.answered[round] && now >= path.next_reply {
                path.answered[round] = true;
                path.next_reply = now + PACE;
                let reply = packet(&a.tx, path.remote, true, round, nonce);
                socket.permitted(path.remote, Some(&reply))?;
            }
        } else if path.sent[round] == Some(nonce) {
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
