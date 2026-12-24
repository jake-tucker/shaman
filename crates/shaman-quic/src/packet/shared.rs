//! Shared sockets. The original socket remains the sole reader.
//! Only QUIC datagrams survive compaction into noq's receive buffers.
pub mod probes;
pub(super) mod sources;
use super::*;
use shaman_pairing::network_report::UdpSource;
use shaman_relay_protocol::v3::{Control, udp_envelope};
use sources::PinnedSource;
use std::{net::IpAddr, sync::atomic::AtomicU64};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Quic,
    Relay,
    Probe,
}

fn classify(packet: &[u8]) -> Option<Kind> {
    match *packet.first()? {
        first if first & 0x40 != 0 => Some(Kind::Quic),
        0x20 if (2..=MAX_PACKET_LEN).contains(&packet.len()) => Some(Kind::Probe),
        0x10..=0x1f if udp_envelope(packet) => Some(Kind::Relay),
        _ => None,
    }
}

fn split(buf: &mut [u8], meta: &mut udp::RecvMeta, mut keep: impl FnMut(Kind, &[u8]) -> bool) {
    let len = std::mem::take(&mut meta.len);
    if meta.stride == 0 || len > buf.len() || virtual_remote(meta.addr) {
        return;
    }
    for start in (0..len).step_by(meta.stride) {
        let end = start.saturating_add(meta.stride).min(len);
        let packet = &buf[start..end];
        if let Some(kind) = classify(packet)
            && keep(kind, packet)
        {
            if meta.len != start {
                buf.copy_within(start..end, meta.len);
            }
            meta.len += end - start;
        }
    }
}

#[derive(Default)]
pub struct SharedSockets {
    network: Arc<()>,
    ports: HashMap<(IpAddr, Option<u32>), Weak<Binding>>,
}

pub struct Received {
    interface: Option<u32>,
    destination: Option<IpAddr>,
    epoch: u64,
    pub kind: Kind,
    pub source: SocketAddr,
    pub bytes: Vec<u8>,
}

struct Subscription {
    tx: mpsc::Sender<Received>,
    observation: Option<Weak<automatic::Observation>>,
}

struct Access {
    direct: Option<Arc<()>>,
    inbox: mpsc::Sender<Received>,
    routes: HashMap<[u8; 11], Subscription>,
    probes: Vec<(SocketAddr, mpsc::WeakSender<Received>)>,
}

pub(super) struct Binding {
    epoch: u64,
    local: IpAddr,
    dual_stack: bool,
    interface: Option<u32>,
    sender: Option<udp::UdpSocketState>,
    policy: Box<dyn Fn(Kind, SocketAddr) -> bool + Send + Sync>,
    access: Mutex<Option<Access>>,
}

pub struct Port {
    network: Weak<()>,
    socket: Arc<UdpSocket>,
    pub(super) binding: Arc<Binding>,
    inbox: mpsc::Receiver<Received>,
}

impl SharedSockets {
    /// Adopt an already policy-bound socket. Require affirmative route
    /// and proxy permission for every destination, including the relay.
    /// Policy must be nonblocking. Never substitute a wildcard socket.
    pub fn open(
        &mut self,
        socket: UdpSocket,
        interface: Option<u32>,
        server: Option<noq::ServerConfig>,
        policy: impl Fn(Kind, SocketAddr) -> bool + Send + Sync + 'static,
    ) -> io::Result<(Endpoint, PacketRoutes, Port)> {
        self.open_with_config(
            socket,
            interface,
            server,
            policy,
            MultipathConfig::default(),
        )
    }

    pub fn open_with_config(
        &mut self,
        socket: UdpSocket,
        interface: Option<u32>,
        server: Option<noq::ServerConfig>,
        policy: impl Fn(Kind, SocketAddr) -> bool + Send + Sync + 'static,
        config: MultipathConfig,
    ) -> io::Result<(Endpoint, PacketRoutes, Port)> {
        let local = socket.local_addr()?.ip();
        if local.is_unspecified() || local != local.to_canonical() || interface == Some(0) {
            return Err(io::Error::other("expected a concrete local binding"));
        }
        self.ports.retain(|_, p| {
            p.upgrade()
                .is_some_and(|b| b.access.lock().unwrap().is_some())
        });
        let key = (local, interface);
        // An unscoped binding overlaps every interface for this IP.
        if self.ports.keys().any(|&(ip, index)| {
            ip == local && (index.is_none() || interface.is_none() || interface == index)
        }) {
            return Err(io::Error::from(io::ErrorKind::AddrInUse));
        }
        socket.set_nonblocking(true)?;
        let port = self.port(socket, interface, server.is_none(), policy)?;
        let direct = TokioRuntime.wrap_udp_socket(port.socket.try_clone()?)?;
        let (endpoint, routes) =
            PacketRoutes::open(direct, server, config, None, Some(port.binding.clone()))?;
        self.ports.insert(key, Arc::downgrade(&port.binding));
        Ok((endpoint, routes, port))
    }

    pub(super) fn port(
        &self,
        socket: UdpSocket,
        interface: Option<u32>,
        direct: bool,
        policy: impl Fn(Kind, SocketAddr) -> bool + Send + Sync + 'static,
    ) -> io::Result<Port> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let epoch = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| io::Error::other("socket identities exhausted"))?;
        let local = socket.local_addr()?.ip();
        let dual_stack = local == IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
            && socket2::SockRef::from(&socket)
                .only_v6()
                .is_ok_and(|only_v6| !only_v6);
        let (tx, inbox) = mpsc::channel(32);
        let binding = Arc::new(Binding {
            epoch,
            local,
            dual_stack,
            interface,
            sender: if local == std::net::Ipv6Addr::UNSPECIFIED {
                Some(udp::UdpSocketState::new((&socket).into())?)
            } else {
                None
            },
            policy: Box::new(policy),
            access: Mutex::new(Some(Access {
                direct: direct.then(Arc::default),
                probes: Vec::new(),
                routes: HashMap::new(),
                inbox: tx,
            })),
        });
        Ok(Port {
            network: Arc::downgrade(&self.network),
            socket: Arc::new(socket),
            binding,
            inbox,
        })
    }

    /// Fence the old network synchronously, including queued arrivals.
    pub fn invalidate(&mut self) {
        self.network = Arc::default();
        for port in self.ports.drain().filter_map(|(_, p)| p.upgrade()) {
            port.access.lock().unwrap().take();
        }
    }
}

impl Drop for SharedSockets {
    fn drop(&mut self) {
        self.invalidate()
    }
}

impl Binding {
    pub(super) fn is_ipv4(&self) -> bool {
        self.local.is_ipv4()
    }

    pub(super) fn supports_addr(&self, addr: SocketAddr) -> bool {
        self.dual_stack || self.local.is_ipv4() == addr.ip().to_canonical().is_ipv4()
    }

    fn wire_destination(&self, destination: SocketAddr) -> SocketAddr {
        if let (true, SocketAddr::V4(v4)) = (self.dual_stack, destination) {
            SocketAddr::V6(std::net::SocketAddrV6::new(
                v4.ip().to_ipv6_mapped(),
                v4.port(),
                0,
                0,
            ))
        } else {
            destination
        }
    }

    fn send_from(
        &self,
        socket: &UdpSocket,
        source: Option<&PinnedSource>,
        destination: SocketAddr,
        contents: &[u8],
    ) -> io::Result<()> {
        let source = source.filter(|s| s.ip.is_ipv4() == destination.is_ipv4());
        if let Some(source) = source {
            let sender = self
                .sender
                .as_ref()
                .ok_or(io::ErrorKind::AddrNotAvailable)?;
            let send = || {
                #[cfg(feature = "test-support")]
                if source.fail_send.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::AddrNotAvailable.into());
                }
                sender.try_send(
                    socket.into(),
                    &udp::Transmit {
                        destination,
                        contents,
                        src_ip: Some(source.ip),
                        ecn: None,
                        segment_size: None,
                    },
                )
            };
            send().inspect_err(|error| {
                if error.kind() == io::ErrorKind::AddrNotAvailable {
                    source.unavailable();
                }
            })
        } else {
            socket
                .send_to(contents, self.wire_destination(destination))
                .map(|_| ())
        }
    }

    fn permitted(&self, access: &Access, kind: Kind, addr: SocketAddr) -> bool {
        (access.direct.is_some() || kind == Kind::Relay)
            && !virtual_remote(addr)
            && self.supports_addr(addr)
            && (self.policy)(kind, addr)
    }

    pub(super) fn receive(&self, buf: &mut [u8], meta: &mut udp::RecvMeta) {
        let access = self.access.lock().unwrap();
        let source = SocketAddr::new(meta.addr.ip().to_canonical(), meta.addr.port());
        let destination = meta.dst_ip.map(|ip| ip.to_canonical());
        let interface = meta.interface_index;
        if (!self.local.is_unspecified() && meta.dst_ip.is_some_and(|ip| ip != self.local))
            || self
                .interface
                .is_some_and(|expected| match meta.interface_index {
                    Some(actual) => actual != expected,
                    // Apple IPv4 IP_RECVDSTADDR supplies the destination only.
                    // The socket is already bound to this concrete local IP.
                    None => self.local.is_ipv6(),
                })
        {
            meta.len = 0;
            return;
        }
        split(buf, meta, |kind, packet| {
            let Some(access) = access.as_ref().filter(|a| self.permitted(a, kind, source)) else {
                return false;
            };
            if kind == Kind::Quic {
                return true;
            }
            if kind == Kind::Probe && packet.len() == 52 {
                for (_, weak) in access.probes.iter().filter(|(addr, _)| *addr == source) {
                    if let Some(tx) = weak.upgrade()
                        && let Ok(slot) = tx.try_reserve()
                    {
                        slot.send(Received {
                            interface,
                            destination,
                            epoch: self.epoch,
                            kind,
                            source,
                            bytes: packet.to_vec(),
                        });
                    }
                }
            }
            let inbox = if kind == Kind::Relay {
                access
                    .routes
                    .get(&packet[1..12])
                    .map_or(&access.inbox, |s| &s.tx)
            } else {
                &access.inbox
            };
            if let Ok(slot) = inbox.try_reserve() {
                slot.send(Received {
                    interface,
                    destination,
                    epoch: self.epoch,
                    kind,
                    source,
                    bytes: packet.to_vec(),
                });
            }
            false
        })
    }

    pub(super) fn transmit(
        &self,
        tx: &udp::Transmit<'_>,
        send: impl FnOnce() -> Poll<io::Result<()>>,
    ) -> Poll<io::Result<()>> {
        let access = self.access.lock().unwrap();
        if tx.src_ip.is_none_or(|ip| {
            self.local.is_unspecified() || ip.to_canonical() == self.local.to_canonical()
        }) && access
            .as_ref()
            .is_some_and(|a| self.permitted(a, Kind::Quic, tx.destination))
        {
            send()
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

impl Port {
    /// A serving socket starts relay-only. Closing direct admission also
    /// suppresses probes while leaving the joined relay transport usable.
    pub fn set_direct(&mut self, enabled: bool) {
        if let Some(a) = self.binding.access.lock().unwrap().as_mut() {
            if enabled {
                a.direct.get_or_insert_with(Arc::default);
            } else {
                a.direct = None;
            }
        }
    }

    /// Resolve the grant host under the same policy used for this socket.
    /// No queued ciphertext or delayed writes escape the grant fence.
    pub fn begin_echo(
        &self,
        control: &mut Control,
        relay: SocketAddr,
        now: u64,
    ) -> Option<io::Result<usize>> {
        // Hold the socket fence through both the grant transition and
        // the nonblocking write. Denial must leave any live attempt intact.
        let access = self.binding.access.lock().unwrap();
        if !access
            .as_ref()
            .is_some_and(|a| self.binding.permitted(a, Kind::Relay, relay))
        {
            return Some(Err(io::ErrorKind::PermissionDenied.into()));
        }
        control.begin_echo(relay, self.binding.epoch, now, |wire| {
            self.socket
                .send_to(wire, self.binding.wire_destination(relay))
        })
    }

    pub fn receive_echo(
        &self,
        control: &mut Control,
        packet: &Received,
        now: u64,
    ) -> Option<SocketAddr> {
        let access = self.binding.access.lock().unwrap();
        if packet.epoch != self.binding.epoch
            || packet.kind != Kind::Relay
            || !self
                .binding
                .permitted(access.as_ref()?, Kind::Relay, packet.source)
        {
            return None;
        }
        control.receive_echo(
            packet.source,
            self.binding.epoch,
            &packet.bytes,
            now,
            |proof| {
                let _ = self
                    .socket
                    .send_to(proof, self.binding.wire_destination(packet.source));
            },
        )
    }

    pub fn send(&self, to: SocketAddr, bytes: &[u8]) -> io::Result<usize> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let kind = classify(bytes)
            .filter(|k| *k != Kind::Quic)
            .ok_or_else(denied)?;
        let access = self.binding.access.lock().unwrap();
        if !access
            .as_ref()
            .is_some_and(|a| self.binding.permitted(a, kind, to))
        {
            return Err(denied());
        }
        self.socket
            .send_to(bytes, self.binding.wire_destination(to))
    }

    pub async fn recv(&mut self) -> Option<Received> {
        while let Some(packet) = self.inbox.recv().await {
            let access = self.binding.access.lock().unwrap();
            if self
                .binding
                .permitted(access.as_ref()?, packet.kind, packet.source)
            {
                return Some(packet);
            }
        }
        None
    }
}

/// A bounded subscription for one route on this binding. The original
/// Port remains available for probes and other independent associations.
pub struct RelayPort {
    binding: Arc<Binding>,
    socket: Weak<UdpSocket>,
    inbox: mpsc::Receiver<Received>,
    route: Option<[u8; 11]>,
    sources: Vec<PinnedSource>,
    // The driver authenticates a received echo before asking for its
    // source. Never infer the source from the public reflected address.
    received_on: Option<UdpSource>,
    pub(super) observation: Option<Weak<automatic::Observation>>,
}

impl RelayPort {
    /// Local socket that received the last datagram. Use only after
    /// authenticating its echo, before polling the port again.
    pub fn udp_source(&self) -> Option<UdpSource> {
        self.received_on
    }
}

impl Port {
    pub(super) fn retire(&self) {
        let access = self.binding.access.lock().unwrap().take();
        if let Some(access) = access {
            for sub in access.routes.into_values() {
                if let Some(observation) = sub.observation.and_then(|o| o.upgrade()) {
                    observation.invalidate();
                }
            }
        }
    }

    pub(super) fn supports(&self, addr: SocketAddr) -> bool {
        self.binding.supports_addr(addr)
    }

    pub fn relay_port(&self) -> io::Result<RelayPort> {
        Ok(RelayPort {
            binding: self.binding.clone(),
            socket: Arc::downgrade(&self.socket),
            inbox: mpsc::channel(1).1,
            route: None,
            sources: Default::default(),
            received_on: None,
            observation: None,
        })
    }
}

impl RelayPort {
    pub(super) fn supports(&self, addr: SocketAddr) -> bool {
        self.binding.supports_addr(addr)
    }
}

impl Drop for RelayPort {
    fn drop(&mut self) {
        if let Some(route) = self.route
            && let Some(access) = self.binding.access.lock().unwrap().as_mut()
        {
            access.routes.remove(&route);
        }
    }
}

impl shaman_pairing::relay::PacketPort for RelayPort {
    fn bind_route(&mut self, route: [u8; 11]) -> bool {
        let mut guard = self.binding.access.lock().unwrap();
        let Some(access) = guard.as_mut() else {
            return false;
        };
        if let Some(old) = self.route.take() {
            access.routes.remove(&old);
        }
        if access.routes.contains_key(&route) {
            return false;
        }
        let (tx, rx) = mpsc::channel(32);
        access.routes.insert(
            route,
            Subscription {
                tx,
                observation: self.observation.clone(),
            },
        );
        self.inbox = rx;
        self.route = Some(route);
        true
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<(SocketAddr, Vec<u8>)>> {
        loop {
            let Some(packet) = std::task::ready!(self.inbox.poll_recv(cx)) else {
                return Poll::Ready(None);
            };
            let access = self.binding.access.lock().unwrap();
            let pinned = self
                .source()
                .filter(|s| s.is_ipv4() == packet.source.is_ipv4());
            if packet.kind == Kind::Relay
                && pinned.is_none_or(|s| s.matches_destination(packet.destination))
                && access
                    .as_ref()
                    .is_some_and(|a| self.binding.permitted(a, packet.kind, packet.source))
            {
                self.received_on = Some(UdpSource {
                    socket: self.binding.epoch,
                    local: pinned
                        .map(|s| s.ip)
                        .or(packet.destination)
                        .unwrap_or(self.binding.local),
                    interface: pinned
                        .and_then(|s| s.interface)
                        .or(self.binding.interface)
                        .or(packet.interface),
                });
                return Poll::Ready(Some((packet.source, packet.bytes)));
            }
        }
    }
    fn send(&self, to: SocketAddr, wire: &[u8]) -> bool {
        let access = self.binding.access.lock().unwrap();
        self.source()
            .filter(|s| s.ip.is_ipv4() == to.is_ipv4())
            .is_none_or(PinnedSource::is_live)
            && self
                .route
                .is_some_and(|route| wire.get(1..12) == Some(&route[..]))
            && access
                .as_ref()
                .is_some_and(|a| self.binding.permitted(a, Kind::Relay, to))
            && self.socket.upgrade().is_some_and(|socket| {
                self.binding
                    .send_from(&socket, self.source(), to, wire)
                    .is_ok()
            })
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        self.binding.access.lock().unwrap().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_bound_port_for_each_interface_and_family_and_no_bypass_after_change() {
        use tokio::{
            net::UdpSocket as Peer,
            time::{Duration, timeout},
        };
        let mut sockets = SharedSockets::default();
        for ip in ["127.0.0.1:0", "[::1]:0"] {
            let peer = Peer::bind(ip).await.unwrap();
            let remote = peer.local_addr().unwrap();
            let socket = UdpSocket::bind(ip).unwrap();
            let local = socket.local_addr().unwrap();
            let (_endpoint, _routes, mut port) = sockets
                .open(socket, None, None, move |_, addr| addr == remote)
                .unwrap();
            assert!(
                sockets
                    .open(UdpSocket::bind(ip).unwrap(), None, None, |_, _| true)
                    .is_err()
            );
            let mut wire = [0; 72];
            wire[0] = 0x11;
            wire[15] = 1;
            assert!(port.send(local, &wire).is_err());
            for data in [&wire[..], &[0x20, 1]] {
                port.send(remote, data).unwrap();
                let mut buf = [0; 100];
                let (n, from) = timeout(Duration::from_secs(2), peer.recv_from(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(from, local);
                peer.send_to(&buf[..n], from).await.unwrap();
                let received = timeout(Duration::from_secs(2), port.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(received.source, remote);
                assert_eq!(received.bytes, data);
            }
            port.set_direct(false);
            assert!(port.send(remote, &[0x20, 1]).is_err());
            port.send(remote, &wire).unwrap();
            sockets.invalidate();
            assert!(port.send(remote, &wire).is_err());
            assert!(port.recv().await.is_none());
        }
    }

    #[tokio::test]
    async fn scoped_bindings_only_overlap_on_the_same_interface_or_an_unscoped_address() {
        let mut sockets = SharedSockets::default();
        let mut open = |index| {
            sockets.open(
                UdpSocket::bind("127.0.0.1:0").unwrap(),
                index,
                None,
                |_, _| true,
            )
        };
        let first = open(Some(7)).unwrap();
        let second = open(Some(8)).unwrap();
        for index in [Some(7), Some(8), None] {
            assert_eq!(open(index).err().unwrap().kind(), io::ErrorKind::AddrInUse);
        }
        drop((first, second));
        let _unscoped = open(None).unwrap();
        assert_eq!(
            open(Some(7)).err().unwrap().kind(),
            io::ErrorKind::AddrInUse
        );
    }

    #[tokio::test]
    async fn wildcard_relay_uses_the_local_destination_and_interface_of_each_reply() {
        use shaman_pairing::relay::PacketPort;
        let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
        let owner = SharedSockets::default()
            .port(socket, None, true, |_, _| true)
            .unwrap();
        let mut port = owner.relay_port().unwrap();
        assert!(port.bind_route([0; 11]));
        let relay = "192.0.2.1:443".parse().unwrap();
        for (local, interface) in [
            ("192.0.2.5", Some(3)),
            ("192.0.2.6", Some(7)),
            ("192.0.2.6", None),
        ] {
            let mut packet = [0; 72];
            packet[0] = 0x11;
            packet[15] = 1;
            let mut meta = udp::RecvMeta::default();
            meta.len = packet.len();
            meta.stride = packet.len();
            meta.addr = relay;
            meta.dst_ip = Some(local.parse().unwrap());
            meta.interface_index = interface;
            owner.binding.receive(&mut packet, &mut meta);
            let (addr, _) = tokio::time::timeout(
                std::time::Duration::from_millis(100),
                std::future::poll_fn(|cx| port.poll_recv(cx)),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(addr, relay);
            let source = port.udp_source().unwrap();
            assert_eq!(Some(source.local), meta.dst_ip);
            assert_eq!(source.interface, interface);
            assert_eq!(source.socket, owner.binding.epoch);
        }
    }

    #[test]
    fn wrong_interface_and_malformed_prefixes_never_reach_another_parser() {
        let (tx, mut rx) = mpsc::channel(1);
        let binding = Binding {
            epoch: 1,
            local: "192.0.2.1".parse().unwrap(),
            dual_stack: false,
            interface: Some(7),
            sender: None,
            policy: Box::new(|kind, _| kind != Kind::Probe),
            access: Mutex::new(Some(Access {
                direct: Some(Arc::default()),
                probes: Vec::new(),
                routes: HashMap::new(),
                inbox: tx,
            })),
        };
        let mut meta = udp::RecvMeta::default();
        meta.addr = "192.0.2.2:443".parse().unwrap();
        meta.dst_ip = Some(binding.local);
        meta.stride = 72;
        let mut buf = [0; 72];
        buf[15] = 1;
        for (index, prefix) in [
            (Some(6), 0x11),
            (Some(7), 0x20),
            (Some(7), 0x15),
            (Some(7), 0x80),
        ] {
            buf[0] = prefix;
            meta.interface_index = index;
            meta.len = 72;
            binding.receive(&mut buf, &mut meta);
            assert_eq!(meta.len, 0);
            assert!(rx.try_recv().is_err());
        }
        buf[0] = 0x11;
        meta.len = 71;
        binding.receive(&mut buf, &mut meta);
        assert_eq!(meta.len, 0);
        assert!(rx.try_recv().is_err());
        for index in [Some(7), None] {
            meta.interface_index = index;
            meta.len = 72;
            binding.receive(&mut buf, &mut meta);
            assert_eq!(rx.try_recv().unwrap().kind, Kind::Relay);
        }
    }

    #[test]
    fn mixed_receive_keeps_quic_boundaries_including_short_tail() {
        let mut bytes = vec![0; 4 * 40 + 3];
        bytes[0] = 0x40;
        bytes[40] = 0x20;
        bytes[80] = 0x1f;
        bytes[120] = 0x10;
        bytes[135] = 1;
        bytes[160] = 0xc0;
        let mut meta = udp::RecvMeta::default();
        meta.addr = "192.0.2.1:1234".parse().unwrap();
        meta.stride = 40;
        meta.len = bytes.len();
        let mut seen = vec![];
        split(&mut bytes, &mut meta, |kind, packet| {
            seen.push((kind, packet.len()));
            kind == Kind::Quic
        });
        assert_eq!(
            seen,
            [
                (Kind::Quic, 40),
                (Kind::Probe, 40),
                (Kind::Relay, 40),
                (Kind::Quic, 3)
            ]
        );
        assert_eq!((meta.len, meta.stride, bytes[40]), (43, 40, 0xc0));
        meta.stride = 0;
        split(&mut bytes, &mut meta, |_, _| panic!());
        assert_eq!(meta.len, 0);
    }
}
