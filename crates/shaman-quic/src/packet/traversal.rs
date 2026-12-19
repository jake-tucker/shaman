//! Staged traversal on a live packet pairing. The socket owner supplies
//! fresh reflection and dispatches only demultiplexed probes.
use super::*;
use crate::H3PairingConnection;
use shaman_pairing::{PacketDemand, traversal_event};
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
        && demand.viewing
        && demand
            .relay
            .as_ref()
            .is_some_and(|addr| demand.ways.packet_login(addr))
}

async fn attempt(
    conn: &H3PairingConnection,
    demand: watch::Receiver<Option<PacketDemand>>,
    mut probes: Probes,
    mut input: mpsc::Receiver<Received>,
    relay: RouteOwner,
) -> Option<()> {
    let paths = conn.paths()?;
    let mut observed = paths.handle.observed.clone();
    observed.borrow_and_update();
    if !paths.has_live_leg(relay) || !demand.borrow().as_ref().is_some_and(eligible) {
        return None;
    }
    if !conn.coordinate_probes(&mut probes).await {
        return None;
    }
    loop {
        if !paths.has_live_leg(relay) || !demand.borrow().as_ref().is_some_and(eligible) {
            return None;
        }
        let next = probes.tick(Instant::now().into_std())?;
        tokio::select! {
            _ = tokio::time::sleep_until(next.into()) => {},
            packet = input.recv() => {
                let packet = packet?;
                if let Some((tuple, permitted)) = probes.candidate(&paths.routes, &packet, Instant::now().into_std()) {
                    let owner = paths.clone();
                    let live = move || matches!(demand.has_changed(), Ok(false))
                        && matches!(observed.has_changed(), Ok(false))
                        && observed.borrow().punch_from == Some(relay)
                        && demand.borrow().as_ref().is_some_and(eligible) && owner.has_live_leg(relay)
                        && probes.live() && permitted();
                    traversal_event!("client authenticated probe reply from {tuple}, starting QUIC validation");
                    let result = paths.handle.punch(tuple, Box::new(live)).await;
                    traversal_event!("client bilateral QUIC validation tuple={tuple} result={result:?}");
                    result.ok()?;
                    return Some(());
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
}

impl Retry {
    fn delay(&mut self, network: u64) -> Duration {
        if self.network != network {
            self.network = network;
            self.remaining = Duration::ZERO;
        }
        self.remaining
    }

    fn spent(&mut self, elapsed: Duration) {
        self.remaining = self.remaining.saturating_sub(elapsed);
    }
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
        let primary = observed.borrow_and_update().punch_from;
        let relay = primary.filter(|&owner| {
            current.server == conn.server_facts().peer_fingerprint()
                && eligible(&current)
                && paths.has_live_leg(owner)
        });
        let delay = retry.delay(current.network);
        traversal_event!(
            "client traversal server={} network={} relay={primary:?} eligible={} foreground={} viewing={} cooldown_ms={}",
            current.server.short_hex(),
            current.network,
            relay.is_some(),
            current.foreground,
            current.viewing,
            delay.as_millis()
        );
        let start = Instant::now();
        let generation = demand.clone();
        let work = async {
            let relay = relay?;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
                return Some(());
            }
            let (probes, input) =
                match tokio::time::timeout(timings.window, prepare(current.network)).await {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => {
                        traversal_event!("client reflection no longer available");
                        return None;
                    }
                    Err(_) => {
                        traversal_event!("client reflection timed out after {:?}", timings.window);
                        return None;
                    }
                };
            attempt(&conn, generation, probes, input, relay).await
        };
        tokio::select! {
            biased;
            _ = conn.quic_connection().closed() => return,
            changed = demand.changed() => if changed.is_err() { return; },
            changed = observed.changed() => if changed.is_err() { return; },
            result = work, if relay.is_some() => {
                if result.is_none() {
                    traversal_event!("client traversal failed elapsed_ms={} retry_after_active_ms={}",start.elapsed().as_millis(),timings.retry_cooldown.as_millis());
                }
                retry.remaining = if result.is_none() { timings.retry_cooldown } else { Duration::ZERO };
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
