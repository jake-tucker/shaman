//! Packet join adapter. A leg is a network path, never a second QUIC
//! endpoint. Only noq demultiplexes destination CIDs (including rotations),
//! authenticates packets and sends PATH_STATUS on the original connection.
//! Synthetic tuples are local to this socket and never reach the network.
mod automatic;
pub mod shared;
pub mod traversal;
use crate::{
    ClientMultipathCoordinator, ClientMultipathHandle, MultipathConfig, MultipathError, PolicyCut,
    RouteDescriptor, RouteOwner, RoutePolicy, ServerMultipathCoordinator, ServerMultipathHandle,
    ServerRouteRegistry,
};
use futures_util::task::AtomicWaker;
use noq::{AsyncUdpSocket, Endpoint, EndpointConfig, Runtime, TokioRuntime, UdpSender, udp};
use shaman_pairing::relay::{FramedFallback, PacketLeg};
use shaman_relay_protocol::v3::{Leg, MAX_PACKET_LEN, Token};
use std::{
    collections::HashMap,
    fmt,
    io::{self, IoSliceMut},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    num::NonZeroUsize,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
};

/// Reserve 0/8 on this adapter only, including mapped addresses. Never
/// reuse a tuple, even after a cut or failed validation. A delayed transmit
/// to a former virtual address must never fall through to UDP.
fn virtual_remote(remote: SocketAddr) -> bool {
    matches!(remote.ip().to_canonical(),std::net::IpAddr::V4(ip) if ip.octets()[0]==0)
}

#[derive(Default)]
struct Ready {
    queue: Mutex<std::collections::VecDeque<SocketAddr>>,
    endpoint: AtomicWaker,
}

// PacketLeg already has an age-bounded receive queue. Queue at most
// one readiness notification per leg, and poll only the ready ones.
struct Signal {
    remote: SocketAddr,
    ready: Weak<Ready>,
    queued: AtomicBool,
}
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref()
    }
    fn wake_by_ref(self: &Arc<Self>) {
        if let Some(r) = self.ready.upgrade()
            && !self.queued.swap(true, Ordering::AcqRel)
        {
            r.queue.lock().unwrap().push_back(self.remote);
            r.endpoint.wake();
        }
    }
}

struct Entry {
    leg: Option<PacketLeg>,
    observation: Arc<automatic::Observation>,
    association: Token<32>,
    lost: Option<tokio::sync::oneshot::Sender<PacketLeg>>,
    owner: RouteOwner,
    signal: Arc<Signal>,
    claimed: Claim,
}

// Pointer identity still fences the claim. The weak handle lets a suspect
// leg distinguish application traffic from transport-only keepalives.
type ConnectionId = Arc<noq::WeakConnectionHandle>;
type Claim = Arc<OnceLock<(ConnectionId, Scheduler)>>;

#[derive(Clone)]
enum Scheduler {
    Client(ClientMultipathHandle),
    Server(ServerMultipathHandle),
}

/// A hint can wait behind a policy cut or a relay replacement. The virtual
/// address identifies one generation and is never reused by this adapter.
pub(crate) struct RelayFallback {
    routes: Weak<Inner>,
    remote: SocketAddr,
    fallback: FramedFallback,
}

impl RelayFallback {
    pub(crate) fn probe(self, conn: &noq::Connection, id: noq::PathId, owner: RouteOwner) {
        let Some(routes) = self.routes.upgrade() else {
            return;
        };
        let live = {
            let table = routes.table.lock().unwrap();
            table.entries.get(&self.remote).is_some_and(|entry| {
                entry.owner == owner
                    && entry
                        .leg
                        .as_ref()
                        .is_some_and(|leg| !leg.is_closed() && !leg.terminated())
            })
        };
        // QUIC can synchronously poll this adapter. Never enter it under
        // the route table lock.
        if live
            && self.fallback.is_current()
            && let Some(path) = conn.path(id)
        {
            path.probe_stalled_streams(self.remote);
        }
    }
}

#[derive(Default)]
struct Table {
    next: u64,
    entries: HashMap<SocketAddr, Entry>,
}

struct Inner {
    table: Mutex<Table>,
    ready: Arc<Ready>,
    config: MultipathConfig,
    serving: bool,
    runtime: tokio::runtime::Handle,
    v6: bool,
    listener: Option<Arc<Mutex<Listener>>>,
    shared: Option<Arc<shared::Binding>>,
}

#[derive(Clone)]
pub struct PacketRoutes(Arc<Inner>);

impl fmt::Debug for PacketRoutes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PacketRoutes")
    }
}

/// Dropping this lease fences both directions synchronously, before telling
/// the owning scheduler. The packet pump owns the only datagram queues.
pub struct PacketPath {
    relay: String,
    routes: PacketRoutes,
    loss: tokio::sync::oneshot::Receiver<PacketLeg>,
    route: RouteDescriptor,
    association: Token<32>,
    claimed: Claim,
}

impl PacketPath {
    pub fn route(&self) -> RouteDescriptor {
        self.route
    }
    /// Accept only a proven successor of this exact leg. A replacement
    /// receives a fresh tuple and must run path validation again.
    pub fn replace(&mut self, leg: PacketLeg) -> io::Result<()> {
        let (association, _, generation) = leg.association();
        if self.association != association
            || self
                .route
                .owner
                .relay_generation()
                .and_then(|g| g.checked_add(1))
                != Some(generation)
        {
            return Err(io::Error::other("stale packet generation"));
        }
        *self = self.routes.insert(leg, Some(self))?;
        Ok(())
    }

    /// Drive one serving lease until policy cut, release, or loss without
    /// recovery. Dropping the future also releases an unclaimed route.
    pub async fn serve(mut self, handshake_timeout: std::time::Duration) {
        if !self.routes.0.serving {
            return;
        }
        // The relay join can precede the first QUIC Initial. Give a peer the
        // serving handshake budget to claim this lease. Path validation has
        // its own shorter deadline once a connection exists.
        let deadline = tokio::time::sleep(handshake_timeout);
        tokio::pin!(deadline);
        loop {
            let lost = tokio::select! {
                result = &mut self.loss => match result {
                    Ok(lost) => lost,
                    Err(_) => return,
                },
                () = &mut deadline, if self.claimed.get().is_none() => {
                    if self.claimed.get().is_none() {
                        shaman_pairing::traversal_event!(
                            "server unclaimed relay expired owner={:?} handshake_timeout={handshake_timeout:?}",
                            self.route.owner
                        );
                        return;
                    }
                    continue;
                }
            };
            let Ok(candidate) = lost.reprove().await else {
                return;
            };
            if self.replace(candidate).is_err() {
                return;
            }
        }
    }

    /// Only available after the server has authenticated the connection or path.
    pub fn server(&self) -> Option<ServerMultipathHandle> {
        let table = self.routes.0.table.lock().unwrap();
        match table.entries.get(&self.route.tuple.remote())?.claimed.get() {
            Some((_, Scheduler::Server(handle))) => Some(handle.clone()),
            _ => None,
        }
    }
}

impl Drop for PacketPath {
    fn drop(&mut self) {
        self.routes.remove(self.route.tuple.remote());
    }
}

impl PacketRoutes {
    /// Both endpoints use noq’s default non-empty CIDs. Multipath negotiation
    /// rejects peers that try to open additional paths with empty CIDs.
    pub fn bind(
        socket: UdpSocket,
        server: Option<noq::ServerConfig>,
        config: MultipathConfig,
    ) -> io::Result<(Endpoint, Self)> {
        socket.set_nonblocking(true)?;
        Self::open(
            TokioRuntime.wrap_udp_socket(socket)?,
            server,
            config,
            None,
            None,
        )
    }

    /// Keep the original family and socket across a direct start and a
    /// later relay handoff. Other connections can share this dialer.
    pub(crate) fn direct_client(socket: UdpSocket) -> io::Result<(Endpoint, Self)> {
        let listener = Arc::new(Mutex::new(Listener {
            fixed: Some(socket.local_addr()?),
            ..Listener::default()
        }));
        let (endpoint, routes) = Self::open(
            Box::new(Detached(listener.clone())),
            None,
            MultipathConfig::default(),
            Some(listener),
            None,
        )?;
        routes.attach_listener(socket)?;
        Ok((endpoint, routes))
    }

    /// Start a packet endpoint without opening a network port. A serving
    /// endpoint can adopt and release a direct listener independently.
    pub fn websocket(server: Option<noq::ServerConfig>) -> io::Result<(Endpoint, Self)> {
        let listener = Arc::new(Mutex::new(Listener::default()));
        Self::open(
            Box::new(Detached(listener.clone())),
            server,
            MultipathConfig::default(),
            Some(listener),
            None,
        )
    }

    pub fn attach_listener(&self, socket: UdpSocket) -> io::Result<()> {
        let listener = self
            .0
            .listener
            .as_ref()
            .ok_or_else(|| io::Error::other("fixed socket"))?;
        socket.set_nonblocking(true)?;
        let shared = automatic::SocketOwner::new(socket.try_clone()?, self.0.serving)?;
        let direct = TokioRuntime.wrap_udp_socket(socket)?;
        let mut listener = listener.lock().unwrap();
        if listener.socket.is_some() {
            return Err(io::Error::other("listener already attached"));
        }
        listener.shared = Some(shared);
        listener.socket = Some(direct);
        let reader = listener.reader.take();
        drop(listener);
        if let Some(reader) = reader {
            reader.wake();
        }
        Ok(())
    }

    pub fn detach_listener(&self) {
        if let Some(listener) = &self.0.listener {
            let mut listener = listener.lock().unwrap();
            // Closing the subscriptions wakes each UDP driver with EOF.
            // Retire the local observations before releasing the OS socket.
            if let Some(owner) = listener.shared.take() {
                owner.port.retire();
            }
            listener.socket = None;
            listener.senders.clear();
        }
    }

    fn open(
        direct: Box<dyn AsyncUdpSocket>,
        server: Option<noq::ServerConfig>,
        config: MultipathConfig,
        listener: Option<Arc<Mutex<Listener>>>,
        shared: Option<Arc<shared::Binding>>,
    ) -> io::Result<(Endpoint, Self)> {
        config.validate().map_err(io::Error::other)?;
        let routes = Self(Arc::new(Inner {
            table: Mutex::default(),
            ready: Arc::default(),
            config,
            runtime: tokio::runtime::Handle::current(),
            serving: server.is_some(),
            v6: direct.local_addr()?.is_ipv6(),
            listener,
            shared,
        }));
        let socket = Socket {
            direct,
            routes: routes.clone(),
            direct_first: false,
        };
        let mut endpoint_config = EndpointConfig::default();
        if routes.0.shared.is_some() || routes.0.listener.is_some() {
            endpoint_config.grease_quic_bit(false);
        }
        let endpoint = Endpoint::new_with_abstract_socket(
            endpoint_config,
            server,
            Box::new(socket),
            Arc::new(TokioRuntime),
        )?;
        Ok((endpoint, routes))
    }

    pub(crate) fn transport(&self) -> noq::TransportConfig {
        let mut tc = if self.0.serving {
            self.0.config.build_server_transport()
        } else {
            self.0.config.build_client_transport()
        };
        tc.initial_mtu(MAX_PACKET_LEN as u16)
            .min_mtu(MAX_PACKET_LEN as u16)
            .mtu_discovery_config(None)
            .enable_segmentation_offload(false);
        tc
    }

    /// Accept one reach on a fresh socket. The caller keeps reading the
    /// independent wait while this proof and admission are in flight.
    pub async fn accept_demand(
        &self,
        dialer: &shaman_pairing::relay::PacketDialer<'_>,
        signer: &shaman_identity::IdentitySigner,
        join: Token<32>,
    ) -> io::Result<PacketPath> {
        if !self.0.serving {
            return Err(io::Error::other("not a serving endpoint"));
        }
        let leg = dialer
            .accept(signer, join)
            .await
            .map_err(|_| io::Error::other("packet join refused"))?;
        self.install(leg)
    }

    /// The opaque, full-width association token is only used for equality.
    /// Give each admitted leg a local serial instead of truncating a token
    /// into a public scheduler ID. No former lease can remove its successor.
    pub fn install(&self, leg: PacketLeg) -> io::Result<PacketPath> {
        if leg.association().2 != 1 {
            return Err(io::Error::other("missing original packet route"));
        }
        self.insert(leg, None)
    }

    fn insert(&self, mut leg: PacketLeg, previous: Option<&PacketPath>) -> io::Result<PacketPath> {
        let (association, role, generation) = leg.association();
        if self.0.serving != (role == Leg::Serving) {
            return Err(io::Error::other("wrong packet leg role"));
        }
        let mut table = self.0.table.lock().unwrap();
        // Replacement exchanges one slot, even at capacity. Require the
        // exact lease to still exist: a concurrent cut must win over recovery.
        let old = previous.map(|p| p.route.tuple.remote());
        if let Some(path) = previous {
            let current = table.entries.get(&path.route.tuple.remote());
            if !current.is_some_and(|e| {
                e.owner == path.route.owner
                    && Arc::ptr_eq(&e.claimed, &path.claimed)
                    && e.leg.as_ref().is_none_or(|l| !l.terminated())
            }) {
                return Err(io::Error::other("retired packet route"));
            }
        }
        if (old.is_none() && table.entries.len() >= 256)
            || table
                .entries
                .iter()
                .any(|(addr, e)| Some(*addr) != old && e.association == association)
        {
            return Err(io::Error::other("packet route unavailable"));
        }
        table.next += 1;
        let id = table.next;
        let ip = Ipv4Addr::from(
            u32::try_from(id / 65535 + 1)
                .ok()
                .filter(|i| *i < 1 << 24)
                .ok_or_else(|| io::Error::other("packet route space exhausted"))?,
        );
        let mut remote = SocketAddr::new(ip.into(), (id % 65535 + 1) as u16);
        if self.0.v6 {
            remote.set_ip(ip.to_ipv6_mapped().into());
        }
        let claimed = previous.map(|p| p.claimed.clone()).unwrap_or_default();
        let owner = RouteOwner::Relay {
            association_id: previous
                .and_then(|p| p.route.owner.relay_association_id())
                .unwrap_or(id),
            generation,
        };
        let signal = Arc::new(Signal {
            remote,
            ready: Arc::downgrade(&self.0.ready),
            queued: false.into(),
        });
        // Detach under the same lock as insertion. Neither the old lease's
        // Drop nor a late wake can cut its successor. The schedulers advance
        // generation on validation, before abandoning the previous QUIC path.
        if let Some(addr) = old {
            self.detach(&mut table, addr);
        }
        let (lost, loss) = tokio::sync::oneshot::channel();
        let routes = Arc::downgrade(&self.0);
        let claim = Arc::downgrade(&claimed);
        leg.on_framed_fallback(move |fallback| {
            let Some(claim) = claim.upgrade() else {
                return;
            };
            let Some((_, scheduler)) = claim.get() else {
                return;
            };
            let hint = RelayFallback {
                routes: routes.clone(),
                remote,
                fallback,
            };
            match scheduler {
                Scheduler::Client(handle) => handle.relay_fallback(hint),
                Scheduler::Server(handle) => handle.relay_fallback(hint),
            }
        });
        let relay = leg.relay_address().to_owned();
        let observation = Arc::new(automatic::Observation::default());
        if self.0.shared.is_none() && relay.starts_with("https://") {
            self.activate(&leg, observation.clone());
        }
        table.entries.insert(
            remote,
            Entry {
                leg: Some(leg),
                observation,
                association,
                lost: Some(lost),
                owner,
                signal: signal.clone(),
                claimed: claimed.clone(),
            },
        );
        signal.wake();
        Ok(PacketPath {
            relay,
            routes: self.clone(),
            association,
            loss,
            claimed,
            route: RouteDescriptor::from_remote(owner, remote),
        })
    }

    fn detach(&self, table: &mut Table, remote: SocketAddr) -> Option<Entry> {
        let entry = table.entries.remove(&remote)?;
        entry.signal.queued.store(true, Ordering::Release);
        self.0.ready.queue.lock().unwrap().retain(|a| *a != remote);
        Some(entry)
    }

    fn remove(&self, remote: SocketAddr) {
        if let Some(entry) = self.detach(&mut self.0.table.lock().unwrap(), remote) {
            self.retire(entry);
        }
    }

    fn retire(&self, entry: Entry) {
        if let Some(leg) = entry.leg {
            self.0.runtime.spawn(async move {
                let _ = leg.release().await;
            });
        }
        if let Some((_, scheduler)) = entry.claimed.get() {
            let scheduler = scheduler.clone();
            let association_id = entry.owner.relay_association_id().unwrap();
            let cut = match entry.owner.relay_generation().unwrap().checked_add(1) {
                Some(min_generation) => PolicyCut::SupersedeRelayGeneration {
                    association_id,
                    min_generation,
                },
                None => PolicyCut::RevokeRelayAssociation { association_id },
            };
            self.0.runtime.spawn(async move {
                match scheduler {
                    Scheduler::Client(h) => h.apply_policy_cut(cut).await,
                    Scheduler::Server(h) => h.apply_policy_cut(cut).await,
                }
                .ok();
            });
        }
    }

    pub(crate) fn owner(&self, remote: SocketAddr) -> Option<RouteOwner> {
        if !virtual_remote(remote) {
            return Some(RouteOwner::Direct);
        }
        self.0
            .table
            .lock()
            .unwrap()
            .entries
            .get(&remote)
            .filter(|e| e.leg.as_ref().is_some_and(|l| !l.is_closed()))
            .map(|e| e.owner)
    }

    // Called after the full handshake or a locally authenticated QUIC path
    // event. A relay-supplied token or a CID by itself never claims a peer.
    fn claim(
        &self,
        remote: SocketAddr,
        id: ConnectionId,
        scheduler: Scheduler,
    ) -> Option<RouteOwner> {
        if !virtual_remote(remote) {
            return Some(RouteOwner::Direct);
        }
        let table = self.0.table.lock().unwrap();
        let entry = table
            .entries
            .get(&remote)
            .filter(|e| e.leg.as_ref().is_some_and(|l| !l.is_closed()))?;
        let (current, _) = entry.claimed.get_or_init(|| (id.clone(), scheduler));
        Arc::ptr_eq(current, &id).then_some(entry.owner)
    }

    // A terminal cut must release every owned association even if QUIC's
    // one CONNECTION_CLOSE datagram is lost on a failed path. A driver holds
    // its connection until closed, so do not wait for every handle to drop.
    fn drive(
        &self,
        conn: &noq::Connection,
        id: ConnectionId,
        driver: impl Future<Output = ()> + Send + 'static,
    ) {
        let conn = conn.clone();
        let routes = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = driver => {},
                _ = conn.closed() => {},
            }
            // Collect and detach under one lock. A replacement racing the
            // connection's shutdown must either be included or be rejected.
            let mut table = routes.0.table.lock().unwrap();
            let owned: Vec<_> = table
                .entries
                .iter()
                .filter_map(|(remote, entry)| {
                    let (current, _) = entry.claimed.get()?;
                    Arc::ptr_eq(current, &id).then_some(*remote)
                })
                .collect();
            for addr in owned {
                if let Some(entry) = routes.detach(&mut table, addr) {
                    routes.retire(entry);
                }
            }
        });
    }

    pub(crate) fn server(
        &self,
        conn: &noq::Connection,
        remote: SocketAddr,
    ) -> Option<(RouteOwner, ServerMultipathHandle)> {
        let owner = self.owner(remote)?;
        let registry = ServerRouteRegistry::default();
        let (mut handle, mut driver) = ServerMultipathCoordinator::attach(
            conn.clone(),
            owner,
            registry.clone(),
            RoutePolicy::default(),
            self.0.config.clone(),
        )
        .ok()?;
        // The client knows when the app sleeps and owns the idle timer.
        // The server still monitors ACK progress for outstanding data.
        driver.initiate_idle_ping = false;
        handle.probes = Some(Arc::new(traversal::Responder::new(self)));
        let id = Arc::new(conn.weak_handle());
        self.claim(remote, id.clone(), Scheduler::Server(handle.clone()))?;
        let routes = self.clone();
        let scheduler = handle.clone();
        let claim_id = id.clone();
        registry.set_classifier(move |tuple| {
            let addr = tuple.remote();
            if !virtual_remote(addr)
                && routes.binding().is_some()
                && let Some(slot) = &scheduler.probes
            {
                return slot.classify(tuple);
            }
            routes.claim(addr, claim_id.clone(), Scheduler::Server(scheduler.clone()))
        });
        self.drive(conn, id, driver.run());
        Some((owner, handle))
    }

    pub(crate) fn client(
        &self,
        conn: &noq::Connection,
        remote: SocketAddr,
    ) -> Result<ClientPaths, MultipathError> {
        let owner = self
            .owner(remote)
            .ok_or(MultipathError::CoordinatorStopped)?;
        let (handle, driver, _) = ClientMultipathCoordinator::attach(
            conn.clone(),
            RouteDescriptor::from_remote(owner, remote),
            RoutePolicy::default(),
            self.0.config.clone(),
        )?;
        let id = Arc::new(conn.weak_handle());
        self.claim(remote, id.clone(), Scheduler::Client(handle.clone()))
            .ok_or(MultipathError::PolicyDenied(owner))?;
        self.drive(conn, id.clone(), driver.run());
        Ok(ClientPaths {
            routes: self.clone(),
            id,
            handle,
        })
    }
}

#[derive(Clone)]
pub struct ClientPaths {
    routes: PacketRoutes,
    id: ConnectionId,
    pub handle: ClientMultipathHandle,
}
impl ClientPaths {
    pub(crate) fn has_validated_backup(&self) -> bool {
        let backup = self.handle.observed.borrow().backup;
        backup.is_some_and(|owner| self.has_live_leg(owner))
    }

    pub(crate) fn backup_answered_since(&self, start: std::time::Instant) -> bool {
        let response = self.handle.observed.borrow().backup_response;
        response.is_some_and(|(owner, at)| at >= start && self.has_live_leg(owner))
    }

    pub(crate) fn backup_observations(
        &self,
        quic: &noq::Connection,
    ) -> Vec<shaman_pairing::CustomBackupObservation> {
        let observed = self.handle.observed.borrow().clone();
        observed
            .backups
            .into_iter()
            .filter_map(|backup| {
                let (kind, local_relay_udp, live_leg) = if backup.owner.is_relay() {
                    let local_udp = self.local_udp_for(backup.owner);
                    (
                        shaman_pairing::CarrierKind::Http3Relay,
                        local_udp,
                        local_udp.is_some(),
                    )
                } else {
                    (shaman_pairing::CarrierKind::Http3DirectQuic, None, true)
                };
                if backup.owner.is_relay() && !live_leg {
                    return None;
                }
                let smoothed_rtt = quic
                    .path_stats(backup.path_id)
                    .and_then(|s| s.smoothed_rtt.zip(s.rtt_sample_at));
                Some(shaman_pairing::CustomBackupObservation {
                    route_id: backup.route_id,
                    kind,
                    local_relay_udp,
                    state: backup.state,
                    last_validation_at: backup.last_validation_at,
                    smoothed_rtt,
                })
            })
            .collect()
    }

    pub(crate) fn has_live_leg(&self, owner: RouteOwner) -> bool {
        self.live_carrier(owner).is_some()
    }

    fn live_carrier(&self, owner: RouteOwner) -> Option<shaman_pairing::relay::PacketCarrier> {
        self.routes
            .0
            .table
            .lock()
            .unwrap()
            .entries
            .values()
            .find(|e| {
                e.owner == owner
                    && e.leg.as_ref().is_some_and(|leg| !leg.is_closed())
                    && e.claimed
                        .get()
                        .is_some_and(|(id, _)| Arc::ptr_eq(id, &self.id))
            })?
            .leg
            .as_ref()
            .map(PacketLeg::carrier)
    }

    pub async fn install(&self, leg: PacketLeg) -> io::Result<PacketPath> {
        let path = self.routes.install(leg)?;
        self.validate(&path).await.map_err(io::Error::other)?;
        Ok(path)
    }

    fn claim(&self, path: &PacketPath) -> Result<(), MultipathError> {
        if !Arc::ptr_eq(&self.routes.0, &path.routes.0)
            || self
                .routes
                .claim(
                    path.route.tuple.remote(),
                    self.id.clone(),
                    Scheduler::Client(self.handle.clone()),
                )
                .is_none()
        {
            return Err(MultipathError::PolicyDenied(path.route.owner));
        }
        Ok(())
    }

    pub async fn validate(
        &self,
        path: &PacketPath,
    ) -> Result<(crate::RouteId, noq::PathId), MultipathError> {
        self.claim(path)?;
        self.handle.open_and_validate_standby(path.route).await
    }

    /// Claim the lease for this connection before consuming any reserved
    /// path ID and peer CID. Promotion still requires both endpoints to validate.
    pub async fn open_replacement(
        &self,
        path: &PacketPath,
        promote_on_ready: bool,
    ) -> Result<(crate::RouteId, noq::PathId), MultipathError> {
        self.claim(path)?;
        self.handle
            .open_replacement(path.route, promote_on_ready)
            .await
    }
}

mod viewing;
pub(crate) use viewing::{follow_network, follow_viewing};

#[derive(Debug)]
struct Socket {
    direct: Box<dyn AsyncUdpSocket>,
    routes: PacketRoutes,
    direct_first: bool,
}

impl Socket {
    fn packet(
        &self,
        cx: &mut Context<'_>,
        buf: &mut [u8],
        meta: &mut udp::RecvMeta,
    ) -> Poll<io::Result<usize>> {
        let ready = &self.routes.0.ready;
        ready.endpoint.register(cx.waker());
        loop {
            let Some(addr) = ready.queue.lock().unwrap().pop_front() else {
                return Poll::Pending;
            };
            let mut table = self.routes.0.table.lock().unwrap();
            let Some(entry) = table.entries.get_mut(&addr) else {
                continue;
            };
            entry.signal.queued.store(false, Ordering::Release);
            let waker = Waker::from(entry.signal.clone());
            let Some(leg) = entry.leg.as_mut() else {
                continue;
            };
            let result = pin!(leg.recv()).poll(&mut Context::from_waker(&waker));
            match result {
                Poll::Pending => continue,
                Poll::Ready(None) if leg.terminated() => {
                    drop(table);
                    self.routes.remove(addr);
                }
                Poll::Ready(None) => {
                    // EOF is transport loss, not a policy cut. Keep only the
                    // lease available for re-proof or explicit retirement.
                    // Silence detection still runs, including no-credit loss.
                    if let Some(lost) = entry.lost.take() {
                        let _ = lost.send(entry.leg.take().unwrap());
                    }
                    entry.signal.queued.store(true, Ordering::Release);
                }
                Poll::Ready(Some(data)) => {
                    entry.signal.wake_by_ref();
                    let len = data.len();
                    if len > buf.len() {
                        continue;
                    }
                    buf[..len].copy_from_slice(&data);
                    *meta = udp::RecvMeta::default();
                    meta.addr = addr;
                    meta.len = len;
                    meta.stride = len;
                    return Poll::Ready(Ok(1));
                }
            }
        }
    }
}

impl AsyncUdpSocket for Socket {
    fn create_sender(&self) -> Pin<Box<dyn UdpSender>> {
        Box::pin(Sender {
            direct: self.direct.create_sender(),
            routes: self.routes.clone(),
        })
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.direct.local_addr()
    }
    fn max_receive_segments(&self) -> NonZeroUsize {
        self.direct.max_receive_segments()
    }
    fn poll_recv(
        &mut self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        if !self.direct_first
            && let Poll::Ready(result) = self.packet(cx, &mut bufs[0], &mut meta[0])
        {
            self.direct_first = true;
            return Poll::Ready(result);
        }
        if let Poll::Ready(result) = self.direct.poll_recv(cx, bufs, meta) {
            self.direct_first = false;
            let count = result?;
            for (buf, m) in bufs.iter_mut().zip(&mut meta[..count]) {
                if let Some(binding) = &self.routes.0.shared {
                    binding.receive(buf, m);
                } else if virtual_remote(m.addr) {
                    m.len = 0;
                }
            }
            return Poll::Ready(Ok(count));
        }
        self.direct_first = false;
        self.packet(cx, &mut bufs[0], &mut meta[0])
    }
}

#[derive(Debug)]
struct Sender {
    direct: Pin<Box<dyn UdpSender>>,
    routes: PacketRoutes,
}

impl UdpSender for Sender {
    fn poll_send(
        mut self: Pin<&mut Self>,
        tx: &udp::Transmit<'_>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if !virtual_remote(tx.destination) {
            if let Some(binding) = self.routes.0.shared.clone() {
                return binding.transmit(tx, || self.direct.as_mut().poll_send(tx, cx));
            }
            return self.direct.as_mut().poll_send(tx, cx);
        }
        if let Some(entry) = self
            .routes
            .0
            .table
            .lock()
            .unwrap()
            .entries
            .get(&tx.destination)
            .and_then(|e| e.leg.as_ref())
        {
            entry.try_send(tx.contents);
        }
        Poll::Ready(Ok(()))
    }
}

// Keep the OS socket and all its write-readiness handles in the same
// generation. No QUIC connection can retain the port once it is detached.
#[derive(Debug, Default)]
struct Listener {
    fixed: Option<SocketAddr>,
    shared: Option<automatic::SocketOwner>,
    socket: Option<Box<dyn AsyncUdpSocket>>,
    reader: Option<Waker>,
    next: u64,
    senders: HashMap<u64, Pin<Box<dyn UdpSender>>>,
}

#[derive(Debug)]
struct Detached(Arc<Mutex<Listener>>);

impl AsyncUdpSocket for Detached {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        // Let noq accept both families before a direct listener exists.
        Ok(self
            .0
            .lock()
            .unwrap()
            .fixed
            .unwrap_or_else(|| (std::net::Ipv6Addr::UNSPECIFIED, 0).into()))
    }

    fn create_sender(&self) -> Pin<Box<dyn UdpSender>> {
        let mut listener = self.0.lock().unwrap();
        listener.next += 1;
        Box::pin(ListenerSender(self.0.clone(), listener.next))
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut listener = self.0.lock().unwrap();
        listener.reader = Some(cx.waker().clone());
        let endpoint_v6 = listener.fixed.is_none_or(|addr| addr.is_ipv6());
        match &mut listener.socket {
            Some(socket) => {
                let count = std::task::ready!(socket.poll_recv(cx, bufs, meta))?;
                for (buf, m) in bufs.iter_mut().zip(&mut meta[..count]) {
                    if let Some(shared) = &listener.shared {
                        shared.port.binding.receive(buf, m);
                    }
                    if endpoint_v6 && m.len > 0 {
                        if let SocketAddr::V4(v4) = m.addr {
                            m.addr = SocketAddr::V6(std::net::SocketAddrV6::new(
                                v4.ip().to_ipv6_mapped(),
                                v4.port(),
                                0,
                                0,
                            ));
                        }
                        if let Some(std::net::IpAddr::V4(v4)) = m.dst_ip {
                            m.dst_ip = Some(std::net::IpAddr::V6(v4.to_ipv6_mapped()));
                        }
                    }
                }
                Poll::Ready(Ok(count))
            }
            None => Poll::Pending,
        }
    }
}

#[derive(Debug)]
struct ListenerSender(Arc<Mutex<Listener>>, u64);

impl Drop for ListenerSender {
    fn drop(&mut self) {
        self.0.lock().unwrap().senders.remove(&self.1);
    }
}

impl UdpSender for ListenerSender {
    fn poll_send(
        self: Pin<&mut Self>,
        tx: &udp::Transmit<'_>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        let mut listener = self.0.lock().unwrap();
        let Listener {
            socket,
            senders,
            shared,
            ..
        } = &mut *listener;
        let Some(socket) = socket else {
            return Poll::Ready(Ok(()));
        };
        let socket_v4 = shared
            .as_ref()
            .map(|s| s.port.binding.is_ipv4())
            .unwrap_or_else(|| socket.local_addr().is_ok_and(|addr| addr.is_ipv4()));
        let mapped_tx = if socket_v4 {
            let destination =
                SocketAddr::new(tx.destination.ip().to_canonical(), tx.destination.port());
            let src_ip = tx.src_ip.map(|ip| ip.to_canonical());
            Some(udp::Transmit {
                destination,
                ecn: tx.ecn,
                contents: tx.contents,
                segment_size: tx.segment_size,
                src_ip,
            })
        } else {
            None
        };
        let tx = mapped_tx.as_ref().unwrap_or(tx);
        let mut send = || {
            senders
                .entry(self.1)
                .or_insert_with(|| socket.create_sender())
                .as_mut()
                .poll_send(tx, cx)
        };
        match shared {
            Some(shared) => shared.port.binding.transmit(tx, send),
            None => send(),
        }
    }
}
