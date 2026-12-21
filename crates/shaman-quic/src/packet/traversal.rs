//! Staged traversal on a live packet pairing. The socket owner supplies
//! fresh reflection and dispatches only demultiplexed probes.
use super::*;
use crate::H3PairingConnection;
use shaman_pairing::{PacketDemand, traversal_event};
use shaman_protocol::connectivity::DirectProbe;
use shared::{
    Received,
    probes::{ProbeTimings, Probes},
};
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

pub(crate) struct Responder {
    pub(super) routes: Weak<Inner>,
    // None permanently closes admission on a policy cut.
    pub(super) owner: Mutex<Option<Weak<Mutex<Probes>>>>,
}

impl Responder {
    pub(super) fn new(routes: &PacketRoutes) -> Self {
        Self {
            routes: Arc::downgrade(&routes.0),
            owner: Mutex::new(Some(Weak::new())),
        }
    }

    pub(crate) fn close(&self) {
        if let Some(owner) = self
            .owner
            .lock()
            .unwrap()
            .take()
            .and_then(|weak| weak.upgrade())
        {
            owner.lock().unwrap().withdraw();
        }
    }

    pub(super) fn classify(&self, tuple: noq::FourTuple) -> Option<RouteOwner> {
        let Some(owner) = self.owner.lock().unwrap().as_ref().and_then(Weak::upgrade) else {
            return Some(RouteOwner::Direct);
        };
        owner
            .lock()
            .unwrap()
            .claim(tuple, Instant::now().into_std())
    }
}

struct ResponseGuard(Arc<Mutex<Probes>>);

impl Drop for ResponseGuard {
    fn drop(&mut self) {
        self.0.lock().unwrap().withdraw();
    }
}

impl ServerMultipathHandle {
    /// Replace the network-local owner without reopening a closed listener.
    /// Withdrawing the previous owner also fences in-flight control requests.
    pub fn attach_probes(&self, owner: &Arc<Mutex<Probes>>) -> Option<()> {
        let slot = self.probes.as_ref()?;
        let routes = PacketRoutes(slot.routes.upgrade()?);
        let mut current = slot.owner.lock().unwrap();
        let current = current.as_mut()?;
        owner.lock().unwrap().bind_responder(&routes)?;
        if let Some(old) = current.upgrade() {
            old.lock().unwrap().withdraw();
        }
        *current = Arc::downgrade(owner);
        Some(())
    }

    pub fn probe_owner(&self) -> Option<Arc<Mutex<Probes>>> {
        self.probes
            .as_ref()?
            .owner
            .lock()
            .unwrap()
            .as_ref()?
            .upgrade()
    }

    /// Run alongside the packet dispatcher. Acceptance wakes the first
    /// round even if neither side has received a datagram yet.
    pub async fn respond(&self, owner: Arc<Mutex<Probes>>, mut input: mpsc::Receiver<Received>) {
        let _guard = ResponseGuard(owner.clone());
        let ready = owner.lock().unwrap().ready.clone();
        let mut primary = self.primary();
        let mut events = self.subscribe_events();
        while self
            .probe_owner()
            .is_some_and(|current| Arc::ptr_eq(&owner, &current))
        {
            let next = {
                let mut probes = owner.lock().unwrap();
                probes
                    .tick(Instant::now().into_std())
                    .or_else(|| probes.expires())
            };
            tokio::select! {
                biased;
                changed = primary.changed() => if changed.is_err() { break; },
                event = events.recv() => match event {
                    Ok(crate::MultipathEvent::PolicyCutApplied { cut, .. }) => {
                        if matches!(cut, PolicyCut::DisableDirect | PolicyCut::DisablePunchedDirect | PolicyCut::ServingShutdown | PolicyCut::PeerRemoved) { break; }
                    }
                    Ok(crate::MultipathEvent::FreshRecoveryRequired(_)) | Err(_) => break,
                    _ => {}
                },
                _ = ready.notified() => {},
                _ = async { if let Some(at) = next { tokio::time::sleep_until(at.into()).await } }, if next.is_some() => {},
                packet = input.recv() => {
                    let Some(packet) = packet else { break };
                    owner.lock().unwrap().receive(&packet, Instant::now().into_std());
                }
            }
        }
    }
}

fn eligible(demand: &PacketDemand) -> bool {
    demand.foreground
        && demand.upgrades
        && demand
            .relay
            .as_ref()
            .is_some_and(|addr| demand.ways.packet_login(addr))
}

#[derive(Debug)]
pub(crate) enum Failure {
    Reflection,
    NotReady,
    Exchange,
    Denied,
    Punch,
    Superseded,
}

async fn attempt(
    conn: &H3PairingConnection,
    demand: watch::Receiver<Option<PacketDemand>>,
    mut probes: Probes,
    mut input: mpsc::Receiver<Received>,
    relay: RouteOwner,
) -> Result<(), Failure> {
    let paths = conn.paths().ok_or(Failure::Denied)?;
    let mut observed = paths.handle.observed.clone();
    let initial_primary = {
        let status = observed.borrow_and_update();
        (status.relay_primary, status.primary_route_id)
    };
    if !paths.has_live_leg(relay) || !demand.borrow().as_ref().is_some_and(eligible) {
        return Err(Failure::Superseded);
    }
    conn.exchange_probes(&mut probes).await?;
    let current = demand.borrow().clone().ok_or(Failure::Superseded)?;
    let recorder = current.recorder();
    let server = current.server;
    let changes = current.changes;
    let record = move |ip, outcome| {
        if recorder.probe_result(server, ip, outcome) {
            changes.send_modify(|n| *n = n.wrapping_add(1));
        }
    };
    loop {
        if !matches!(demand.has_changed(), Ok(false))
            || !paths.has_live_leg(relay)
            || !demand.borrow().as_ref().is_some_and(eligible)
        {
            return Err(Failure::Superseded);
        }
        let now = Instant::now().into_std();
        for target in probes.unanswered(now) {
            record(target, DirectProbe::NoReply);
        }
        let next = probes.tick(now).ok_or(Failure::Punch)?;
        tokio::select! {
            _ = tokio::time::sleep_until(next.into()) => {},
            packet = input.recv() => {
                let packet = packet.ok_or(Failure::Punch)?;
                if let Some((tuple, permitted)) = probes.candidate(&paths.routes, &packet, Instant::now().into_std()) {
                    let target = tuple.remote().ip();
                    record(target, DirectProbe::Answered);
                    let owner = paths.clone();
                    let live = move || {
                        let status = observed.borrow();
                        matches!(demand.has_changed(), Ok(false))
                            && status.relay_primary == initial_primary.0
                            && status.primary_route_id == initial_primary.1
                            && status.punch_from == Some(relay)
                            && demand.borrow().as_ref().is_some_and(eligible)
                            && owner.has_live_leg(relay)
                            && probes.live()
                            && permitted()
                    };
                    traversal_event!("client authenticated probe reply from {tuple}, starting QUIC validation");
                    let result = paths.handle.punch(tuple, live, move || record(target, DirectProbe::Validated)).await;
                    traversal_event!("client bilateral QUIC validation tuple={tuple} result={result:?}");
                    return result.map(|_| ()).map_err(|error| match error {
                        MultipathError::Superseded { .. } | MultipathError::NetworkChanged => Failure::Superseded,
                        MultipathError::PolicyDenied(_) | MultipathError::MultipathNotNegotiated => Failure::Denied,
                        _ => Failure::Punch,
                    });
                }
            }
        }
    }
}

/// Count only active relay time. A change of network buys a fresh
/// attempt even if none of the old retry interval has elapsed.
#[derive(Default)]
struct Retry {
    network: u64,
    remaining: Duration,
    awaiting_reflection: Option<watch::Receiver<bool>>,
    punch_failures: usize,
    reassessed: bool,
}

impl Retry {
    fn delay(&mut self, network: u64) -> Duration {
        if self.network != network {
            *self = Self {
                network,
                ..Self::default()
            };
        }
        self.remaining
    }

    fn schedule(&mut self, failure: Failure, timings: ProbeTimings) -> Option<()> {
        self.awaiting_reflection = None;
        let delay = match failure {
            Failure::Superseded if !self.reassessed => Duration::ZERO,
            Failure::Reflection | Failure::NotReady | Failure::Superseded => {
                timings.readiness_retry
            }
            Failure::Exchange => timings.exchange_retry,
            Failure::Punch => {
                let delay = timings.punch_retry[self.punch_failures];
                self.punch_failures = (self.punch_failures + 1).min(timings.punch_retry.len() - 1);
                delay
            }
            Failure::Denied => return None,
        };
        // Recheck the primary immediately once. Repeated supersession
        // on the same relay must still yield to a timer.
        self.reassessed = matches!(failure, Failure::Superseded);
        self.remaining = jitter(delay);
        Some(())
    }

    fn spent(&mut self, elapsed: Duration) {
        self.remaining = self.remaining.saturating_sub(elapsed);
    }
}

// Spread simultaneous wakeups by up to 10% either side of the nominal delay.
fn jitter(delay: Duration) -> Duration {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut byte = [128];
    if SystemRandom::new().fill(&mut byte).is_err() {
        return delay;
    }
    delay.mul_f64(0.9 + 0.2 * f64::from(byte[0]) / 255.)
}

pub(crate) async fn follow<F, T>(
    conn: H3PairingConnection,
    mut demand: watch::Receiver<Option<PacketDemand>>,
    timings: ProbeTimings,
    mut prepare: F,
) where
    F: FnMut(u64) -> T,
    T: Future<Output = Option<(Probes, mpsc::Receiver<Received>)>>,
{
    let Some(paths) = conn.paths() else { return };
    let mut observed = paths.handle.observed.clone();
    let mut retry = Retry::default();
    loop {
        let Some(current) = demand.borrow_and_update().clone() else {
            return;
        };
        let status = observed.borrow_and_update().clone();
        if !status.relay_primary {
            retry = Retry::default();
        }
        let primary = status.punch_from;
        let relay = primary.filter(|&owner| {
            current.server == conn.server_facts().peer_fingerprint()
                && eligible(&current)
                && paths.has_live_leg(owner)
        });
        // Hold demand through both preparation and traversal backoff. A new
        // app wakes an idle driver without replacing its observation.
        let _viewer = relay
            .and_then(|owner| paths.live_carrier(owner))
            .map(|leg| leg.watch_udp());
        let delay = retry.delay(current.network);
        traversal_event!(
            "client traversal server={} network={} relay={primary:?} eligible={} foreground={} upgrades={} cooldown_ms={}",
            current.server.short_hex(),
            current.network,
            relay.is_some(),
            current.foreground,
            current.upgrades,
            delay.as_millis()
        );
        let start = Instant::now();
        let generation = demand.clone();
        let reflection = async {
            if let (Some(owner), Some(failed)) = (relay, &retry.awaiting_reflection) {
                paths.reflection_ready(owner, failed).await;
            }
        };
        let work = async {
            let relay = relay.expect("work runs only on an eligible relay");
            let (probes, input) =
                match tokio::time::timeout(timings.window, prepare(current.network)).await {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => {
                        traversal_event!("client reflection no longer available");
                        return Err(Failure::Reflection);
                    }
                    Err(_) => {
                        traversal_event!("client reflection timed out after {:?}", timings.window);
                        return Err(Failure::Reflection);
                    }
                };
            attempt(&conn, generation, probes, input, relay).await
        };
        let primary_changed = async {
            loop {
                if observed.changed().await.is_err() {
                    return false;
                }
                let next = observed.borrow_and_update();
                if next.relay_primary != status.relay_primary
                    || next.primary_route_id != status.primary_route_id
                    || next.punch_from != status.punch_from
                {
                    return true;
                }
            }
        };
        tokio::select! {
            biased;
            _ = conn.quic_connection().closed() => return,
            changed = demand.changed() => if changed.is_err() { return; },
            changed = primary_changed => if !changed { return; },
            _ = tokio::time::sleep(delay), if relay.is_some() && !delay.is_zero() => {
                retry.remaining = Duration::ZERO;
                continue;
            }
            _ = reflection, if relay.is_some() && retry.awaiting_reflection.is_some() && !delay.is_zero() => {
                retry.remaining = Duration::ZERO;
                continue;
            }
            result = work, if relay.is_some() && delay.is_zero() => {
                if let Err(failure) = result {
                    traversal_event!("client traversal failed reason={failure:?}");
                    let missing_reflection = matches!(failure, Failure::Reflection);
                    if retry.schedule(failure, timings).is_none() {
                        return;
                    }
                    if missing_reflection {
                        retry.awaiting_reflection = relay.and_then(|owner| paths.reflection_watch(owner));
                    }
                } else {
                    retry = Retry::default();
                }
                traversal_event!("client traversal elapsed_ms={} retry_after_active_ms={}",start.elapsed().as_millis(),retry.remaining.as_millis());
                continue;
            }
        }
        if relay.is_some() {
            traversal_event!(
                "client traversal interrupted by demand or path change elapsed_ms={}",
                start.elapsed().as_millis()
            );
            retry.spent(start.elapsed());
        }
    }
}
