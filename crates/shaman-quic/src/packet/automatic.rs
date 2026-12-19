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

#[derive(Clone, PartialEq, Eq)]
struct Sources {
    default: Ipv6Addr,
    interface: Option<(String, Option<u32>)>,
    alternatives: Vec<Ipv6Addr>,
}

impl Sources {
    fn discover(default: Ipv6Addr, relay: SocketAddr) -> Option<Self> {
        let mut sources = Self {
            default,
            interface: None,
            alternatives: vec![],
        };
        if !shared::probes::eligible((default, relay.port()).into()) {
            return None;
        }
        if let Ok(interfaces) = if_addrs::get_if_addrs()
            && let Some(selected) = interfaces.iter().find(|i| i.ip() == default)
        {
            sources.interface = Some((selected.name.clone(), selected.index));
            for entry in &interfaces {
                if entry.is_oper_up()
                    && entry.name == selected.name
                    && entry.index == selected.index
                    && let IpAddr::V6(ip) = entry.ip()
                    && ip != default
                    && shared::probes::eligible((ip, relay.port()).into())
                {
                    sources.alternatives.push(ip);
                }
            }
            sources.alternatives.sort_unstable();
            sources.alternatives.dedup();
        }
        Some(sources)
    }
}

// A grant may finish after a different leg discovered a new network.
// Only grants sharing this snapshot may update its preference.
pub(super) struct Network {
    sources: Sources,
    preferred: Mutex<Option<IpAddr>>,
}

pub(super) struct SocketOwner {
    network: Option<Arc<Network>>,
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
            network: None,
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
pub(super) struct Observation {
    invalidated: AtomicBool,
    retired: AtomicBool,
    udp: tokio::sync::watch::Sender<bool>,
    reflection: Mutex<Option<Reflection>>,
    ready: watch::Sender<bool>,
}

impl Observation {
    pub(super) fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
        self.clear();
    }

    fn clear(&self) {
        self.udp.send_replace(false);
        self.reflection.lock().unwrap().take();
        self.ready.send_replace(false);
    }

    fn record(&self, reflection: Reflection) {
        *self.reflection.lock().unwrap() = Some(reflection);
        self.ready
            .send_if_modified(|ready| !std::mem::replace(ready, true));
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
        if let Some(Transport::Shared(port)) = &mut self.transport
            && port.sources.len() > 1
        {
            port.sources.next();
        }
    }
    fn missed_check(&self) {
        // The relay is already sending over WebSocket. A new viewer must
        // wait for the recheck or a fresh grant. An offer already in flight
        // keeps its own reflection on this listener.
        self.observation.clear();
    }
    fn reflected(&self, observed: SocketAddr) {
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
                    if let Some(network) = &port.network {
                        let Some(network) = network.upgrade() else {
                            return;
                        };
                        *network.preferred.lock().unwrap() = port.source();
                    }
                    port.source()
                }
                _ => None,
            };
            let first = mark();
            if (shared::probes::eligible(observed)
                || (shared.test_loopback() && observed.ip().is_loopback()))
                && let Some(mut reflection) =
                    shared.port.reflected(observed, Instant::now().into_std())
            {
                if let Some(ip) = source
                    && let Some(network) = &shared.network
                {
                    reflection.source = Some((ip, Arc::downgrade(network)));
                }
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
    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        if self.observation.invalidated.load(Ordering::Acquire) {
            return false;
        }
        match &self.transport {
            Some(Transport::Shared(port)) => port.send(to, wire),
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
                let sources = shared.test_sources.clone().or(sources);
                if let Some(sources) = sources.filter(|_| shared.local.ip().is_unspecified()) {
                    if shared.network.as_ref().is_none_or(|n| n.sources != sources) {
                        shared.network = Some(Arc::new(Network {
                            sources,
                            preferred: Mutex::default(),
                        }));
                    }
                    let network = shared.network.as_ref()?;
                    let preferred = *network.preferred.lock().unwrap();
                    let sources = &network.sources;
                    let candidates = std::iter::once(sources.default)
                        .chain(sources.alternatives.iter().copied())
                        .map(IpAddr::V6);
                    port.sources = preferred
                        .into_iter()
                        .chain(candidates.filter(|ip| Some(*ip) != preferred))
                        .take(3)
                        .collect::<Vec<_>>()
                        .into_iter();
                    port.network = Some(Arc::downgrade(network));
                } else {
                    shared.network = None;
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
        let mut staged = observation.reflection.lock().unwrap();
        if let Some(offer) = offer
            && !staged.as_ref()?.accepts(offer)
        {
            traversal_event!(
                "server candidate family or policy mismatch listener={} peer_v4={:?} peer_v6={:?}",
                shared.local,
                offer.ipv4,
                offer.ipv6
            );
            return None;
        }
        let reflection = staged.take()?;
        observation.ready.send_replace(false);
        if !probes.stage(reflection, Instant::now().into_std()) {
            return None;
        }
        Some(dispatch(probes))
    }
}

impl ClientPaths {
    /// Fence every old echo before publishing new device facts to the
    /// traversal driver. A foreground return needs fresh validation too.
    pub(crate) fn refresh_ports(&self, foreground: bool, network_changed: bool) {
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
                shared.network = None;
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
            if foreground {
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
                observation.invalidate();
                observation = Arc::default();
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
        #[cfg(any(test, feature = "test-support"))]
        let loopback = routes
            .0
            .listener
            .as_ref()?
            .lock()
            .unwrap()
            .shared
            .as_ref()?
            .test_loopback();
        #[cfg(not(any(test, feature = "test-support")))]
        let loopback = false;
        if !permitted() || !Probes::valid_offer(&offer, loopback) {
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
    relay.reflected(observed);
    assert!(*observation.ready.borrow());
    relay.missed_check();
    assert!(!*observation.ready.borrow(), "view opened during recheck");
    assert!(observation.reflection.lock().unwrap().is_none());
    assert!(!observation.retired.load(Ordering::Acquire));
    relay.reflected(observed);
    assert!(*observation.ready.borrow());
    assert!(observation.reflection.lock().unwrap().is_some());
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
        client.finish(answer, now),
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
                        assert!(server.claim(local,now));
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

#[tokio::test]
async fn ipv6_shared_reflection_retries_another_source_without_rebinding() {
    let Ok(reflector) = tokio::net::UdpSocket::bind("[::1]:0").await else {
        return;
    };
    let relay = reflector.local_addr().unwrap();
    let socket = UdpSocket::bind("[::]:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let (_endpoint, routes) = PacketRoutes::websocket(None).unwrap();
    routes.attach_listener(socket).unwrap();
    // Model an unavailable default address without changing host networking.
    let default = "2001:db8::1".parse().unwrap();
    let local = std::net::Ipv6Addr::LOCALHOST;
    routes.set_test_sources(default, vec![local]);
    let mut leg = Negotiated {
        routes: Arc::downgrade(&routes.0),
        observation: Arc::default(),
        transport: None,
    };
    let wire = [1; 72];
    assert!(leg.bind_relay(relay, [1; 11]));
    assert!(!leg.send(relay, &wire));
    leg.retry_source();
    assert!(leg.send(relay, &wire));
    let mut buf = [0; 72];
    let (_, from) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        reflector.recv_from(&mut buf),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(from, SocketAddr::from((local, port)));
    // A translated public address is not a local source.
    leg.reflected("[2001:db8::ffff]:31220".parse().unwrap());
    assert!(leg.bind_relay(relay, [1; 11]));
    assert!(leg.send(relay, &wire), "reuse the validated local address");
    let old = leg;
    let mut leg = Negotiated {
        routes: Arc::downgrade(&routes.0),
        observation: Arc::default(),
        transport: None,
    };
    routes.set_test_sources(default, vec![local, "2001:db8::2".parse().unwrap()]);
    assert!(leg.bind_relay(relay, [2; 11]));
    assert!(
        !leg.send(relay, &[2; 72]),
        "new address set starts with the OS choice"
    );
    old.reflected("[2001:db8::ffff]:31220".parse().unwrap());
    assert!(
        !old.send(relay, &wire),
        "the retired route must stop sending"
    );
}
