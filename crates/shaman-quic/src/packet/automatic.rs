//! Connect a proven leg to the packet endpoint. Keep the WebSocket alive
//! while the optional port negotiates, validates, or disappears.
use super::*;
use std::net::{IpAddr, Ipv6Addr};

use shaman_identity::Fingerprint;
use shaman_pairing::probes::{ProbeAnswer, ProbeOffer};
use shaman_pairing::traversal_event;
use shaman_pairing::{DirectProxies, relay::PacketPort};
use shared::{
    Kind, Port, RelayPort, SharedSockets,
    probes::{Probes, Reflection},
};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

use shared::sources::{SourceCache, Sources};

pub(super) struct SocketOwner {
    sources: SourceCache,
    pub(super) port: Port,
    #[cfg(any(test, feature = "test-support"))]
    test_sources: Option<Sources>,
    sockets: SharedSockets,
    local: SocketAddr,
}

impl fmt::Debug for SocketOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("shared UDP socket")
    }
}

impl SocketOwner {
    pub(super) fn new(socket: UdpSocket, serving: bool) -> io::Result<Self> {
        let local = socket.local_addr()?;
        let sockets = SharedSockets::default();
        let proxies = DirectProxies::from_environment();
        let port = sockets.port(socket, None, true, move |kind, addr| {
            (serving && kind == Kind::Quic) || proxies.for_address(addr).is_none()
        })?;
        Ok(Self {
            sources: SourceCache::default(),
            port,
            #[cfg(any(test, feature = "test-support"))]
            test_sources: None,
            sockets,
            local,
        })
    }

    fn test_loopback(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        return self.test_sources.is_some();
        #[cfg(not(any(test, feature = "test-support")))]
        false
    }

    fn probes(
        &self,
        observation: &Arc<Observation>,
        client: Fingerprint,
        server: Fingerprint,
    ) -> Option<Probes> {
        // A new attempt needs a current relay observation. Once consumed, the
        // reflection belongs to this attempt on the shared listener. Losing
        // relay UDP alone must not cancel it while the answer is in flight.
        if !*observation.udp.borrow() {
            return None;
        }
        let weak = Arc::downgrade(observation);
        let probes = self.sockets.probes(client, server, move || {
            weak.upgrade()
                .is_some_and(|o| !o.invalidated.load(Ordering::Acquire))
        });
        #[cfg(any(test, feature = "test-support"))]
        let probes = {
            let mut probes = probes;
            probes.loopback = self.test_loopback();
            probes
        };
        Some(probes)
    }
}

#[derive(Default)]
struct Reflections {
    v4: Option<Reflection>,
    v6: Option<Reflection>,
}

impl Reflections {
    fn clear(&mut self) {
        self.v4 = None;
        self.v6 = None;
    }

    fn is_empty(&self) -> bool {
        self.v4.is_none() && self.v6.is_none()
    }

    fn record(&mut self, reflection: Reflection) {
        if reflection.is_ipv4() {
            self.v4 = Some(reflection);
        } else {
            self.v6 = Some(reflection);
        }
    }

    fn accepts(&self, offer: &ProbeOffer) -> bool {
        self.v6.as_ref().is_some_and(|r| r.accepts(offer))
            || self.v4.as_ref().is_some_and(|r| r.accepts(offer))
    }

    fn take_for(&mut self, offer: Option<&ProbeOffer>) -> Vec<Reflection> {
        let mut out = Vec::with_capacity(2);
        match offer {
            Some(offer) => {
                if self.v6.as_ref().is_some_and(|r| r.accepts(offer))
                    && let Some(r) = self.v6.take()
                {
                    out.push(r);
                }
                if self.v4.as_ref().is_some_and(|r| r.accepts(offer))
                    && let Some(r) = self.v4.take()
                {
                    out.push(r);
                }
            }
            None => {
                if let Some(r) = self.v6.take() {
                    out.push(r);
                }
                if let Some(r) = self.v4.take() {
                    out.push(r);
                }
            }
        }
        out
    }
}

#[derive(Default)]
pub(super) struct Observation {
    invalidated: AtomicBool,
    retired: AtomicBool,
    streams: std::sync::atomic::AtomicU64,
    udp: tokio::sync::watch::Sender<bool>,
    reflections: Mutex<Reflections>,
    ready: watch::Sender<bool>,
    checks: Mutex<shaman_pairing::network_report::RelayChecks>,
}

impl Observation {
    fn attach_report(&self, demand: &shaman_pairing::PacketDemand) {
        self.checks.lock().unwrap().attach(demand.recorder());
    }

    fn restart(&self) -> Arc<Self> {
        self.invalidate();
        Arc::new(Self {
            checks: Mutex::new(self.checks.lock().unwrap().restarted()),
            ..Self::default()
        })
    }

    pub(super) fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
        self.clear();
    }

    fn clear(&self) {
        self.udp.send_replace(false);
        self.reflections.lock().unwrap().clear();
        self.ready.send_replace(false);
    }

    fn record(&self, reflection: Reflection) {
        let mut staged = self.reflections.lock().unwrap();
        staged.record(reflection);
        // Each echo advances the watch version even if the previous
        // reflection was never consumed.
        self.ready.send_replace(true);
    }
}

enum Transport {
    Shared(RelayPort),
    // No direct listener, or a separate fixed endpoint. Never use this
    // reflection for punching, as QUIC cannot use the same socket.
    RelayOnly(tokio::net::UdpSocket),
}

struct Negotiated {
    routes: Weak<Inner>,
    observation: Arc<Observation>,
    transport: Option<Transport>,
}

impl Drop for Negotiated {
    fn drop(&mut self) {
        self.observation.retired.store(true, Ordering::Release);
        self.observation.clear();
    }
}

impl PacketPort for Negotiated {
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        match &mut self.transport {
            Some(Transport::Shared(port)) => {
                port.observation = Some(Arc::downgrade(&self.observation));
                port.bind_route(route)
            }
            Some(Transport::RelayOnly(_)) => true,
            None => false,
        }
    }
    fn bind_relay(&mut self, relay: SocketAddr, route: [u8; 11]) -> bool {
        if self.observation.invalidated.load(Ordering::Acquire)
            || virtual_remote(relay)
            || relay.ip().is_multicast()
            || relay.ip().is_unspecified()
            || DirectProxies::from_environment()
                .for_address(relay)
                .is_some()
        {
            return false;
        }
        self.transport = None;
        self.observation.clear();
        self.transport = self
            .routes
            .upgrade()
            .and_then(|inner| PacketRoutes(inner).open_port(relay));
        let bound = self.bind_route(route);
        traversal_event!("relay UDP bind relay={relay} bound={bound}");
        bound
    }
    fn retry_source(&mut self) {
        if let Some(Transport::Shared(port)) = &mut self.transport {
            port.advance_source();
        }
    }
    fn source_lost(&self) -> bool {
        matches!(&self.transport, Some(Transport::Shared(port)) if port.source().is_some_and(|source| !source.is_live()))
    }

    fn suspend_reflection(&self) {
        self.observation.clear();
        // Establish a baseline before the next application packet.
        self.application_active();
    }

    fn application_active(&self) -> bool {
        if self.observation.invalidated.load(Ordering::Acquire) {
            return false;
        }
        let Some(inner) = self.routes.upgrade() else {
            return false;
        };
        // Release the route table before entering QUIC, which can itself
        // synchronously poll this adapter while holding a connection lock.
        let (owner, id, scheduler) = {
            let table = inner.table.lock().unwrap();
            let Some(entry) = table
                .entries
                .values()
                .find(|e| Arc::ptr_eq(&e.observation, &self.observation))
            else {
                return false;
            };
            let Some((id, scheduler)) = entry.claimed.get() else {
                return false;
            };
            (entry.owner, id.clone(), scheduler.clone())
        };
        let Some(conn) = id.upgrade() else {
            return false;
        };
        let stats = conn.stats();
        let streams = stats.frame_tx.stream.saturating_add(stats.frame_rx.stream);
        let changed = self.observation.streams.swap(streams, Ordering::Relaxed) != streams;
        changed
            && match scheduler {
                Scheduler::Client(handle) => {
                    handle.observed.borrow().relay_primary && !handle.paused()
                }
                Scheduler::Server(handle) => *handle.primary().borrow() == owner,
            }
    }
    fn unanswered(&self, relay: SocketAddr) {
        if !self.observation.invalidated.load(Ordering::Acquire)
            && !self.source_lost()
            && self.routes.upgrade().is_some_and(|routes| !routes.serving)
        {
            self.observation.checks.lock().unwrap().unanswered(relay);
        }
    }

    fn checked_echo(&self, relay: SocketAddr, observed: SocketAddr, full_size: bool) {
        if self.observation.invalidated.load(Ordering::Acquire) || self.source_lost() {
            return;
        }
        if self.routes.upgrade().is_some_and(|routes| !routes.serving) {
            let source = match &self.transport {
                Some(Transport::Shared(port)) => port.udp_source(),
                _ => None,
            };
            self.observation
                .checks
                .lock()
                .unwrap()
                .reflected(source, relay, observed, full_size);
        }
        self.record_reflection(observed);
    }

    fn supports_family(&self, addr: SocketAddr) -> bool {
        matches!(&self.transport, Some(Transport::Shared(port)) if port.supports(addr))
    }

    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        if self.observation.invalidated.load(Ordering::Acquire) {
            return false;
        }
        match &self.transport {
            Some(Transport::Shared(port)) => {
                let sent = port.send(to, wire);
                if !sent && self.source_lost() {
                    self.observation.clear();
                }
                sent
            }
            Some(Transport::RelayOnly(socket)) => {
                socket.try_send(wire).is_ok_and(|n| n == wire.len())
            }
            None => false,
        }
    }
    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        if self.observation.invalidated.load(Ordering::Acquire) {
            return Poll::Ready(None);
        }
        match &mut self.transport {
            Some(Transport::Shared(port)) => port.poll_recv(cx),
            Some(Transport::RelayOnly(socket)) => {
                let mut buf = [0; MAX_PACKET_LEN + 33];
                let mut data = tokio::io::ReadBuf::new(&mut buf);
                let result = std::task::ready!(socket.poll_recv(cx, &mut data));
                Poll::Ready(
                    result
                        .ok()
                        .and_then(|_| Some((socket.peer_addr().ok()?, data.filled().to_vec()))),
                )
            }
            None => Poll::Ready(None),
        }
    }
}

impl Negotiated {
    fn record_reflection(&self, observed: SocketAddr) {
        if self.observation.invalidated.load(Ordering::Acquire) {
            return;
        }
        let mark = || {
            self.observation
                .udp
                .send_if_modified(|used| !std::mem::replace(used, true))
        };
        if matches!(self.transport, Some(Transport::RelayOnly(_))) {
            if mark() {
                traversal_event!(
                    "relay-only reflection observed={observed} no shared socket for probes"
                );
            }
        } else if let Some(inner) = self.routes.upgrade()
            && let Some(listener) = &inner.listener
            && let Some(shared) = &listener.lock().unwrap().shared
            && !self.observation.invalidated.load(Ordering::Acquire)
        {
            let source = match &self.transport {
                Some(Transport::Shared(port)) => {
                    port.source().filter(|s| s.is_ipv4() == observed.is_ipv4())
                }
                _ => None,
            };
            if source.is_some_and(|s| !s.remember()) {
                return;
            }
            let first = mark();
            if (shared::probes::eligible(observed)
                || (shared.test_loopback() && observed.ip().is_loopback()))
                && let Some(mut reflection) =
                    shared.port.reflected(observed, Instant::now().into_std())
            {
                reflection.source = source.cloned();
                if first || !*self.observation.ready.borrow() {
                    traversal_event!(
                        "probe reflection ready serving={} local={} observed={observed}",
                        inner.serving,
                        shared.local
                    );
                }
                self.observation.record(reflection);
            } else if first {
                traversal_event!(
                    "probe reflection ineligible serving={} local={} observed={observed}",
                    inner.serving,
                    shared.local
                );
            }
        }
    }
}

type Prepared = (Probes, mpsc::Receiver<shared::Received>);

fn dispatch(mut probes: Probes) -> Prepared {
    let (tx, rx) = mpsc::channel(32);
    probes.dispatch = Some(tx);
    (probes, rx)
}

impl PacketRoutes {
    pub(super) fn binding(&self) -> Option<Arc<shared::Binding>> {
        self.0.shared.clone().or_else(|| {
            let listener = self.0.listener.as_ref()?.lock().unwrap();
            Some(listener.shared.as_ref()?.port.binding.clone())
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_test_sources(&self, default: Ipv6Addr, alternatives: Vec<Ipv6Addr>) {
        let mut listener = self.0.listener.as_ref().unwrap().lock().unwrap();
        listener.shared.as_mut().unwrap().test_sources = Some(Sources {
            default,
            interface: None,
            alternatives,
        });
    }

    fn test_loopback(&self) -> bool {
        self.0.listener.as_ref().is_some_and(|listener| {
            listener
                .lock()
                .unwrap()
                .shared
                .as_ref()
                .is_some_and(SocketOwner::test_loopback)
        })
    }

    fn open_port(&self, relay: SocketAddr) -> Option<Transport> {
        let bind = || {
            UdpSocket::bind(if relay.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            })
            .ok()
        };
        if let Some(listener) = &self.0.listener {
            // Resolve the route before attaching a client socket so an
            // unreachable IPv6 destination cannot take the IPv4 listener.
            let local = listener
                .lock()
                .unwrap()
                .shared
                .as_ref()
                .map(|s| s.local.ip());
            let attach = !self.0.serving && local.is_none();
            let mut sources = None;
            if attach || (relay.is_ipv6() && local == Some(Ipv6Addr::UNSPECIFIED.into())) {
                let route = bind()?;
                route.connect(relay).ok()?;
                let ip = route.local_addr().ok()?.ip();
                if let IpAddr::V6(default) = ip {
                    sources = Sources::discover(default, relay);
                }
                if attach {
                    let socket = if sources.is_some() {
                        bind()?
                    } else {
                        UdpSocket::bind((ip, 0)).ok()?
                    };
                    self.attach_listener(socket).ok()?;
                }
            }
            if let Some(shared) = &mut listener.lock().unwrap().shared
                && shared.port.supports(relay)
            {
                traversal_event!(
                    "shared UDP serving={} listener={} relay={relay}",
                    self.0.serving,
                    shared.local
                );
                let mut port = shared.port.relay_port().ok()?;
                #[cfg(any(test, feature = "test-support"))]
                let sources = if relay.is_ipv6() {
                    shared.test_sources.clone().or(sources)
                } else {
                    sources
                };
                if let Some(sources) =
                    sources.filter(|_| relay.is_ipv6() && shared.local.ip().is_unspecified())
                {
                    port.configure_sources(&mut shared.sources, sources);
                }
                return Some(Transport::Shared(port));
            }
        }
        let socket = bind()?;
        socket.connect(relay).ok()?;
        traversal_event!(
            "relay-only UDP serving={} listener={:?} local={:?} relay={relay}",
            self.0.serving,
            self.0.listener.as_ref().and_then(|l| l
                .lock()
                .unwrap()
                .shared
                .as_ref()
                .map(|s| s.local)),
            socket.local_addr()
        );
        socket.set_nonblocking(true).ok()?;
        Some(Transport::RelayOnly(
            tokio::net::UdpSocket::from_std(socket).ok()?,
        ))
    }

    pub(super) fn activate(&self, leg: &PacketLeg, observation: Arc<Observation>) {
        let carrier = leg.carrier();
        let port = Negotiated {
            routes: Arc::downgrade(&self.0),
            observation,
            transport: None,
        };
        let _ = carrier.request(Some(Box::new(port)));
    }

    fn observation(&self, owner: RouteOwner) -> Option<Arc<Observation>> {
        self.0
            .table
            .lock()
            .unwrap()
            .entries
            .values()
            .find(|e| e.owner == owner && e.leg.as_ref().is_some_and(|leg| !leg.is_closed()))
            .map(|e| e.observation.clone())
    }

    fn prepare(
        &self,
        owner: RouteOwner,
        client: Fingerprint,
        server: Fingerprint,
        offer: Option<&ProbeOffer>,
    ) -> Option<Prepared> {
        let observation = self.observation(owner)?;
        let listener = self.0.listener.as_ref()?.lock().unwrap();
        let shared = listener.shared.as_ref()?;
        let mut probes = shared.probes(&observation, client, server)?;
        let mut staged = observation.reflections.lock().unwrap();
        if let Some(offer) = offer
            && !staged.accepts(offer)
        {
            traversal_event!(
                "server candidate family or policy mismatch listener={} peer_v4={:?} peer_v6={:?}",
                shared.local,
                offer.ipv4,
                offer.ipv6
            );
            return None;
        }
        let reflections = staged.take_for(offer);
        if reflections.is_empty() {
            return None;
        }
        observation.ready.send_replace(!staged.is_empty());
        let now = Instant::now().into_std();
        let mut staged_any = false;
        for reflection in reflections {
            if probes.stage(reflection, now) {
                staged_any = true;
            }
        }
        if !staged_any {
            return None;
        }
        Some(dispatch(probes))
    }
}

impl ClientPaths {
    /// A generation belongs to the leg, including when multiple pairings
    /// share an endpoint. A delayed echo cannot adopt a newer generation.
    pub(super) fn attach_report(&self, demand: &shaman_pairing::PacketDemand) {
        let table = self.routes.0.table.lock().unwrap();
        for entry in table.entries.values() {
            if entry
                .claimed
                .get()
                .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.id))
            {
                entry.observation.attach_report(demand);
            }
        }
    }

    /// Fence every old echo before publishing new device facts to the
    /// traversal driver. A foreground return needs fresh validation too.
    pub(crate) fn refresh_ports(
        &self,
        demand: &shaman_pairing::PacketDemand,
        network_changed: bool,
    ) {
        if self.routes.0.shared.is_some() {
            return;
        }
        let mut table = self.routes.0.table.lock().unwrap();
        if network_changed && let Some(listener) = &self.routes.0.listener {
            let mut current = listener.lock().unwrap();
            if current.fixed.is_none() {
                drop(current);
                self.routes.detach_listener();
            } else if let Some(shared) = &mut current.shared {
                shared.sources = SourceCache::default();
            }
        }
        for entry in table.entries.values_mut() {
            if !entry
                .claimed
                .get()
                .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.id))
            {
                continue;
            }
            let Some(leg) = &entry.leg else {
                continue;
            };
            entry.observation.invalidate();
            entry.observation = Arc::default();
            if demand.foreground {
                entry.observation.attach_report(demand);
                self.routes.activate(leg, entry.observation.clone());
            } else {
                let _ = leg.carrier().request(None);
            }
        }
    }

    pub(crate) fn automatic_probes(&self) -> bool {
        self.routes.0.listener.is_some()
    }

    pub(crate) fn local_udp(&self) -> Option<bool> {
        let table = self.routes.0.table.lock().unwrap();
        let mut legs = table.entries.values().filter(|e| {
            e.claimed
                .get()
                .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.id))
                && e.leg.as_ref().is_some_and(|leg| !leg.is_closed())
        });
        let first = *legs.next()?.observation.udp.borrow();
        legs.all(|e| *e.observation.udp.borrow() == first)
            .then_some(first)
    }

    pub(crate) fn local_udp_for(&self, owner: RouteOwner) -> Option<bool> {
        let table = self.routes.0.table.lock().unwrap();
        table
            .entries
            .values()
            .find(|e| {
                e.owner == owner
                    && e.claimed
                        .get()
                        .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.id))
                    && e.leg.as_ref().is_some_and(|leg| !leg.is_closed())
            })
            .map(|e| *e.observation.udp.borrow())
    }

    #[cfg(feature = "test-support")]
    pub fn record_test_reflection(&self, reflection: Reflection) -> Option<()> {
        let owner = self.handle.observed.borrow().punch_from?;
        self.routes.observation(owner)?.record(reflection);
        Some(())
    }

    pub(super) fn reflection_watch(&self, owner: RouteOwner) -> Option<watch::Receiver<bool>> {
        let mut observation = self.routes.observation(owner)?;
        loop {
            let ready = observation.ready.subscribe();
            if !observation.invalidated.load(Ordering::Acquire) {
                return Some(ready);
            }
            // Replacement can invalidate the old observation between
            // lookup and subscription. A detached listener may have no successor.
            let current = self.routes.observation(owner)?;
            if Arc::ptr_eq(&observation, &current) {
                return None;
            }
            observation = current;
        }
    }

    pub(super) async fn reflection_ready(&self, owner: RouteOwner, failed: &watch::Receiver<bool>) {
        // Keep the failed attempt's cursor untouched across cancellation.
        // Invalidation wakes us to subscribe to the replacement observation.
        while let Some(mut ready) = self.reflection_watch(owner) {
            if *ready.borrow_and_update()
                && (!ready.same_channel(failed) || failed.has_changed().unwrap_or(false))
            {
                return;
            }
            if ready.changed().await.is_err() {
                break;
            }
        }
        std::future::pending().await
    }

    pub(crate) async fn prepare_probes(
        &self,
        client: Fingerprint,
        server: Fingerprint,
    ) -> Option<Prepared> {
        let owner = self.handle.observed.borrow().punch_from?;
        let mut observation = self.routes.observation(owner)?;
        let mut ready = observation.ready.subscribe();
        let mut restarted = false;
        loop {
            if observation.invalidated.load(Ordering::Acquire) {
                return None;
            }
            if observation.retired.load(Ordering::Acquire) {
                // The leg can still carry QUIC over WebSocket after its UDP
                // driver drops the port. Only an eligible traversal attempt
                // can request a new grant, once within its existing deadline.
                if restarted {
                    return None;
                }
                let mut table = self.routes.0.table.lock().unwrap();
                let entry = table.entries.values_mut().find(|entry| {
                    entry.owner == owner && Arc::ptr_eq(&entry.observation, &observation)
                })?;
                let leg = entry.leg.as_ref().filter(|leg| !leg.is_closed())?;
                observation = observation.restart();
                entry.observation = observation.clone();
                ready = observation.ready.subscribe();
                traversal_event!(
                    "client requesting fresh UDP reflection after retirement owner={owner:?}"
                );
                self.routes.activate(leg, observation.clone());
                restarted = true;
                continue;
            }
            if let Some(pair) = self.routes.prepare(owner, client, server, None) {
                return Some(pair);
            }
            ready.changed().await.ok()?;
        }
    }
}

impl ServerMultipathHandle {
    /// Passively observe only our own proven leg. Losing the leg ends the watch.
    pub fn relay_udp(&self, owner: RouteOwner) -> Option<tokio::sync::watch::Receiver<bool>> {
        let routes = PacketRoutes(self.probes.as_ref()?.routes.upgrade()?);
        Some(routes.observation(owner)?.udp.subscribe())
    }

    fn readiness(&self, primary: RouteOwner) -> Option<watch::Receiver<bool>> {
        let routes = PacketRoutes(self.probes.as_ref()?.routes.upgrade()?);
        Some(routes.observation(primary)?.ready.subscribe())
    }

    pub fn can_respond(&self) -> bool {
        let primary = *self.primary().borrow();
        self.readiness(primary).is_some_and(|ready| *ready.borrow())
    }

    /// Wait for this connection's currently advertised readiness to change.
    /// Subscribe before sampling so a handoff cannot lose the first echo.
    pub async fn probe_readiness_changed(&self, advertised: bool) {
        let mut primary = self.primary();
        loop {
            let owner = *primary.borrow_and_update();
            let mut ready = self.readiness(owner);
            if ready.as_mut().is_some_and(|rx| *rx.borrow_and_update()) != advertised {
                return;
            }
            tokio::select! {
                result = primary.changed() => if result.is_err() { std::future::pending::<()>().await; },
                _ = async { ready.as_mut().unwrap().changed().await }, if ready.is_some() => {}
            }
        }
    }

    #[cfg(feature = "test-support")]
    pub fn fail_test_source_sends(&self) -> Option<()> {
        let routes = PacketRoutes(self.probes.as_ref()?.routes.upgrade()?);
        let observation = routes.observation(*self.primary().borrow())?;
        let reflections = observation.reflections.lock().unwrap();
        let reflection = reflections.v6.as_ref().or(reflections.v4.as_ref())?;
        reflection
            .source
            .as_ref()?
            .fail_send
            .store(true, Ordering::Relaxed);
        Some(())
    }

    #[cfg(feature = "test-support")]
    pub fn stage_test_reflection(&self, addr: SocketAddr) -> Option<()> {
        let routes = PacketRoutes(self.probes.as_ref()?.routes.upgrade()?);
        let observation = routes.observation(*self.primary().borrow())?;
        if !*observation.udp.borrow() {
            return None;
        }
        let listener = routes.0.listener.as_ref()?.lock().unwrap();
        observation.record(
            listener
                .shared
                .as_ref()?
                .port
                .test_reflection(addr, Instant::now().into_std())?,
        );
        Some(())
    }

    /// Serialize readiness consumption with admission. A duplicate goes
    /// through the existing responder, including its pacing and replay gates.
    pub fn accept_probes(
        &self,
        client: Fingerprint,
        server: Fingerprint,
        offer: ProbeOffer,
        permitted: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Option<ProbeAnswer> {
        let slot = self.probes.as_ref()?;
        let mut guard = slot.owner.lock().unwrap();
        let current = guard.as_mut()?;
        let now = Instant::now().into_std();
        if let Some(owner) = current.upgrade() {
            let mut probes = owner.lock().unwrap();
            if !probes.matches(client, server) {
                return None;
            }
            if probes.occupied(now) {
                return probes.accept(offer, now, permitted);
            }
        }
        let routes = PacketRoutes(slot.routes.upgrade()?);
        if !permitted() || !Probes::valid_offer(&offer, routes.test_loopback()) {
            return None;
        }
        let primary = *self.primary().borrow();
        let (mut probes, input) = routes.prepare(primary, client, server, Some(&offer))?;
        probes.bind_responder(&routes)?;
        let answer = probes.accept(offer, now, permitted)?;
        let owner = Arc::new(Mutex::new(probes));
        if let Some(old) = current.upgrade() {
            old.lock().unwrap().withdraw();
        }
        *current = Arc::downgrade(&owner);
        let paths = self.clone();
        tokio::spawn(async move {
            paths.respond(owner, input).await;
        });
        Some(answer)
    }
}

#[tokio::test]
async fn missed_echo_withdraws_unused_reflection_until_the_same_port_answers() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (_endpoint, routes) = PacketRoutes::direct_client(socket).unwrap();
    let observation = Arc::new(Observation::default());
    let relay = Negotiated {
        routes: Arc::downgrade(&routes.0),
        observation: observation.clone(),
        transport: None,
    };
    let observed = "192.0.2.5:63929".parse().unwrap();
    relay.record_reflection(observed);
    assert!(*observation.ready.borrow());
    relay.suspend_reflection();
    assert!(!*observation.ready.borrow(), "view opened during recheck");
    assert!(observation.reflections.lock().unwrap().is_empty());
    assert!(!observation.retired.load(Ordering::Acquire));
    relay.record_reflection(observed);
    assert!(*observation.ready.borrow());
    assert!(!observation.reflections.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dual_stack_socket_reflects_both_families_and_probes_ipv4_peer() {
    let domain = socket2::Domain::IPV6;
    let raw =
        socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP)).unwrap();
    if raw.set_only_v6(false).is_err() || raw.only_v6().unwrap_or(true) {
        return;
    }
    raw.bind(&"[::]:0".parse::<SocketAddr>().unwrap().into())
        .unwrap();
    let server_socket: UdpSocket = raw.into();
    let server_port = server_socket.local_addr().unwrap().port();
    let (_server_ep, server_routes) = PacketRoutes::direct_client(server_socket).unwrap();
    let server_obs = Arc::new(Observation::default());
    server_obs.udp.send_replace(true);
    let server_relay = {
        let listener = server_routes.0.listener.as_ref().unwrap().lock().unwrap();
        let owner = listener.shared.as_ref().unwrap();
        Negotiated {
            routes: Arc::downgrade(&server_routes.0),
            observation: server_obs.clone(),
            transport: Some(Transport::Shared(owner.port.relay_port().unwrap())),
        }
    };
    assert!(server_relay.supports_family("198.51.100.1:443".parse().unwrap()));
    assert!(server_relay.supports_family("[2001:db8::1]:443".parse().unwrap()));

    let v6_obs: SocketAddr = "[2001:db8::10]:7777".parse().unwrap();
    let v4_obs: SocketAddr = "198.51.100.10:7777".parse().unwrap();
    server_relay.record_reflection(v6_obs);
    server_relay.record_reflection(v4_obs);
    assert!(*server_obs.ready.borrow());

    let v4_only_offer = ProbeOffer {
        attempt: [7; 16],
        ready: true,
        lifetime_ms: 3000,
        ipv4: Some("203.0.113.9:50000".parse().unwrap()),
        ipv6: None,
    };
    {
        let mut staged = server_obs.reflections.lock().unwrap();
        assert!(staged.accepts(&v4_only_offer));
        let matched = staged.take_for(Some(&v4_only_offer));
        assert_eq!(matched.len(), 1);
        assert!(matched[0].is_ipv4());
        // The IPv6 reflection remains available for IPv6 peers.
        assert!(!staged.is_empty());
    }

    // End-to-end probe exchange between an IPv4-only client and the dual-stack `[::]` server.
    let client_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let client_addr = client_socket.local_addr().unwrap();
    let (_client_ep, client_routes) = PacketRoutes::direct_client(client_socket).unwrap();
    let client_obs = Arc::new(Observation::default());
    client_obs.udp.send_replace(true);

    let now = Instant::now().into_std();
    let client_id = Fingerprint::from_bytes([1; 32]);
    let server_id = Fingerprint::from_bytes([2; 32]);
    let (mut client_probes, mut client_rx) = {
        let listener = client_routes.0.listener.as_ref().unwrap().lock().unwrap();
        let owner = listener.shared.as_ref().unwrap();
        let mut probes = owner.probes(&client_obs, client_id, server_id).unwrap();
        assert!(probes.stage_test_loopback(&owner.port, now));
        dispatch(probes)
    };
    let (mut server_probes, mut server_rx) = {
        let listener = server_routes.0.listener.as_ref().unwrap().lock().unwrap();
        let owner = listener.shared.as_ref().unwrap();
        let mut probes = owner.probes(&server_obs, client_id, server_id).unwrap();
        probes.loopback = true;
        let v4_loopback: SocketAddr = SocketAddr::from(([127, 0, 0, 1], server_port));
        let reflection = owner.port.reflected(v4_loopback, now).unwrap();
        assert!(probes.stage(reflection, now));
        dispatch(probes)
    };
    server_probes.bind_responder(&server_routes).unwrap();
    let offer = client_probes.begin(now).unwrap();
    assert_eq!(
        offer.ipv4,
        Some(match client_addr {
            SocketAddr::V4(v4) => v4,
            _ => unreachable!(),
        })
    );
    assert_eq!(offer.ipv6, None);
    let answer = server_probes.accept(offer, now, || true).unwrap();
    assert!(client_probes.finish(answer, now).is_ok());
    server_probes.tick(now).unwrap();
    client_probes.tick(now).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            tokio::select! {
                Some(packet) = server_rx.recv() => { server_probes.receive(&packet, now); }
                Some(packet) = client_rx.recv() => {
                    if client_probes.candidate(&client_routes, &packet, now).is_some() {
                        break;
                    }
                }
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn attached_sockets_dispatch_authenticated_probes_and_fence_detached_candidates() {
    let now = Instant::now().into_std();
    let client_id = Fingerprint::from_bytes([1; 32]);
    let server_id = Fingerprint::from_bytes([2; 32]);
    let open = |direct_start: bool| {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let (endpoint, routes) = if direct_start {
            PacketRoutes::direct_client(socket).unwrap()
        } else {
            let pair = PacketRoutes::websocket(None).unwrap();
            pair.1.attach_listener(socket).unwrap();
            pair
        };
        let observation = Arc::new(Observation::default());
        observation.udp.send_replace(true);
        let (probes, relay) = {
            let listener = routes.0.listener.as_ref().unwrap().lock().unwrap();
            let owner = listener.shared.as_ref().unwrap();
            let mut probes = owner.probes(&observation, client_id, server_id).unwrap();
            assert!(probes.stage_test_loopback(&owner.port, now));
            let relay = Negotiated {
                routes: Arc::downgrade(&routes.0),
                observation,
                transport: Some(Transport::Shared(owner.port.relay_port().unwrap())),
            };
            (probes, relay)
        };
        (endpoint, routes, relay, addr, dispatch(probes))
    };
    let (_client, calling, relay, local, (mut client, mut replies)) = open(true);
    let (_server, serving, responder, remote, (mut server, mut requests)) = open(false);
    server.bind_responder(&serving).unwrap();
    let answer = server
        .accept(client.begin(now).unwrap(), now, || true)
        .unwrap();
    // The relay switches to WebSocket before the answer arrives. Only
    // its UDP subscription goes away. The direct listener is still open.
    let observation = relay.observation.clone();
    drop(relay);
    {
        let listener = calling.0.listener.as_ref().unwrap().lock().unwrap();
        let owner = listener.shared.as_ref().unwrap();
        assert!(owner.probes(&observation, client_id, server_id).is_none());
    }
    let now = now + std::time::Duration::from_millis(2001);
    assert!(
        client.finish(answer, now).is_ok(),
        "relay UDP loss cancelled the pending direct offer"
    );
    server.tick(now).unwrap();
    client.tick(now).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            tokio::select! {
                Some(packet)=requests.recv()=> {server.receive(&packet,now);}
                Some(packet)=replies.recv()=> {
                    if let Some((candidate,live))=client.candidate(&calling,&packet,now) {
                        assert_eq!(candidate.remote(),remote);
                        assert_eq!(server.claim(local.into(),now),Some(RouteOwner::PunchedDirect));
                        assert!(live());
                        calling.detach_listener();
                        assert!(!live());
                        assert!(server.live());
                        responder.observation.invalidate();
                        assert!(!server.live());
                        break;
                    }
                }
            }
        }
    })
    .await
    .unwrap();
}

#[cfg(test)]
mod ipv6_tests;
