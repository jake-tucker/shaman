//! Preferences belong to an interface. A leg and its in-flight probes
//! depend only on the lifetime of the particular address they used.
use super::*;
use std::net::Ipv6Addr;

pub(in crate::packet) async fn local_addresses() -> Option<Vec<IpAddr>> {
    tokio::task::spawn_blocking(|| {
        let interfaces = if_addrs::get_if_addrs().ok()?;
        let addresses: Vec<_> = interfaces
            .into_iter()
            .filter(|interface| interface.is_oper_up())
            .map(|interface| interface.ip())
            .collect();
        (!addresses.is_empty()).then_some(addresses)
    })
    .await
    .ok()
    .flatten()
}

type Interface = Option<(String, Option<u32>)>;

#[derive(Clone, PartialEq, Eq)]
pub(in crate::packet) struct Sources {
    pub(in crate::packet) default: Ipv6Addr,
    pub(in crate::packet) interface: Interface,
    pub(in crate::packet) alternatives: Vec<Ipv6Addr>,
}

impl Sources {
    pub(in crate::packet) fn discover(default: Ipv6Addr, relay: SocketAddr) -> Option<Self> {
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
            // Prefer the same scope as the routed address. The portable
            // interface list does not report IPv6 deprecation flags.
            sources.alternatives.sort_unstable_by_key(|ip| {
                (ip.is_unique_local() != default.is_unique_local(), *ip)
            });
            sources.alternatives.dedup();
        }
        Some(sources)
    }
}

#[derive(Default)]
pub(in crate::packet) struct SourceCache(HashMap<Interface, Network>);

#[derive(Default)]
struct Network {
    addresses: HashMap<IpAddr, Arc<()>>,
    preferred: Arc<Mutex<Option<IpAddr>>>,
    rotation: usize,
}

#[derive(Clone)]
pub(in crate::packet) struct PinnedSource {
    #[cfg(feature = "test-support")]
    pub(in crate::packet) fail_send: Arc<AtomicBool>,
    pub(super) ip: IpAddr,
    pub(super) interface: Option<u32>,
    lost: Arc<AtomicBool>,
    address: Weak<()>,
    preferred: Weak<Mutex<Option<IpAddr>>>,
}

impl PinnedSource {
    pub(super) fn unavailable(&self) {
        self.lost.store(true, Ordering::Release);
        if let Some(preferred) = self.preferred.upgrade() {
            let mut current = preferred.lock().unwrap();
            if *current == Some(self.ip) {
                *current = None;
            }
        }
    }

    pub(in crate::packet) fn is_ipv4(&self) -> bool {
        self.ip.is_ipv4()
    }

    pub(in crate::packet) fn is_live(&self) -> bool {
        self.address.strong_count() != 0 && !self.lost.load(Ordering::Acquire)
    }

    pub(super) fn matches_destination(&self, destination: Option<IpAddr>) -> bool {
        self.is_live() && destination == Some(self.ip)
    }

    pub(in crate::packet) fn remember(&self) -> bool {
        if !self.is_live() {
            return false;
        }
        if let Some(preferred) = self.preferred.upgrade() {
            *preferred.lock().unwrap() = Some(self.ip);
        }
        true
    }
}

impl RelayPort {
    pub(in crate::packet) fn configure_sources(
        &mut self,
        cache: &mut SourceCache,
        sources: Sources,
    ) {
        let interface = sources.interface.as_ref().and_then(|(_, index)| *index);
        let network = cache.0.entry(sources.interface).or_default();
        let mut addresses: Vec<_> = std::iter::once(sources.default)
            .chain(sources.alternatives)
            .map(IpAddr::V6)
            .collect();
        if addresses.len() != network.addresses.len()
            || addresses
                .iter()
                .any(|ip| !network.addresses.contains_key(ip))
        {
            network.preferred = Arc::default();
            network.rotation = 0;
            network.addresses.retain(|ip, _| addresses.contains(ip));
            for ip in &addresses {
                network.addresses.entry(*ip).or_default();
            }
        }
        if let Some(preferred) = *network.preferred.lock().unwrap() {
            addresses.sort_by_key(|ip| *ip != preferred);
        }
        // Three checks per destination. Give the first choice a second
        // chance after one alternative. For longer lists rotate the two
        // fallback slots so even a late privacy address gets a turn.
        let alternatives = &mut addresses[1..];
        if alternatives.len() > 2 {
            let len = alternatives.len();
            alternatives.rotate_left(network.rotation % len);
            network.rotation = (network.rotation + 2) % len;
        } else if alternatives.len() == 1 {
            addresses.push(addresses[0]);
        }
        self.sources = addresses
            .into_iter()
            .take(3)
            .map(|ip| PinnedSource {
                #[cfg(feature = "test-support")]
                fail_send: Arc::default(),
                lost: Arc::default(),
                ip,
                interface,
                address: Arc::downgrade(&network.addresses[&ip]),
                preferred: Arc::downgrade(&network.preferred),
            })
            .collect();
    }

    pub(in crate::packet) fn advance_source(&mut self) {
        if self.sources.len() > 1 {
            self.sources.remove(0);
        }
    }

    pub(in crate::packet) fn source(&self) -> Option<&PinnedSource> {
        self.sources.first()
    }
}
