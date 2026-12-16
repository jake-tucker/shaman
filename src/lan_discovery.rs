//! Desktop per-interface mDNS/DNS-SD adapter, LAN advertiser, and independent
//! LAN browser for macOS, Windows, and Linux (including headless Linux without
//! Avahi/D-Bus) (Spec #1168, ADR-0120, #1174).
//!
//! Staged behind internal interfaces for the coordinated Phase 1 cutover
//! (`#1177`): nothing here is auto-started in production server startup yet,
//! and the live floor-147 pairing wire remains unchanged.
//!
//! Architecture:
//! - [`MdnsBackend`] separates the per-interface mDNS transport seam so
//!   ordinary tests run deterministically on [`FakeMdnsBackend`] while
//!   production desktop builds run pure-Rust [`MdnsSdBackend`] (one
//!   interface-isolated `mdns_sd::ServiceDaemon` per active interface index,
//!   coexisting with system responders via `SO_REUSEADDR`/`SO_REUSEPORT` and
//!   requiring no Avahi or D-Bus on headless Linux).
//! - [`LanAdvertiser`] advertises one `_shaman._tcp.local.` service per
//!   eligible up interface ONLY while discovery is enabled, the actual TCP
//!   listener is open, at least one peer is enrolled, and
//!   [`ServingDiscoveryPublication::Ready`] stands. Each interface gets its
//!   own independent rotating 53-byte `<nonce>-<tag>` instance and
//!   `<nonce>.local.` ephemeral SRV target, carries ONLY that interface's
//!   eligible normalized IP(s) and actual TCP port (no TXT `q` in Phase 1, no
//!   hostnames, machine names, fingerprints, peer counts, or secrets), rotates
//!   every injectable 30 min and on network/interface change, wake, listener
//!   restart, or rekey, and sends best-effort goodbyes on withdrawal/rotation.
//! - [`LanBrowser`] browses `_shaman._tcp.local.` per eligible interface
//!   completely independently of local serving (including when serving is off
//!   and when a paired remote's last `PairingUpdate` reported `Closed`), feeds
//!   matched on-link non-proxied interface-confined candidates into the shared
//!   memory-only [`shaman_pairing::LanDiscoveryCache`] via [`Redeemer`], and
//!   evicts immediately on wake, expiry, network/interface/policy change,
//!   goodbye, or membership change.

#![cfg_attr(not(test), allow(dead_code))]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    net::IpAddr,
    num::NonZeroU16,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::Duration,
};

use anyhow::{Context, Result};
use mdns_sd::{IfKind, MDNS_PORT, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL, DirectAddressPolicy, DiscoveryInterface, IpPrefix,
    ObservedLanService, Redeemer,
    discovery::{DISCOVERY_SERVICE_TYPE, DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
    format_discovery_txt_records, parse_discovery_txt_quic_port,
};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc},
    task::JoinHandle,
};

use crate::serving::{
    direct_addresses::OpenTcpListener, discovery_secret::ServingDiscoveryPublication,
};

/// Default periodic rotation interval for per-interface LAN discovery instance
/// and ephemeral SRV target names (Spec #1168, ADR-0120: 30 minutes;
/// injectable in tests).
pub(crate) const DEFAULT_DISCOVERY_ROTATION_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Upper bound on concurrently active per-interface mDNS daemons on one host.
pub(crate) const MAX_DISCOVERY_INTERFACES: usize = 16;

/// Bounded best-effort wait for an mDNS goodbye (`TTL = 0`) packet to flush on
/// withdrawal, rotation, or shutdown.
const GOODBYE_TIMEOUT: Duration = Duration::from_millis(200);

/// Injectable 16-byte random nonce generator for deterministic advertiser
/// tests.
pub(crate) type NonceGenerator = Arc<dyn Fn() -> Result<DiscoveryNonce> + Send + Sync>;

fn default_nonce_generator() -> NonceGenerator {
    Arc::new(|| DiscoveryNonce::generate().context("generate discovery announcement nonce"))
}

/// Snapshot of one host network interface including its OS index, name,
/// operational state, assigned IPs, and on-link subnet prefixes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HostLanInterface {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) is_up: bool,
    pub(crate) is_loopback: bool,
    pub(crate) addresses: Vec<IpAddr>,
    pub(crate) on_link_prefixes: Vec<IpPrefix>,
}

/// Injectable source of host network interfaces with on-link subnet prefixes.
pub(crate) trait LanInterfaceScanner: Send + Sync + 'static {
    fn scan(
        &self,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<HostLanInterface>>> + Send + 'static>>;
}

/// Production [`LanInterfaceScanner`] backed by `if_addrs::get_if_addrs`
/// (works on macOS, Windows, and Linux including headless Linux).
#[derive(Debug, Default)]
pub(crate) struct OsLanInterfaceScanner;

impl LanInterfaceScanner for OsLanInterfaceScanner {
    fn scan(
        &self,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<HostLanInterface>>> + Send + 'static>>
    {
        Box::pin(async {
            tokio::task::spawn_blocking(scan_os_lan_interfaces)
                .await
                .map_err(|error| {
                    std::io::Error::other(format!("LAN interface scan task failed: {error}"))
                })?
        })
    }
}

fn scan_os_lan_interfaces() -> std::io::Result<Vec<HostLanInterface>> {
    let raw = if_addrs::get_if_addrs()?;
    let mut grouped: BTreeMap<(u32, String), HostLanInterface> = BTreeMap::new();
    for iface in raw {
        let Some(index) = iface.index.filter(|idx| *idx != 0) else {
            continue;
        };
        if iface.name.is_empty() {
            continue;
        }
        let is_up = iface.is_oper_up();
        let is_loopback = iface.is_loopback();
        let ip = iface.ip();
        let prefix = match &iface.addr {
            if_addrs::IfAddr::V4(v4) => IpPrefix::from_v4_netmask(v4.ip, v4.netmask),
            if_addrs::IfAddr::V6(v6) => IpPrefix::from_v6_netmask(v6.ip, v6.netmask),
        };
        let entry = grouped
            .entry((index, iface.name.clone()))
            .or_insert_with(|| HostLanInterface {
                index,
                name: iface.name.clone(),
                is_up,
                is_loopback,
                addresses: Vec::new(),
                on_link_prefixes: Vec::new(),
            });
        entry.is_up |= is_up;
        entry.is_loopback |= is_loopback;
        if !entry.addresses.contains(&ip) {
            entry.addresses.push(ip);
        }
        if let Some(prefix) = prefix
            && !entry.on_link_prefixes.contains(&prefix)
        {
            entry.on_link_prefixes.push(prefix);
        }
    }
    Ok(grouped.into_values().collect())
}

/// One interface eligible to advertise `_shaman._tcp.local.` together with
/// ONLY that interface's eligible normalized IPs covered by the open listener.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EligibleAdvertiseInterface {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) addresses: Vec<IpAddr>,
}

/// Selects the per-interface eligible addresses to advertise for `listener`
/// under `policy`, strictly isolating every interface's own normalized IPs.
pub(crate) fn select_advertisable_interfaces(
    interfaces: &[HostLanInterface],
    listener: OpenTcpListener,
    policy: DirectAddressPolicy,
) -> Vec<EligibleAdvertiseInterface> {
    if listener.address.port() == 0 {
        return Vec::new();
    }

    let specific_ip = if listener.is_wildcard() {
        None
    } else {
        match policy.normalize_socket_addr(listener.address) {
            Ok(normalized) => Some(normalized.ip()),
            Err(_) => return Vec::new(),
        }
    };

    let mut selected = Vec::new();
    for iface in interfaces {
        if !iface.is_up || iface.index == 0 || iface.name.is_empty() {
            continue;
        }
        let mut eligible = Vec::new();
        for &raw_ip in &iface.addresses {
            let Ok(ip) = policy.normalize_ip(raw_ip) else {
                continue;
            };
            if let Some(bound_ip) = specific_ip {
                if ip != bound_ip {
                    continue;
                }
            } else if !listener.covers_family(ip) {
                continue;
            }
            eligible.push(ip);
        }
        eligible.sort_unstable();
        eligible.dedup();
        if !eligible.is_empty() {
            selected.push(EligibleAdvertiseInterface {
                index: iface.index,
                name: iface.name.clone(),
                addresses: eligible,
            });
        }
    }
    selected.sort_by(|a, b| a.index.cmp(&b.index).then_with(|| a.name.cmp(&b.name)));
    selected.truncate(MAX_DISCOVERY_INTERFACES);
    selected
}

/// Selects up, confined interfaces eligible for per-interface browsing under
/// `policy`.
pub(crate) fn select_browsable_interfaces(
    interfaces: &[HostLanInterface],
    policy: DirectAddressPolicy,
) -> Vec<DiscoveryInterface> {
    let mut selected = Vec::new();
    for iface in interfaces {
        if !iface.is_up
            || iface.index == 0
            || iface.name.is_empty()
            || iface.on_link_prefixes.is_empty()
        {
            continue;
        }
        let has_eligible_ip = iface
            .addresses
            .iter()
            .any(|&ip| policy.normalize_ip(ip).is_ok());
        if !has_eligible_ip {
            continue;
        }
        selected.push(DiscoveryInterface {
            index: iface.index,
            name: iface.name.clone(),
            on_link_prefixes: iface.on_link_prefixes.clone(),
        });
    }
    selected.sort_by(|a, b| a.index.cmp(&b.index).then_with(|| a.name.cmp(&b.name)));
    selected.truncate(MAX_DISCOVERY_INTERFACES);
    selected
}

/// Complete inspectable description of one per-interface `_shaman._tcp.local.`
/// DNS-SD record emitted by [`LanAdvertiser`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AdvertisedLanRecord {
    pub(crate) interface_index: u32,
    pub(crate) interface_name: String,
    pub(crate) service_type: String,
    pub(crate) instance_name: String,
    pub(crate) fullname: String,
    pub(crate) srv_target: String,
    pub(crate) tcp_port: NonZeroU16,
    pub(crate) txt_properties: Vec<(String, String)>,
    pub(crate) addresses: Vec<IpAddr>,
}

/// One browse event delivered by an [`MdnsBackend`] for a specific receiving
/// interface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BrowseBackendEvent {
    Resolved {
        interface_index: u32,
        instance_name: String,
        srv_target: String,
        tcp_port: u16,
        txt_properties: Vec<(String, Option<Vec<u8>>)>,
        addresses: Vec<IpAddr>,
        ttl: Duration,
    },
    Removed {
        interface_index: u32,
        instance_name: String,
    },
}

/// Injectable per-interface mDNS/DNS-SD backend seam.
///
/// Desktop production uses [`MdnsSdBackend`]; ordinary deterministic tests use
/// [`FakeMdnsBackend`].
pub(crate) trait MdnsBackend: Send + Sync + 'static {
    fn register_interface(&self, record: &AdvertisedLanRecord) -> Result<()>;

    fn unregister_interface(&self, interface_index: u32, fullname: &str) -> Result<()>;

    fn start_browse_interface(
        &self,
        interface: &DiscoveryInterface,
        service_type: &str,
    ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>>;

    fn stop_browse_interface(&self, interface_index: u32, service_type: &str);

    fn shutdown_interface(&self, interface_index: u32);

    fn shutdown_all(&self);
}

// ---------------------------------------------------------------------------
// Production pure-Rust per-interface `mdns-sd` adapter
// ---------------------------------------------------------------------------

struct InterfaceDaemonEntry {
    daemon: ServiceDaemon,
    browse_tasks: HashMap<String, JoinHandle<()>>,
}

/// Pure-Rust per-interface `mdns-sd` adapter for macOS, Windows, and Linux
/// (including headless Linux with no Avahi or D-Bus) (ADR-0120, #1174).
///
/// Isolates records, DNS cache, and outgoing multicast queries strictly per OS
/// interface index by running one interface-pinned [`ServiceDaemon`] per active
/// interface (`disable_interface(IfKind::All)` followed by
/// `enable_interface([IndexV4(idx), IndexV6(idx)])`).
pub(crate) struct MdnsSdBackend {
    port: u16,
    daemons: StdMutex<HashMap<u32, InterfaceDaemonEntry>>,
}

impl Default for MdnsSdBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MdnsSdBackend {
    /// Creates an adapter bound to standard mDNS port `5353` with
    /// `SO_REUSEADDR`/`SO_REUSEPORT` responder coexistence.
    pub(crate) fn new() -> Self {
        Self::with_port(MDNS_PORT)
    }

    /// Creates an adapter bound to `port` (used by isolated responder
    /// coexistence tests so tests never contend with live LAN port 5353).
    pub(crate) fn with_port(port: u16) -> Self {
        Self {
            port,
            daemons: StdMutex::new(HashMap::new()),
        }
    }

    fn get_or_open_daemon(&self, interface_index: u32) -> Result<ServiceDaemon> {
        let mut map = self
            .daemons
            .lock()
            .expect("mdns-sd daemon map lock is not poisoned");
        if let Some(entry) = map.get(&interface_index) {
            return Ok(entry.daemon.clone());
        }
        if map.len() >= MAX_DISCOVERY_INTERFACES {
            anyhow::bail!(
                "maximum active discovery interfaces ({MAX_DISCOVERY_INTERFACES}) reached"
            );
        }
        let daemon = ServiceDaemon::new_with_port(self.port)
            .with_context(|| format!("start mdns-sd daemon for interface {interface_index}"))?;
        // Isolate strictly to this single OS interface index: disables all
        // other interfaces (including loopback) so PTR/SRV/TXT/ADDR cache,
        // incoming packet acceptance, and outgoing queries are confined to
        // `interface_index` alone.
        daemon
            .disable_interface(IfKind::All)
            .context("disable all interfaces before per-interface pinning")?;
        daemon
            .enable_interface(vec![
                IfKind::IndexV4(interface_index),
                IfKind::IndexV6(interface_index),
            ])
            .with_context(|| format!("enable mdns-sd on interface index {interface_index}"))?;
        let cloned = daemon.clone();
        map.insert(
            interface_index,
            InterfaceDaemonEntry {
                daemon,
                browse_tasks: HashMap::new(),
            },
        );
        Ok(cloned)
    }
}

impl MdnsBackend for MdnsSdBackend {
    fn register_interface(&self, record: &AdvertisedLanRecord) -> Result<()> {
        let daemon = self.get_or_open_daemon(record.interface_index)?;
        let props: Vec<(&str, &str)> = record
            .txt_properties
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        // NEVER call `enable_addr_auto()`: publish ONLY this interface's
        // explicitly vetted normalized IP addresses.
        let mut info = ServiceInfo::new(
            &record.service_type,
            &record.instance_name,
            &record.srv_target,
            record.addresses.as_slice(),
            record.tcp_port.get(),
            props.as_slice(),
        )
        .with_context(|| {
            format!(
                "construct mdns-sd ServiceInfo for interface {}",
                record.interface_index
            )
        })?;
        info.set_interfaces(vec![
            IfKind::IndexV4(record.interface_index),
            IfKind::IndexV6(record.interface_index),
        ]);
        daemon.register(info).with_context(|| {
            format!(
                "register {} on interface {}",
                record.fullname, record.interface_index
            )
        })
    }

    fn unregister_interface(&self, interface_index: u32, fullname: &str) -> Result<()> {
        let daemon = {
            let map = self
                .daemons
                .lock()
                .expect("mdns-sd daemon map lock is not poisoned");
            map.get(&interface_index).map(|entry| entry.daemon.clone())
        };
        let Some(daemon) = daemon else {
            return Ok(());
        };
        if let Ok(rx) = daemon.unregister(fullname) {
            // Best-effort wait for RFC 6762 goodbye flush (bounded so teardown
            // never blocks or hangs).
            let _ = rx.recv_timeout(GOODBYE_TIMEOUT);
        }
        Ok(())
    }

    fn start_browse_interface(
        &self,
        interface: &DiscoveryInterface,
        service_type: &str,
    ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>> {
        let daemon = self.get_or_open_daemon(interface.index)?;
        let mdns_rx = daemon
            .browse(service_type)
            .with_context(|| format!("browse {service_type} on interface {}", interface.index))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let iface_index = interface.index;

        let forwarder = tokio::spawn(async move {
            while let Ok(event) = mdns_rx.recv_async().await {
                match event {
                    ServiceEvent::ServiceResolved(resolved) => {
                        let addresses =
                            extract_interface_scoped_addresses(&resolved.addresses, iface_index);
                        let txt_properties = resolved
                            .txt_properties
                            .iter()
                            .map(|prop| {
                                (
                                    prop.key().to_owned(),
                                    prop.val().map(|bytes| bytes.to_vec()),
                                )
                            })
                            .collect();
                        let instance_name = mdns_sd::instance_name_unescaped(&resolved.fullname);
                        if tx
                            .send(BrowseBackendEvent::Resolved {
                                interface_index: iface_index,
                                instance_name,
                                srv_target: resolved.host,
                                tcp_port: resolved.port,
                                txt_properties,
                                addresses,
                                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        let instance_name = mdns_sd::instance_name_unescaped(&fullname);
                        if tx
                            .send(BrowseBackendEvent::Removed {
                                interface_index: iface_index,
                                instance_name,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    ServiceEvent::SearchStopped(_) => break,
                    ServiceEvent::SearchStarted(_) | ServiceEvent::ServiceFound(_, _) | _ => {}
                }
            }
        });

        let mut map = self
            .daemons
            .lock()
            .expect("mdns-sd daemon map lock is not poisoned");
        if let Some(entry) = map.get_mut(&iface_index)
            && let Some(prev) = entry
                .browse_tasks
                .insert(service_type.to_owned(), forwarder)
        {
            prev.abort();
        }
        Ok(rx)
    }

    fn stop_browse_interface(&self, interface_index: u32, service_type: &str) {
        let daemon = {
            let mut map = self
                .daemons
                .lock()
                .expect("mdns-sd daemon map lock is not poisoned");
            if let Some(entry) = map.get_mut(&interface_index) {
                if let Some(task) = entry.browse_tasks.remove(service_type) {
                    task.abort();
                }
                Some(entry.daemon.clone())
            } else {
                None
            }
        };
        if let Some(daemon) = daemon {
            let _ = daemon.stop_browse(service_type);
        }
    }

    fn shutdown_interface(&self, interface_index: u32) {
        let entry = self
            .daemons
            .lock()
            .expect("mdns-sd daemon map lock is not poisoned")
            .remove(&interface_index);
        if let Some(entry) = entry {
            for (_, task) in entry.browse_tasks {
                task.abort();
            }
            if let Ok(rx) = entry.daemon.shutdown() {
                let _ = rx.recv_timeout(GOODBYE_TIMEOUT);
            }
        }
    }

    fn shutdown_all(&self) {
        let entries: Vec<InterfaceDaemonEntry> = self
            .daemons
            .lock()
            .expect("mdns-sd daemon map lock is not poisoned")
            .drain()
            .map(|(_, entry)| entry)
            .collect();
        for entry in entries {
            for (_, task) in entry.browse_tasks {
                task.abort();
            }
            if let Ok(rx) = entry.daemon.shutdown() {
                let _ = rx.recv_timeout(GOODBYE_TIMEOUT);
            }
        }
    }
}

impl Drop for MdnsSdBackend {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

/// Extracts ONLY IP addresses whose `mdns-sd` [`ScopedIp`] explicitly proves
/// receipt on `expected_interface_index` (rejecting zero/missing/mismatched
/// interface indices as uncertain confinement).
fn extract_interface_scoped_addresses(
    scoped: &HashSet<ScopedIp>,
    expected_interface_index: u32,
) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for addr in scoped {
        match addr {
            ScopedIp::V4(v4) => {
                if v4
                    .interface_ids()
                    .iter()
                    .any(|id| id.index != 0 && id.index == expected_interface_index)
                {
                    out.push(IpAddr::V4(*v4.addr()));
                }
            }
            ScopedIp::V6(v6) => {
                let id = v6.scope_id();
                if id.index != 0 && id.index == expected_interface_index {
                    out.push(IpAddr::V6(*v6.addr()));
                }
            }
            _ => {}
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// Per-interface LAN Advertiser
// ---------------------------------------------------------------------------

struct ActiveInterfaceAd {
    interface: EligibleAdvertiseInterface,
    record: AdvertisedLanRecord,
}

struct AdvertiserState {
    discovery_enabled: bool,
    listener: Option<OpenTcpListener>,
    listener_epoch: u64,
    enrolled_peers: usize,
    publication: ServingDiscoveryPublication,
    udp_port: Option<NonZeroU16>,
    active_secret_generation: Option<u64>,
    active_listener_epoch: Option<u64>,
    active_udp_port: Option<NonZeroU16>,
    active: BTreeMap<u32, ActiveInterfaceAd>,
    rotation_task: Option<JoinHandle<()>>,
}

/// Per-interface `_shaman._tcp.local.` LAN advertiser (Spec #1168, ADR-0120,
/// #1174).
///
/// Advertises ONLY while:
/// 1. `discovery_enabled` is `true`
/// 2. actual TCP listener is open
/// 3. `enrolled_peers > 0`
/// 4. `ServingDiscoveryPublication::Ready` stands
///
/// Rotates independent per-interface instance names and ephemeral SRV targets
/// together every `rotation_interval` (default 30 min, injectable) and on
/// network/interface change, wake, listener restart/rebind, or secret rekey,
/// sending best-effort goodbyes on every withdrawal or rotation.
pub(crate) struct LanAdvertiser {
    scanner: Arc<dyn LanInterfaceScanner>,
    backend: Arc<dyn MdnsBackend>,
    nonce_generator: NonceGenerator,
    policy: DirectAddressPolicy,
    rotation_interval: Duration,
    reconcile_lock: AsyncMutex<()>,
    state: StdMutex<AdvertiserState>,
}

impl LanAdvertiser {
    pub(crate) fn new(
        scanner: Arc<dyn LanInterfaceScanner>,
        backend: Arc<dyn MdnsBackend>,
        policy: DirectAddressPolicy,
        rotation_interval: Duration,
    ) -> Arc<Self> {
        Self::with_nonce_generator(
            scanner,
            backend,
            policy,
            rotation_interval,
            default_nonce_generator(),
        )
    }

    pub(crate) fn with_nonce_generator(
        scanner: Arc<dyn LanInterfaceScanner>,
        backend: Arc<dyn MdnsBackend>,
        policy: DirectAddressPolicy,
        rotation_interval: Duration,
        nonce_generator: NonceGenerator,
    ) -> Arc<Self> {
        Arc::new(Self {
            scanner,
            backend,
            nonce_generator,
            policy,
            rotation_interval: rotation_interval.max(Duration::from_millis(1)),
            reconcile_lock: AsyncMutex::new(()),
            state: StdMutex::new(AdvertiserState {
                discovery_enabled: true,
                listener: None,
                listener_epoch: 0,
                enrolled_peers: 0,
                publication: ServingDiscoveryPublication::Suppressed {
                    generation: 0,
                    reason: crate::serving::discovery_secret::SuppressionReason::Uninitialized,
                },
                udp_port: None,
                active_secret_generation: None,
                active_listener_epoch: None,
                active_udp_port: None,
                active: BTreeMap::new(),
                rotation_task: None,
            }),
        })
    }

    /// Starts the periodic rotation timer (every `rotation_interval`, default
    /// 30 min; injectable in tests). Safe to call once; replaces any previous
    /// timer.
    pub(crate) fn start_rotation_timer(self: &Arc<Self>) {
        let mut state = self.lock_state();
        if let Some(prev) = state.rotation_task.take() {
            prev.abort();
        }
        let weak = Arc::downgrade(self);
        let interval = self.rotation_interval;
        state.rotation_task = Some(tokio::spawn(async move {
            run_rotation_loop(weak, interval).await;
        }));
    }

    /// Updates `serving.discovery` enabled flag and reconciles immediately
    /// (withdrawing with goodbyes when disabled).
    pub(crate) async fn set_discovery_enabled(&self, enabled: bool) {
        {
            self.lock_state().discovery_enabled = enabled;
        }
        self.reconcile(false).await;
    }

    /// Updates the actual open TCP listener (`None` when closed). Every open
    /// or rebind advances `listener_epoch` so active ads rotate fresh instance
    /// and target names.
    pub(crate) async fn set_listener(&self, listener: Option<OpenTcpListener>) {
        {
            let mut state = self.lock_state();
            state.listener = listener;
            state.listener_epoch = state.listener_epoch.saturating_add(1);
        }
        self.reconcile(true).await;
    }

    /// Updates the count of currently enrolled peers and reconciles
    /// immediately (withdrawing with goodbyes when count drops to `0`).
    pub(crate) async fn set_enrolled_peers(&self, count: usize) {
        {
            self.lock_state().enrolled_peers = count;
        }
        self.reconcile(false).await;
    }

    /// Updates the serving discovery publication state (`Ready` or
    /// `Suppressed`). Immediately withdraws on `Suppressed` and rotates with
    /// fresh instance/target names when secret generation changes.
    pub(crate) async fn set_publication(&self, publication: ServingDiscoveryPublication) {
        let should_rotate = {
            let mut state = self.lock_state();
            let changed = state.publication != publication;
            state.publication = publication;
            changed
        };
        self.reconcile(should_rotate).await;
    }

    /// Optional QUIC UDP port advertised in TXT `q=<port>` (`None` in Phase 1).
    pub(crate) async fn set_udp_port(&self, udp_port: Option<NonZeroU16>) {
        let changed = {
            let mut state = self.lock_state();
            let changed = state.udp_port != udp_port;
            state.udp_port = udp_port;
            changed
        };
        if changed {
            self.reconcile(true).await;
        }
    }

    /// Rotates every active per-interface announcement (fresh instance name and
    /// ephemeral SRV target per interface) with best-effort goodbyes for old
    /// records.
    pub(crate) async fn rotate_now(&self) {
        self.reconcile(true).await;
    }

    /// Handles system wake: rotates all active announcements with fresh
    /// instance and target names and goodbyes for pre-sleep records.
    pub(crate) async fn on_wake(&self) {
        self.reconcile(true).await;
    }

    /// Handles network/interface change: re-scans host interfaces, withdraws
    /// gone interfaces with goodbyes, and rotates active interfaces with fresh
    /// instance and target names.
    pub(crate) async fn on_network_change(&self) {
        self.reconcile(true).await;
    }

    /// Stops periodic rotation and withdraws all active advertisements with
    /// best-effort goodbyes.
    pub(crate) async fn stop(&self) {
        let _guard = self.reconcile_lock.lock().await;
        let to_withdraw = {
            let mut state = self.lock_state();
            if let Some(task) = state.rotation_task.take() {
                task.abort();
            }
            drain_active_for_goodbye(&mut state)
        };
        self.send_goodbyes(to_withdraw);
        self.backend.shutdown_all();
    }

    /// Snapshot of currently active advertised records (for status and test
    /// inspection).
    pub(crate) fn active_records(&self) -> Vec<AdvertisedLanRecord> {
        self.lock_state()
            .active
            .values()
            .map(|ad| ad.record.clone())
            .collect()
    }

    /// Reconciles active per-interface advertisements against current state
    /// and host interfaces. When `force_rotate` is `true`, every surviving
    /// interface rotates to a fresh independent instance name and ephemeral
    /// SRV target with best-effort goodbyes for the replaced records.
    pub(crate) async fn reconcile(&self, force_rotate: bool) {
        let _guard = self.reconcile_lock.lock().await;

        let snapshot = {
            let state = self.lock_state();
            let can_advertise = state.discovery_enabled
                && state.enrolled_peers > 0
                && state.listener.is_some()
                && matches!(state.publication, ServingDiscoveryPublication::Ready { .. });
            if !can_advertise {
                None
            } else if let (
                Some(listener),
                ServingDiscoveryPublication::Ready {
                    serving_pin,
                    generation,
                    secret,
                },
            ) = (state.listener, &state.publication)
            {
                Some((
                    listener,
                    state.listener_epoch,
                    *serving_pin,
                    *generation,
                    secret.clone(),
                    state.udp_port,
                ))
            } else {
                None
            }
        };

        let Some((listener, listener_epoch, serving_pin, secret_gen, secret, udp_port)) = snapshot
        else {
            let to_withdraw = {
                let mut state = self.lock_state();
                drain_active_for_goodbye(&mut state)
            };
            self.send_goodbyes(to_withdraw);
            return;
        };

        let Some(tcp_port) = NonZeroU16::new(listener.address.port()) else {
            let to_withdraw = {
                let mut state = self.lock_state();
                drain_active_for_goodbye(&mut state)
            };
            self.send_goodbyes(to_withdraw);
            return;
        };

        let scanned = match self.scanner.scan().await {
            Ok(interfaces) => interfaces,
            Err(err) => {
                tracing::warn!("LAN discovery interface scan failed: {err}");
                return;
            }
        };
        let eligible = select_advertisable_interfaces(&scanned, listener, self.policy);

        // Re-check publication fence after async interface scan so an
        // intervening removal/rekey/disable/close cannot publish stale material!
        let still_current = {
            let state = self.lock_state();
            state.discovery_enabled
                && state.enrolled_peers > 0
                && state.listener == Some(listener)
                && state.listener_epoch == listener_epoch
                && state.udp_port == udp_port
                && matches!(
                    &state.publication,
                    ServingDiscoveryPublication::Ready {
                        serving_pin: cur_pin,
                        generation: cur_gen,
                        ..
                    } if *cur_pin == serving_pin && *cur_gen == secret_gen
                )
        };
        if !still_current {
            let to_withdraw = {
                let mut state = self.lock_state();
                let should_clear = !state.discovery_enabled
                    || state.enrolled_peers == 0
                    || state.listener.is_none()
                    || state.publication.is_suppressed();
                if should_clear {
                    drain_active_for_goodbye(&mut state)
                } else {
                    Vec::new()
                }
            };
            self.send_goodbyes(to_withdraw);
            return;
        }

        let eligible_by_idx: BTreeMap<u32, EligibleAdvertiseInterface> = eligible
            .into_iter()
            .map(|iface| (iface.index, iface))
            .collect();

        let (goodbyes, to_register): (Vec<(u32, String)>, Vec<EligibleAdvertiseInterface>) = {
            let mut state = self.lock_state();
            let global_rotate = force_rotate
                || state.active_secret_generation != Some(secret_gen)
                || state.active_listener_epoch != Some(listener_epoch)
                || state.active_udp_port != udp_port;

            let mut goodbyes = Vec::new();
            let mut to_register = Vec::new();

            // Withdraw interfaces that disappeared or whose IP set changed (or
            // all interfaces on global rotation).
            let existing_indices: Vec<u32> = state.active.keys().copied().collect();
            for idx in existing_indices {
                let keep = !global_rotate
                    && eligible_by_idx
                        .get(&idx)
                        .is_some_and(|next| state.active[&idx].interface == *next);
                if !keep && let Some(old) = state.active.remove(&idx) {
                    goodbyes.push((old.interface.index, old.record.fullname));
                }
            }

            for (idx, iface) in eligible_by_idx {
                if !state.active.contains_key(&idx) {
                    to_register.push(iface);
                }
            }

            state.active_secret_generation = Some(secret_gen);
            state.active_listener_epoch = Some(listener_epoch);
            state.active_udp_port = udp_port;
            (goodbyes, to_register)
        };

        // Send best-effort goodbyes for withdrawn/rotated records BEFORE
        // registering replacements.
        self.send_goodbyes(goodbyes);

        for iface in to_register {
            let Ok(record) = build_interface_record(
                &iface,
                &secret,
                &serving_pin,
                tcp_port,
                udp_port,
                &self.nonce_generator,
            ) else {
                tracing::warn!(
                    interface = %iface.name,
                    "could not generate LAN discovery nonce; skipping interface"
                );
                continue;
            };
            if let Err(err) = self.backend.register_interface(&record) {
                tracing::warn!(
                    interface = %iface.name,
                    "could not register LAN discovery announcement: {err:#}"
                );
                continue;
            }
            let mut state = self.lock_state();
            // Fence against concurrent stop/suppression while registering.
            let still_allowed = state.discovery_enabled
                && state.enrolled_peers > 0
                && state.listener_epoch == listener_epoch
                && matches!(
                    &state.publication,
                    ServingDiscoveryPublication::Ready {
                        serving_pin: cur_pin,
                        generation: cur_gen,
                        ..
                    } if *cur_pin == serving_pin && *cur_gen == secret_gen
                );
            if still_allowed {
                state.active.insert(
                    iface.index,
                    ActiveInterfaceAd {
                        interface: iface,
                        record,
                    },
                );
            } else {
                drop(state);
                let _ = self
                    .backend
                    .unregister_interface(record.interface_index, &record.fullname);
            }
        }
    }

    fn send_goodbyes(&self, goodbyes: Vec<(u32, String)>) {
        for (iface_idx, fullname) in goodbyes {
            if let Err(err) = self.backend.unregister_interface(iface_idx, &fullname) {
                tracing::debug!(
                    interface_index = iface_idx,
                    "best-effort LAN discovery goodbye failed: {err:#}"
                );
            }
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, AdvertiserState> {
        self.state
            .lock()
            .expect("LAN advertiser state lock is not poisoned")
    }
}

impl Drop for LanAdvertiser {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .expect("LAN advertiser state lock is not poisoned");
        if let Some(task) = state.rotation_task.take() {
            task.abort();
        }
        let goodbyes = drain_active_for_goodbye(state);
        for (iface_idx, fullname) in goodbyes {
            let _ = self.backend.unregister_interface(iface_idx, &fullname);
        }
    }
}

fn drain_active_for_goodbye(state: &mut AdvertiserState) -> Vec<(u32, String)> {
    state.active_secret_generation = None;
    state.active_listener_epoch = None;
    state.active_udp_port = None;
    let drained: Vec<(u32, String)> = state
        .active
        .values()
        .map(|ad| (ad.interface.index, ad.record.fullname.clone()))
        .collect();
    state.active.clear();
    drained
}

fn build_interface_record(
    iface: &EligibleAdvertiseInterface,
    secret: &DiscoverySecret,
    serving_pin: &Fingerprint,
    tcp_port: NonZeroU16,
    udp_port: Option<NonZeroU16>,
    nonce_generator: &NonceGenerator,
) -> Result<AdvertisedLanRecord> {
    let nonce = nonce_generator()?;
    let instance = DiscoveryInstance::for_announcement(secret, serving_pin, nonce);
    let instance_name = instance.encode();
    let srv_target = instance.ephemeral_srv_target();
    let fullname = format!("{instance_name}.{DISCOVERY_SERVICE_TYPE}");
    let txt_properties = format_discovery_txt_records(udp_port);
    Ok(AdvertisedLanRecord {
        interface_index: iface.index,
        interface_name: iface.name.clone(),
        service_type: DISCOVERY_SERVICE_TYPE.to_owned(),
        instance_name,
        fullname,
        srv_target,
        tcp_port,
        txt_properties,
        addresses: iface.addresses.clone(),
    })
}

async fn run_rotation_loop(weak: Weak<LanAdvertiser>, interval: Duration) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate tick; initial reconcile already ran.
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let Some(advertiser) = weak.upgrade() else {
            break;
        };
        advertiser.reconcile(true).await;
    }
}

// ---------------------------------------------------------------------------
// Independent per-interface LAN Browser
// ---------------------------------------------------------------------------

struct ActiveBrowseInterface {
    interface: DiscoveryInterface,
    browse_generation: u64,
    task: JoinHandle<()>,
}

struct BrowserState {
    active: BTreeMap<u32, ActiveBrowseInterface>,
    watcher_task: Option<JoinHandle<()>>,
}

/// Independent per-interface `_shaman._tcp.local.` LAN browser (Spec #1168,
/// ADR-0120, #1174).
///
/// Runs independently of local serving (works with serving disabled and works
/// for paired remotes whose last `PairingUpdate` reported `Closed`), browsing
/// ONLY while [`Redeemer::has_discovery_eligible_remotes`] is `true`.
pub(crate) struct LanBrowser {
    redeemer: Redeemer,
    scanner: Arc<dyn LanInterfaceScanner>,
    backend: Arc<dyn MdnsBackend>,
    policy: DirectAddressPolicy,
    sync_lock: AsyncMutex<()>,
    state: StdMutex<BrowserState>,
}

impl LanBrowser {
    pub(crate) fn new(
        redeemer: Redeemer,
        scanner: Arc<dyn LanInterfaceScanner>,
        backend: Arc<dyn MdnsBackend>,
        policy: DirectAddressPolicy,
    ) -> Arc<Self> {
        Arc::new(Self {
            redeemer,
            scanner,
            backend,
            policy,
            sync_lock: AsyncMutex::new(()),
            state: StdMutex::new(BrowserState {
                active: BTreeMap::new(),
                watcher_task: None,
            }),
        })
    }

    /// Starts watching paired-remote discovery eligibility changes so browsing
    /// automatically starts when an eligible paired remote appears and stops
    /// when the last one is removed/revoked/disabled.
    pub(crate) fn start_eligibility_watcher(self: &Arc<Self>) {
        let mut state = self.lock_state();
        if let Some(prev) = state.watcher_task.take() {
            prev.abort();
        }
        let weak = Arc::downgrade(self);
        let mut eligibility_rx = self.redeemer.subscribe_discovery_eligibility();
        state.watcher_task = Some(tokio::spawn(async move {
            loop {
                if eligibility_rx.changed().await.is_err() {
                    break;
                }
                let Some(browser) = weak.upgrade() else {
                    break;
                };
                browser.sync().await;
            }
        }));
    }

    /// Reconciles active per-interface browse subscriptions against paired
    /// remote eligibility and current up host interfaces.
    pub(crate) async fn sync(&self) {
        let _guard = self.sync_lock.lock().await;

        if !self.redeemer.has_discovery_eligible_remotes() {
            self.stop_all_browses_locked();
            return;
        }

        let browse_generation = self.redeemer.lan_discovery_cache().browse_generation();
        let scanned = match self.scanner.scan().await {
            Ok(interfaces) => interfaces,
            Err(err) => {
                tracing::warn!("LAN discovery browser interface scan failed: {err}");
                return;
            }
        };
        let eligible = select_browsable_interfaces(&scanned, self.policy);

        // Re-check eligibility and browse_generation after async scan.
        if !self.redeemer.has_discovery_eligible_remotes()
            || self.redeemer.lan_discovery_cache().browse_generation() != browse_generation
        {
            self.stop_all_browses_locked();
            return;
        }

        let eligible_by_idx: BTreeMap<u32, DiscoveryInterface> = eligible
            .into_iter()
            .map(|iface| (iface.index, iface))
            .collect();

        let (removed, to_start): (Vec<u32>, Vec<DiscoveryInterface>) = {
            let mut state = self.lock_state();
            let mut removed = Vec::new();
            let existing: Vec<u32> = state.active.keys().copied().collect();
            for idx in existing {
                let keep = eligible_by_idx.get(&idx).is_some_and(|next| {
                    let cur = &state.active[&idx];
                    cur.browse_generation == browse_generation && cur.interface == *next
                });
                if !keep && let Some(old) = state.active.remove(&idx) {
                    old.task.abort();
                    removed.push(idx);
                }
            }
            let mut to_start = Vec::new();
            for (idx, iface) in eligible_by_idx {
                if !state.active.contains_key(&idx) {
                    to_start.push(iface);
                }
            }
            (removed, to_start)
        };

        for idx in removed {
            self.backend
                .stop_browse_interface(idx, DISCOVERY_SERVICE_TYPE);
            self.redeemer
                .lan_discovery_cache()
                .on_interface_removed(idx);
        }

        for iface in to_start {
            let rx = match self
                .backend
                .start_browse_interface(&iface, DISCOVERY_SERVICE_TYPE)
            {
                Ok(rx) => rx,
                Err(err) => {
                    tracing::warn!(
                        interface = %iface.name,
                        "could not start LAN discovery browse on interface: {err:#}"
                    );
                    continue;
                }
            };
            let redeemer = self.redeemer.clone();
            let iface_for_task = iface.clone();
            let task = tokio::spawn(async move {
                drive_interface_browse(redeemer, iface_for_task, browse_generation, rx).await;
            });
            self.lock_state().active.insert(
                iface.index,
                ActiveBrowseInterface {
                    interface: iface,
                    browse_generation,
                    task,
                },
            );
        }
    }

    /// Handles system wake: evicts cached LAN candidates, bumps browse
    /// generation to fence stale callbacks, tears down old browsers, and
    /// restarts browsing if eligible paired remotes exist.
    pub(crate) async fn on_wake(&self) {
        self.redeemer.note_system_wake();
        {
            let _guard = self.sync_lock.lock().await;
            self.stop_all_browses_locked();
        }
        self.sync().await;
    }

    /// Handles network/interface change: evicts cached LAN candidates, bumps
    /// browse generation, tears down old browsers, and restarts browsing on
    /// current interfaces if eligible paired remotes exist.
    pub(crate) async fn on_network_change(&self) {
        self.redeemer.note_network_change();
        {
            let _guard = self.sync_lock.lock().await;
            self.stop_all_browses_locked();
        }
        self.sync().await;
    }

    /// Handles proxy or discovery policy change: evicts cached LAN candidates,
    /// bumps browse generation, tears down old browsers, and restarts browsing
    /// if policy remains enabled and eligible remotes exist.
    pub(crate) async fn on_policy_change(&self) {
        self.redeemer.note_lan_discovery_policy_change();
        {
            let _guard = self.sync_lock.lock().await;
            self.stop_all_browses_locked();
        }
        self.sync().await;
    }

    /// Stops all active browsers and eligibility watcher cleanly.
    pub(crate) async fn stop(&self) {
        let _guard = self.sync_lock.lock().await;
        if let Some(watcher) = self.lock_state().watcher_task.take() {
            watcher.abort();
        }
        self.stop_all_browses_locked();
        self.backend.shutdown_all();
    }

    /// Currently actively browsed interface indices (for diagnostics & tests).
    pub(crate) fn active_interfaces(&self) -> Vec<u32> {
        self.lock_state().active.keys().copied().collect()
    }

    fn stop_all_browses_locked(&self) {
        let removed: Vec<(u32, ActiveBrowseInterface)> = {
            let mut state = self.lock_state();
            std::mem::take(&mut state.active).into_iter().collect()
        };
        for (idx, entry) in removed {
            entry.task.abort();
            self.backend
                .stop_browse_interface(idx, DISCOVERY_SERVICE_TYPE);
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BrowserState> {
        self.state
            .lock()
            .expect("LAN browser state lock is not poisoned")
    }
}

impl Drop for LanBrowser {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .expect("LAN browser state lock is not poisoned");
        if let Some(watcher) = state.watcher_task.take() {
            watcher.abort();
        }
        for (idx, entry) in std::mem::take(&mut state.active) {
            entry.task.abort();
            self.backend
                .stop_browse_interface(idx, DISCOVERY_SERVICE_TYPE);
        }
    }
}

async fn drive_interface_browse(
    redeemer: Redeemer,
    interface: DiscoveryInterface,
    browse_generation: u64,
    mut rx: mpsc::UnboundedReceiver<BrowseBackendEvent>,
) {
    while let Some(event) = rx.recv().await {
        // Fence stale callbacks promptly if browse_generation advanced.
        if redeemer.lan_discovery_cache().browse_generation() != browse_generation {
            break;
        }
        match event {
            BrowseBackendEvent::Resolved {
                interface_index,
                instance_name,
                srv_target: _,
                tcp_port,
                txt_properties,
                addresses,
                ttl,
            } => {
                if interface_index != interface.index {
                    continue;
                }
                let udp_port = parse_discovery_txt_quic_port(
                    txt_properties
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_deref())),
                );
                let observed = ObservedLanService {
                    instance_name,
                    tcp_port,
                    udp_port,
                    addresses,
                    interface: interface.clone(),
                    ttl,
                    browse_generation,
                };
                let outcome = redeemer.ingest_lan_discovery(&observed);
                for (remote_name, _, _) in outcome.changed_remotes {
                    // Coalesced bounded upgrade ONLY if actively on Relay;
                    // never probes idle remotes.
                    let _ = redeemer.trigger_lan_upgrade_on_active_relay(&remote_name);
                }
            }
            BrowseBackendEvent::Removed {
                interface_index,
                instance_name,
            } => {
                if interface_index != interface.index {
                    continue;
                }
                redeemer
                    .lan_discovery_cache()
                    .remove_instance(&instance_name, interface_index);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic FakeMdnsBackend & Comprehensive Regression Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::atomic::{AtomicU64, Ordering},
    };

    use shaman_pairing::{
        DirectListenerOffer, DiscoveryApplyOutcome, GivenIdentity, IdentityMaterial,
        PairingProtocol, REMOTES_FILE, RedeemerTimings, StagedPairingUpdate, StoredRemote,
        TransportSupport,
        discovery::{DISCOVERY_INSTANCE_LEN, DiscoverySecret},
        write_private_json,
    };
    use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus, Way};

    use super::*;

    struct ScriptedLanScanner {
        interfaces: StdMutex<Vec<HostLanInterface>>,
    }

    impl ScriptedLanScanner {
        fn new(interfaces: Vec<HostLanInterface>) -> Arc<Self> {
            Arc::new(Self {
                interfaces: StdMutex::new(interfaces),
            })
        }

        fn set(&self, interfaces: Vec<HostLanInterface>) {
            *self.interfaces.lock().unwrap() = interfaces;
        }
    }

    impl LanInterfaceScanner for ScriptedLanScanner {
        fn scan(
            &self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<HostLanInterface>>> + Send + 'static>>
        {
            let snapshot = self.interfaces.lock().unwrap().clone();
            Box::pin(async move { Ok(snapshot) })
        }
    }

    #[derive(Default)]
    struct FakeBackendState {
        live: HashMap<(u32, String), AdvertisedLanRecord>,
        emitted_history: Vec<AdvertisedLanRecord>,
        goodbyes: Vec<(u32, String)>,
        browses: HashMap<u32, Vec<mpsc::UnboundedSender<BrowseBackendEvent>>>,
    }

    #[derive(Default)]
    struct FakeMdnsBackend {
        state: StdMutex<FakeBackendState>,
    }

    impl FakeMdnsBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn live_records(&self) -> Vec<AdvertisedLanRecord> {
            let mut records: Vec<_> = self.state.lock().unwrap().live.values().cloned().collect();
            records.sort_by_key(|r| (r.interface_index, r.fullname.clone()));
            records
        }

        fn emitted_history(&self) -> Vec<AdvertisedLanRecord> {
            self.state.lock().unwrap().emitted_history.clone()
        }

        fn goodbyes(&self) -> Vec<(u32, String)> {
            self.state.lock().unwrap().goodbyes.clone()
        }

        fn inject_event(&self, interface_index: u32, event: BrowseBackendEvent) {
            let senders = self
                .state
                .lock()
                .unwrap()
                .browses
                .get(&interface_index)
                .cloned()
                .unwrap_or_default();
            for tx in senders {
                let _ = tx.send(event.clone());
            }
        }
    }

    impl MdnsBackend for FakeMdnsBackend {
        fn register_interface(&self, record: &AdvertisedLanRecord) -> Result<()> {
            let mut state = self.state.lock().unwrap();
            state.live.insert(
                (record.interface_index, record.fullname.clone()),
                record.clone(),
            );
            state.emitted_history.push(record.clone());
            Ok(())
        }

        fn unregister_interface(&self, interface_index: u32, fullname: &str) -> Result<()> {
            let mut state = self.state.lock().unwrap();
            state.live.remove(&(interface_index, fullname.to_owned()));
            state.goodbyes.push((interface_index, fullname.to_owned()));
            Ok(())
        }

        fn start_browse_interface(
            &self,
            interface: &DiscoveryInterface,
            _service_type: &str,
        ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>> {
            let (tx, rx) = mpsc::unbounded_channel();
            self.state
                .lock()
                .unwrap()
                .browses
                .entry(interface.index)
                .or_default()
                .push(tx);
            Ok(rx)
        }

        fn stop_browse_interface(&self, interface_index: u32, _service_type: &str) {
            self.state.lock().unwrap().browses.remove(&interface_index);
        }

        fn shutdown_interface(&self, interface_index: u32) {
            let mut state = self.state.lock().unwrap();
            state.browses.remove(&interface_index);
            state.live.retain(|(idx, _), _| *idx != interface_index);
        }

        fn shutdown_all(&self) {
            let mut state = self.state.lock().unwrap();
            state.browses.clear();
            state.live.clear();
        }
    }

    fn sequential_nonce_generator() -> NonceGenerator {
        let counter = Arc::new(AtomicU64::new(1));
        Arc::new(move || {
            let n = counter.fetch_add(1, Ordering::AcqRel);
            let mut bytes = [0u8; 16];
            bytes[..8].copy_from_slice(&n.to_be_bytes());
            bytes[8..].copy_from_slice(&(!n).to_be_bytes());
            Ok(DiscoveryNonce::from_bytes(bytes))
        })
    }

    fn iface_v4(index: u32, name: &str, ip: &str, prefix_len: u8, is_up: bool) -> HostLanInterface {
        let parsed: Ipv4Addr = ip.parse().unwrap();
        HostLanInterface {
            index,
            name: name.to_owned(),
            is_up,
            is_loopback: parsed.is_loopback(),
            addresses: vec![IpAddr::V4(parsed)],
            on_link_prefixes: vec![IpPrefix::v4(parsed, prefix_len).unwrap()],
        }
    }

    fn seed_remote(
        data_dir: &std::path::Path,
        name: &str,
        server_pin: Fingerprint,
    ) -> StoredRemote {
        let stored = StoredRemote {
            remote: Remote {
                name: name.to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
            },
            server_pin,
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: shaman_pairing::StoredDirectWays {
                tracked: true,
                listener_state: shaman_pairing::StoredListenerState::Closed,
                ..shaman_pairing::StoredDirectWays::default()
            },
        };
        write_private_json(&data_dir.join(REMOTES_FILE), &vec![stored.clone()]).unwrap();
        stored
    }

    #[tokio::test]
    async fn advertiser_gates_on_peers_listener_discovery_and_ready_secret_rotates_and_leaks_zero_metadata()
     {
        let mut en0 = iface_v4(4, "en0", "192.168.10.20", 24, true);
        // Add ineligible link-local & loopback addresses to verify strict filtering!
        en0.addresses.push("169.254.1.9".parse().unwrap());
        en0.addresses.push("fe80::42".parse().unwrap());
        en0.addresses.push("127.0.0.1".parse().unwrap());
        en0.addresses.push("fd12:3456:789a::20".parse().unwrap());

        let en1 = iface_v4(7, "en1", "10.20.30.40", 24, true);
        let down = iface_v4(9, "en2", "172.16.0.5", 24, false);

        let scanner = ScriptedLanScanner::new(vec![en0.clone(), en1.clone(), down]);
        let backend = FakeMdnsBackend::new();
        let advertiser = LanAdvertiser::with_nonce_generator(
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            Duration::from_millis(40), // injectable 30-min rotation interval!
            sequential_nonce_generator(),
        );

        let serving_pin = Fingerprint::from_bytes([0xAB; 32]);
        let secret_v1 = DiscoverySecret::from_bytes([0x11; 32]);
        let secret_v2 = DiscoverySecret::from_bytes([0x22; 32]);
        let listener = OpenTcpListener {
            address: "0.0.0.0:7443".parse::<SocketAddr>().unwrap(),
            dual_stack: false,
        };

        // 1. Gating: MUST NOT advertise until ALL four conditions hold!
        advertiser.set_listener(Some(listener)).await;
        advertiser
            .set_publication(ServingDiscoveryPublication::Ready {
                serving_pin,
                generation: 1,
                secret: secret_v1.clone(),
            })
            .await;
        assert!(
            backend.live_records().is_empty(),
            "must not advertise with 0 enrolled peers"
        );

        advertiser.set_enrolled_peers(2).await;
        let live_v1 = backend.live_records();
        assert_eq!(live_v1.len(), 2, "one record per eligible up interface");

        // 2. Inspect emitted records for address isolation and ZERO identifying metadata leaks!
        let rec_en0 = live_v1.iter().find(|r| r.interface_index == 4).unwrap();
        let rec_en1 = live_v1.iter().find(|r| r.interface_index == 7).unwrap();

        // Each interface advertises ONLY its own eligible IPv4 (wildcard 0.0.0.0 excludes IPv6)!
        assert_eq!(
            rec_en0.addresses,
            vec!["192.168.10.20".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(
            rec_en1.addresses,
            vec!["10.20.30.40".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(rec_en0.service_type, DISCOVERY_SERVICE_TYPE);
        assert_eq!(rec_en1.service_type, DISCOVERY_SERVICE_TYPE);
        assert_eq!(rec_en0.tcp_port.get(), 7443);
        assert_eq!(rec_en1.tcp_port.get(), 7443);
        // Phase 1 TXT `q` MUST be absent (completely empty TXT).
        assert!(rec_en0.txt_properties.is_empty());
        assert!(rec_en1.txt_properties.is_empty());
        // Independent rotating instance & ephemeral SRV target names per interface!
        assert_eq!(rec_en0.instance_name.len(), DISCOVERY_INSTANCE_LEN);
        assert_eq!(rec_en1.instance_name.len(), DISCOVERY_INSTANCE_LEN);
        assert_ne!(rec_en0.instance_name, rec_en1.instance_name);
        assert_ne!(rec_en0.srv_target, rec_en1.srv_target);
        assert!(rec_en0.srv_target.ends_with(".local."));
        assert!(rec_en1.srv_target.ends_with(".local."));

        // Assert zero identifying metadata leaks (no hostname, fingerprint, secret, peer count).
        let pin_hex = serving_pin.to_hex();
        let secret_b64 = secret_v1.to_base64url();
        let local_hostname = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        for rec in &live_v1 {
            let parsed = DiscoveryInstance::parse(&rec.instance_name).unwrap();
            assert!(parsed.matches(&serving_pin, &secret_v1));
            assert_eq!(rec.srv_target, parsed.ephemeral_srv_target());
            let joined = format!(
                "{}|{}|{:?}",
                rec.instance_name, rec.srv_target, rec.txt_properties
            )
            .to_ascii_lowercase();
            assert!(!joined.contains(&pin_hex));
            assert!(!joined.contains(&pin_hex[..12]));
            assert!(!joined.contains(&secret_b64.to_ascii_lowercase()));
            if local_hostname.len() >= 4 {
                assert!(
                    !joined.contains(&local_hostname),
                    "emitted record must never leak machine hostname"
                );
            }
        }

        // 3. Periodic rotation (injectable 40 ms timer standing in for 30 min) rotates BOTH
        //    instance name and ephemeral SRV target per interface with best-effort goodbyes!
        advertiser.start_rotation_timer();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let now_live = backend.live_records();
            if now_live.len() == 2
                && now_live[0].instance_name != live_v1[0].instance_name
                && now_live[1].instance_name != live_v1[1].instance_name
            {
                assert_ne!(now_live[0].srv_target, live_v1[0].srv_target);
                assert_ne!(now_live[1].srv_target, live_v1[1].srv_target);
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for rotation"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            backend.goodbyes().contains(&(4, rec_en0.fullname.clone())),
            "rotation must send best-effort goodbye for old en0 record"
        );
        assert!(
            backend.goodbyes().contains(&(7, rec_en1.fullname.clone())),
            "rotation must send best-effort goodbye for old en1 record"
        );

        // 4. Secret rekey / Suppressed withdraws immediately, then Ready(v2) advertises under v2!
        advertiser
            .set_publication(ServingDiscoveryPublication::Suppressed {
                generation: 2,
                reason: crate::serving::discovery_secret::SuppressionReason::Rotating(
                    crate::serving::discovery_secret::InvalidationReason::PeerRemoved,
                ),
            })
            .await;
        assert!(backend.live_records().is_empty());

        advertiser
            .set_publication(ServingDiscoveryPublication::Ready {
                serving_pin,
                generation: 3,
                secret: secret_v2.clone(),
            })
            .await;
        let live_v2 = backend.live_records();
        assert_eq!(live_v2.len(), 2);
        for rec in &live_v2 {
            let parsed = DiscoveryInstance::parse(&rec.instance_name).unwrap();
            assert!(parsed.matches(&serving_pin, &secret_v2));
            assert!(!parsed.matches(&serving_pin, &secret_v1));
        }

        // 5. Turning `serving.discovery` off withdraws with goodbyes!
        advertiser.set_discovery_enabled(false).await;
        assert!(backend.live_records().is_empty());
        advertiser.set_discovery_enabled(true).await;
        assert_eq!(backend.live_records().len(), 2);

        // 6. Specific bind advertises ONLY that specific IP on its matching interface!
        advertiser
            .set_listener(Some(OpenTcpListener {
                address: "192.168.10.20:8443".parse::<SocketAddr>().unwrap(),
                dual_stack: false,
            }))
            .await;
        let specific = backend.live_records();
        assert_eq!(specific.len(), 1);
        assert_eq!(specific[0].interface_index, 4);
        assert_eq!(specific[0].tcp_port.get(), 8443);
        assert_eq!(
            specific[0].addresses,
            vec!["192.168.10.20".parse::<IpAddr>().unwrap()]
        );

        // 7. Closing listener or removing last peer withdraws immediately with goodbyes!
        advertiser.set_listener(None).await;
        assert!(backend.live_records().is_empty());
        assert!(backend.emitted_history().len() >= 6);

        advertiser.stop().await;
    }

    #[tokio::test]
    async fn browser_works_independently_of_serving_including_closed_remotes_overlapping_subnets_malformed_q_and_evictions()
     {
        let data = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0xCD; 32]);
        let stored = seed_remote(data.path(), "studio", server_pin);

        // Two interfaces with OVERLAPPING 192.168.1.0/24 subnets!
        let en0 = iface_v4(4, "en0", "192.168.1.10", 24, true);
        let en1 = iface_v4(7, "en1", "192.168.1.11", 24, true);
        let scanner = ScriptedLanScanner::new(vec![en0.clone(), en1.clone()]);
        let backend = FakeMdnsBackend::new();

        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(client_id)),
            RedeemerTimings::default(),
        )
        .unwrap()
        .with_direct_proxies(shaman_pairing::DirectProxies::given("", "*"));

        let browser = LanBrowser::new(
            redeemer.clone(),
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
        );

        // No discovery secret yet -> MUST NOT browse (never a nearby unpaired picker!).
        browser.sync().await;
        assert!(browser.active_interfaces().is_empty());

        // Apply authenticated `Closed` update carrying a discovery secret:
        // Browsing MUST activate even with serving completely off AND remote listener Closed!
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        let secret = DiscoverySecret::from_bytes([0x5A; 32]);
        let closed = StagedPairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
        };
        assert_eq!(
            redeemer.apply_staged_update_discovery(&stored, epoch, seq, &closed),
            DiscoveryApplyOutcome::Applied
        );
        assert!(redeemer.is_direct_suspended("studio"));

        browser.sync().await;
        assert_eq!(browser.active_interfaces(), vec![4, 7]);

        // Inject matched announcement on en0 with MALFORMED `q=notaport` and unknown TXT key,
        // plus matched announcement on en1 with the SAME IP 192.168.1.42 (overlapping subnet!)
        // and valid `q=7443`, plus an UNMATCHED stranger announcement!
        let inst_en0 = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0xA1; 16]),
        )
        .encode();
        let inst_en1 = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0xB2; 16]),
        )
        .encode();
        let stranger_inst = DiscoveryInstance::for_announcement(
            &DiscoverySecret::from_bytes([0xFF; 32]),
            &Fingerprint::from_bytes([0xEE; 32]),
            DiscoveryNonce::from_bytes([0xC3; 16]),
        )
        .encode();

        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: stranger_inst,
                srv_target: "stranger.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec!["192.168.1.99".parse().unwrap()],
                ttl: Duration::from_secs(60),
            },
        );
        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: inst_en0.clone(),
                srv_target: "en0-ephemeral.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![
                    ("q".to_owned(), Some(b"notaport".to_vec())),
                    ("future".to_owned(), Some(b"ignored".to_vec())),
                ],
                addresses: vec![
                    "192.168.1.42".parse().unwrap(),
                    "10.0.0.99".parse().unwrap(), // off-link -> rejected!
                ],
                ttl: Duration::from_secs(60),
            },
        );
        // Duplicate announcement on en0!
        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: inst_en0.to_ascii_uppercase(),
                srv_target: "en0-ephemeral.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![("q".to_owned(), Some(b"0".to_vec()))],
                addresses: vec!["192.168.1.42".parse().unwrap()],
                ttl: Duration::from_secs(60),
            },
        );
        // Overlapping subnet same IP on en1 with valid `q=7443`!
        backend.inject_event(
            7,
            BrowseBackendEvent::Resolved {
                interface_index: 7,
                instance_name: inst_en1,
                srv_target: "en1-ephemeral.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![("Q".to_owned(), Some(b"7443".to_vec()))],
                addresses: vec!["192.168.1.42".parse().unwrap()],
                ttl: Duration::from_secs(60),
            },
        );

        // Wait for browse tasks to process injected events.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let candidates = loop {
            let cands = redeemer.fresh_lan_candidates_for(&stored);
            if cands.len() == 2 {
                break cands;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for 2 candidates"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let c_en0 = candidates.iter().find(|c| c.interface_index == 4).unwrap();
        let c_en1 = candidates.iter().find(|c| c.interface_index == 7).unwrap();
        assert_eq!(c_en0.ip, "192.168.1.42".parse::<IpAddr>().unwrap());
        assert_eq!(
            c_en0.ports.udp, None,
            "malformed q leaves TCP usable with udp=None"
        );
        assert_eq!(c_en1.ip, "192.168.1.42".parse::<IpAddr>().unwrap());
        assert_eq!(c_en1.ports.udp, NonZeroU16::new(7443));

        // Zero persistence: remotes.json MUST NOT contain discovered 192.168.1.42!
        redeemer.flush_pending_writes_sync();
        let remotes_json = std::fs::read_to_string(data.path().join(REMOTES_FILE)).unwrap();
        assert!(!remotes_json.contains("192.168.1.42"));

        // Goodbye on en0 removes ONLY en0's candidate, leaving en1 intact!
        backend.inject_event(
            4,
            BrowseBackendEvent::Removed {
                interface_index: 4,
                instance_name: inst_en0,
            },
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let cands = redeemer.fresh_lan_candidates_for(&stored);
            if cands.len() == 1 && cands[0].interface_index == 7 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for goodbye eviction"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // System wake evicts remaining candidates immediately!
        browser.on_wake().await;
        assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());

        // Removing the remote stops browsing completely!
        redeemer.delete_remote("studio").ok().unwrap();
        browser.sync().await;
        assert!(browser.active_interfaces().is_empty());

        browser.stop().await;
        redeemer.shutdown().await;
    }

    /// Real `mdns-sd` adapter responder-coexistence & loopback smoke test on
    /// an isolated custom UDP port (`ServiceDaemon::new_with_port`), proving:
    /// - Two `MdnsSdBackend` daemons coexist on the exact same port via
    ///   `SO_REUSEADDR`/`SO_REUSEPORT` (just as Shaman coexists with macOS
    ///   `mDNSResponder`, Linux Avahi/systemd-resolved, headless Linux, and
    ///   Windows DNS Client).
    /// - Registration without `addr_auto`, per-interface pinning, and
    ///   best-effort goodbye unregistration succeed cleanly on real sockets.
    #[tokio::test]
    async fn mdns_sd_backend_coexists_with_sibling_responder_and_unregisters_cleanly() {
        // Reserve a free ephemeral UDP port so we never interfere with LAN 5353.
        let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let interfaces = scan_os_lan_interfaces().expect("scan OS interfaces");
        let loopback = interfaces
            .into_iter()
            .find(|iface| iface.is_loopback && iface.index != 0)
            .expect("host has a loopback interface with nonzero index");

        let responder_a = MdnsSdBackend::with_port(port);
        let responder_b = MdnsSdBackend::with_port(port);

        let pin = Fingerprint::from_bytes([0x44; 32]);
        let secret = DiscoverySecret::from_bytes([0x77; 32]);
        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &pin,
            DiscoveryNonce::from_bytes([0x19; 16]),
        );
        let record = AdvertisedLanRecord {
            interface_index: loopback.index,
            interface_name: loopback.name.clone(),
            service_type: DISCOVERY_SERVICE_TYPE.to_owned(),
            instance_name: inst.encode(),
            fullname: format!("{}.{DISCOVERY_SERVICE_TYPE}", inst.encode()),
            srv_target: inst.ephemeral_srv_target(),
            tcp_port: NonZeroU16::new(7443).unwrap(),
            txt_properties: format_discovery_txt_records(None),
            addresses: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        };

        // Sibling browser & advertiser coexist on the exact same UDP port!
        let browse_iface = DiscoveryInterface {
            index: loopback.index,
            name: loopback.name.clone(),
            on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap()],
        };
        let _browse_rx = responder_b
            .start_browse_interface(&browse_iface, DISCOVERY_SERVICE_TYPE)
            .expect("second mdns-sd daemon coexists on same UDP port");
        responder_a
            .register_interface(&record)
            .expect("register _shaman._tcp.local. on pinned interface");

        // Best-effort goodbye & clean shutdown of both daemons!
        responder_a
            .unregister_interface(record.interface_index, &record.fullname)
            .expect("best-effort goodbye succeeds");
        responder_b.stop_browse_interface(browse_iface.index, DISCOVERY_SERVICE_TYPE);
        responder_b.shutdown_interface(browse_iface.index);
        responder_a.shutdown_all();
        responder_b.shutdown_all();
    }

    #[tokio::test]
    async fn advertiser_rotates_on_wake_network_change_and_optional_q_and_default_interval_is_30_min()
     {
        assert_eq!(
            DEFAULT_DISCOVERY_ROTATION_INTERVAL,
            Duration::from_secs(30 * 60)
        );
        // Exercise `OsLanInterfaceScanner` on this host (pure Rust, no Avahi/D-Bus).
        let os_ifaces = OsLanInterfaceScanner
            .scan()
            .await
            .expect("scan OS interfaces");
        assert!(
            os_ifaces
                .iter()
                .all(|iface| iface.index != 0 && !iface.name.is_empty()),
            "every scanned host interface must carry a nonzero index and non-empty name"
        );

        let en0 = iface_v4(4, "en0", "192.168.50.10", 24, true);
        let en1 = iface_v4(7, "en1", "10.0.50.10", 24, true);
        let scanner = ScriptedLanScanner::new(vec![en0.clone(), en1.clone()]);
        let backend = FakeMdnsBackend::new();
        let advertiser = LanAdvertiser::new(
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            DEFAULT_DISCOVERY_ROTATION_INTERVAL,
        );

        let pin = Fingerprint::from_bytes([0x51; 32]);
        let secret = DiscoverySecret::from_bytes([0x61; 32]);
        advertiser
            .set_listener(Some(OpenTcpListener {
                address: "0.0.0.0:7443".parse::<SocketAddr>().unwrap(),
                dual_stack: false,
            }))
            .await;
        advertiser.set_enrolled_peers(1).await;
        advertiser
            .set_publication(ServingDiscoveryPublication::Ready {
                serving_pin: pin,
                generation: 1,
                secret,
            })
            .await;

        let initial = advertiser.active_records();
        assert_eq!(initial.len(), 2);

        // Explicit rotate_now rotates instance & target on every interface.
        advertiser.rotate_now().await;
        let after_rotate = advertiser.active_records();
        assert_eq!(after_rotate.len(), 2);
        assert_ne!(after_rotate[0].instance_name, initial[0].instance_name);
        assert_ne!(after_rotate[0].srv_target, initial[0].srv_target);

        // System wake rotates instance & target with goodbyes.
        advertiser.on_wake().await;
        let after_wake = advertiser.active_records();
        assert_eq!(after_wake.len(), 2);
        assert_ne!(after_wake[0].instance_name, after_rotate[0].instance_name);
        assert_ne!(after_wake[0].srv_target, after_rotate[0].srv_target);

        // Network change dropping en1 withdraws en1 with goodbye and rotates en0.
        scanner.set(vec![en0]);
        advertiser.on_network_change().await;
        let after_net = advertiser.active_records();
        assert_eq!(after_net.len(), 1);
        assert_eq!(after_net[0].interface_index, 4);
        assert_ne!(after_net[0].instance_name, after_wake[0].instance_name);
        assert!(backend.goodbyes().iter().any(|(idx, _)| *idx == 7));

        // Optional `q=<udp_port>` emits solely `q` when set (Phase 2 readiness)
        // and reverts to empty TXT when cleared (Phase 1 default).
        advertiser.set_udp_port(NonZeroU16::new(7443)).await;
        assert_eq!(
            advertiser.active_records()[0].txt_properties,
            vec![("q".to_owned(), "7443".to_owned())]
        );
        advertiser.set_udp_port(None).await;
        assert!(advertiser.active_records()[0].txt_properties.is_empty());

        advertiser.stop().await;
    }

    #[tokio::test]
    async fn browser_eligibility_watcher_tracks_membership_and_evicts_on_network_and_policy_change()
    {
        let data = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x92; 32]);
        let stored = seed_remote(data.path(), "mini", server_pin);

        let en0 = iface_v4(4, "en0", "192.168.2.10", 24, true);
        let scanner = ScriptedLanScanner::new(vec![en0]);
        let backend = FakeMdnsBackend::new();
        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(client_id)),
            RedeemerTimings::default(),
        )
        .unwrap()
        .with_direct_proxies(shaman_pairing::DirectProxies::given("", "*"));

        let browser = LanBrowser::new(
            redeemer.clone(),
            scanner,
            backend.clone(),
            DirectAddressPolicy::STANDARD,
        );
        browser.start_eligibility_watcher();
        browser.sync().await;
        assert!(browser.active_interfaces().is_empty());

        // Applying a discovery secret wakes the eligibility watcher -> browsing starts!
        let secret = DiscoverySecret::from_bytes([0x3C; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(
                &stored,
                epoch,
                seq,
                &StagedPairingUpdate {
                    direct: DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    discovery_secret: Some(secret.clone()),
                    transport_support: TransportSupport::empty(),
                },
            ),
            DiscoveryApplyOutcome::Applied
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while browser.active_interfaces() != vec![4] {
            assert!(
                tokio::time::Instant::now() < deadline,
                "eligibility watcher must start browsing"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0x7E; 16]),
        )
        .encode();
        let inject_one = || {
            backend.inject_event(
                4,
                BrowseBackendEvent::Resolved {
                    interface_index: 4,
                    instance_name: inst.clone(),
                    srv_target: "ephemeral.local.".to_owned(),
                    tcp_port: 7443,
                    txt_properties: vec![],
                    addresses: vec!["192.168.2.55".parse().unwrap()],
                    ttl: Duration::from_secs(60),
                },
            );
        };

        inject_one();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while redeemer.fresh_lan_candidates_for(&stored).is_empty() {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Network change evicts cached candidates and restarts browse with fresh generation!
        browser.on_network_change().await;
        assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());
        assert_eq!(browser.active_interfaces(), vec![4]);

        // Re-admit under new generation, then policy change evicts immediately!
        inject_one();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while redeemer.fresh_lan_candidates_for(&stored).is_empty() {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        browser.on_policy_change().await;
        assert!(redeemer.fresh_lan_candidates_for(&stored).is_empty());

        // Disabling policy via Redeemer wakes the eligibility watcher -> stops browsing!
        redeemer.set_lan_discovery_policy_enabled(false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !browser.active_interfaces().is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "disabling policy must stop active browsing"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        browser.stop().await;
        redeemer.shutdown().await;
    }
}
