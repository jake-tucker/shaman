//! Connect a proven leg to the packet endpoint. Keep the WebSocket alive
//! while the optional port negotiates, validates, or disappears.
use super::*;
use shaman_identity::Fingerprint;
use shaman_pairing::probes::{ProbeAnswer, ProbeOffer};
use shaman_pairing::{DirectProxies, relay::PacketPort};
use shared::{
    Kind, Port, RelayPort, SharedSockets,
    probes::{Probes, Reflection},
};
use tokio::{
    sync::{mpsc, watch},
    time::Instant,
};

pub(super) struct SocketOwner {
    pub(super) port: Port,
    sockets: SharedSockets,
}

impl fmt::Debug for SocketOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("shared UDP socket")
    }
}

impl SocketOwner {
    pub(super) fn new(socket: UdpSocket, serving: bool) -> io::Result<Self> {
        let sockets = SharedSockets::default();
        let proxies = DirectProxies::from_environment();
        let port = sockets.port(socket, None, true, move |kind, addr| {
            (serving && kind == Kind::Quic) || proxies.for_address(addr).is_none()
        })?;
        Ok(Self { port, sockets })
    }
}

#[derive(Default)]
pub(super) struct Observation {
    invalidated: AtomicBool,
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
        self.bind_route(route)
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
            mark();
        } else if let Some(inner) = self.routes.upgrade()
            && let Some(listener) = &inner.listener
            && let Some(shared) = &listener.lock().unwrap().shared
            && !self.observation.invalidated.load(Ordering::Acquire)
        {
            mark();
            if shared::probes::eligible(observed)
                && let Some(reflection) = shared.port.reflected(observed, Instant::now().into_std())
            {
                self.observation.record(reflection);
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
            if !self.0.serving && listener.lock().unwrap().shared.is_none() {
                // Ask the OS which source address reaches this grant. The
                // actual port stays unconnected for probes and QUIC.
                let route = bind()?;
                route.connect(relay).ok()?;
                let local = route.local_addr().ok()?.ip();
                self.attach_listener(UdpSocket::bind((local, 0)).ok()?)
                    .ok()?;
            }
            if let Some(shared) = &listener.lock().unwrap().shared
                && shared.port.supports(relay)
            {
                return Some(Transport::Shared(shared.port.relay_port().ok()?));
            }
        }
        let socket = bind()?;
        socket.connect(relay).ok()?;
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
        let weak = Arc::downgrade(&observation);
        let mut probes = shared.sockets.probes(client, server, move || {
            weak.upgrade()
                .is_some_and(|o| !o.invalidated.load(Ordering::Acquire) && *o.udp.borrow())
        });
        let mut staged = observation.reflection.lock().unwrap();
        if let Some(offer) = offer
            && !staged.as_ref()?.accepts(offer)
        {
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
        if network_changed
            && self
                .routes
                .0
                .listener
                .as_ref()
                .is_some_and(|l| l.lock().unwrap().fixed.is_none())
        {
            self.routes.detach_listener();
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
        let observation = self.routes.observation(owner)?;
        let mut ready = observation.ready.subscribe();
        loop {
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
        if !permitted() || !Probes::valid_offer(&offer, false) {
            return None;
        }
        let routes = PacketRoutes(slot.routes.upgrade()?);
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
async fn attached_sockets_dispatch_authenticated_probes_and_fence_detached_candidates() {
    let now = Instant::now().into_std();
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
        let probes = {
            let listener = routes.0.listener.as_ref().unwrap().lock().unwrap();
            let owner = listener.shared.as_ref().unwrap();
            let mut probes = owner.sockets.probes(
                Fingerprint::from_bytes([1; 32]),
                Fingerprint::from_bytes([2; 32]),
                || true,
            );
            assert!(probes.stage_test_loopback(&owner.port, now));
            probes
        };
        (endpoint, routes, addr, dispatch(probes))
    };
    let (_client, calling, local, (mut client, mut replies)) = open(true);
    let (_server, serving, remote, (mut server, mut requests)) = open(false);
    server.bind_responder(&serving).unwrap();
    let answer = server
        .accept(client.begin(now).unwrap(), now, || true)
        .unwrap();
    assert!(client.finish(answer, now));
    server.tick(now).unwrap();
    client.tick(now).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            tokio::select! {
                Some(packet)=requests.recv()=> {server.receive(&packet,now);}
                Some(packet)=replies.recv()=> {
                    if let Some((candidate,live))=client.candidate(&calling,&packet,now) {
                        assert_eq!(candidate,remote);
                        assert!(server.claim(local,now));
                        assert!(live());
                        calling.detach_listener();
                        assert!(!live());
                        break;
                    }
                }
            }
        }
    })
    .await
    .unwrap();
}
