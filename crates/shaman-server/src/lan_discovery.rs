//! Desktop per-interface mDNS/DNS-SD adapter, LAN advertiser, and independent
//! LAN browser for macOS, Windows, and Linux (including headless Linux without
//! Avahi/D-Bus) (Spec #1168, ADR-0120, #1174, #1177).
//!
//! Architecture:
//! - [`MdnsBackend`] separates the per-interface mDNS transport seam so
//!   ordinary tests run deterministically on [`FakeMdnsBackend`] while
//!   production desktop builds run pure-Rust [`MdnsSdBackend`] (one
//!   interface-isolated `mdns_sd::ServiceDaemon` per active interface index,
//!   refcounted and shut down automatically as interfaces go idle, coexisting
//!   with system responders via `SO_REUSEADDR`/`SO_REUSEPORT`, requiring no
//!   Avahi or D-Bus on headless Linux, and never blocking Tokio worker threads).
//! - [`LanAdvertiser`] advertises one `_shaman._tcp.local.` service per
//!   eligible up interface ONLY while discovery is enabled, the actual TCP
//!   listener is open, at least one peer is enrolled, and
//!   [`ServingDiscoveryPublication::Ready`] stands. Fails closed (withdrawing
//!   existing announcements with best-effort goodbyes) whenever eligibility
//!   fails, the listener/secret changes, or interface scanning fails. Each
//!   interface gets its own independent rotating 53-byte `<nonce>-<tag>`
//!   instance and `<nonce>.local.` ephemeral SRV target, carries ONLY that
//!   interface's eligible normalized IP(s) and actual TCP port (empty TXT in
//!   Phase 1 — no `q`, no hostnames, machine names, fingerprints, peer counts,
//!   or secrets), rotates every injectable 30 min and on network/interface
//!   change, wake, listener restart, or rekey, and sends best-effort goodbyes.
//! - [`LanBrowser`] browses `_shaman._tcp.local.` per eligible interface
//!   completely independently of local serving (including when serving is off
//!   and when a paired remote's last `PairingUpdate` reported `Closed`), feeds
//!   matched on-link non-proxied interface-confined candidates into the shared
//!   memory-only [`shaman_pairing::LanDiscoveryCache`] via [`Redeemer`],
//!   triggers coalesced active-relay upgrades or bounded suspended-listener
//!   recovery probes sharing one 4-attempt direct budget per remote, and evicts
//!   immediately on wake, expiry, network/interface/policy change, goodbye, or
//!   membership change.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    net::{IpAddr, Ipv4Addr},
    num::NonZeroU16,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::Duration,
};

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use mdns_sd::{IfKind, MDNS_PORT, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL, DirectAddressPolicy, DiscoveryInterface,
    DiscoveryInterfaceMetadata, GatewayLinkLayerEvidence, IdentifiedNetworkEvidence,
    InterfaceCorrelationEvidence, IpPrefix, ObservedLanService, Redeemer,
    discovery::{DISCOVERY_SERVICE_TYPE, DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
    format_discovery_txt_records, parse_discovery_txt_quic_port,
};
use shaman_protocol::LocalDiscoveryInterfaceKind;
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc},
    task::JoinHandle,
};

use crate::serving::{
    OpenUdpListener, direct_addresses::OpenTcpListener,
    discovery_secret::ServingDiscoveryPublication,
};

/// Default periodic rotation interval for per-interface LAN discovery instance
/// and ephemeral SRV target names (Spec #1168, ADR-0120: 30 minutes;
/// injectable in tests).
pub(crate) const DEFAULT_DISCOVERY_ROTATION_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Upper bound on concurrently active per-interface mDNS daemons on one host.
pub(crate) const MAX_DISCOVERY_INTERFACES: usize = 16;

/// Default bounded best-effort async wait for an mDNS goodbye (`TTL = 0`) or
/// daemon shutdown confirmation (injectable via
/// [`MdnsSdBackend::with_goodbye_timeout`]).
pub(crate) const DEFAULT_GOODBYE_TIMEOUT: Duration = Duration::from_millis(200);

/// Validity window for passively collected per-interface correlation evidence
/// (gateway IP + link-layer MAC or OS identified network; `#1287`).
pub(crate) const DEFAULT_CORRELATION_EVIDENCE_TTL: Duration = Duration::from_secs(60);

/// Passively collected gateway IP and link-layer (MAC) evidence on one host
/// interface (`#1287`, `#1273`). Strictly memory-only.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PassiveGatewaySample {
    pub(crate) gateway_ip: IpAddr,
    pub(crate) gateway_mac: [u8; 6],
    pub(crate) ambiguous: bool,
}

/// Injectable 16-byte random nonce generator for deterministic advertiser
/// tests.
pub(crate) type NonceGenerator = Arc<dyn Fn() -> Result<DiscoveryNonce> + Send + Sync>;

fn default_nonce_generator() -> NonceGenerator {
    Arc::new(|| DiscoveryNonce::generate().context("generate discovery announcement nonce"))
}

/// Snapshot of one host network interface including its OS index, name,
/// operational state, assigned IPs, on-link subnet prefixes, passively
/// available human-readable metadata (`#1286`), and passive correlation
/// evidence (`#1287`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HostLanInterface {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) is_up: bool,
    pub(crate) is_loopback: bool,
    pub(crate) addresses: Vec<IpAddr>,
    pub(crate) on_link_prefixes: Vec<IpPrefix>,
    /// Passively available human-readable interface description, if any.
    pub(crate) description: Option<String>,
    /// Already available Wi-Fi network name (SSID) if passively known without
    /// prompting for OS permission.
    pub(crate) wifi_name: Option<String>,
    /// Passively classified physical/virtual kind of this interface (`#1287`).
    pub(crate) kind: LocalDiscoveryInterfaceKind,
    /// Passively read gateway IP + link-layer MAC on this interface, if any.
    pub(crate) gateway_evidence: Option<PassiveGatewaySample>,
    /// Opaque OS identified-network ID covering this adapter, if passively
    /// known without prompting or spawning subprocesses.
    pub(crate) identified_network_id: Option<String>,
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
    let passive_routes = passive_os_default_routes();
    let passive_neighbors = passive_os_reachable_neighbors();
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
            .or_insert_with(|| {
                let meta = passive_os_interface_metadata(&iface.name);
                let kind = passive_os_interface_kind(&iface.name);
                let gateway_evidence = combine_linux_gateway_evidence_for_iface(
                    &passive_routes,
                    &passive_neighbors,
                    &iface.name,
                    index,
                );
                HostLanInterface {
                    index,
                    name: iface.name.clone(),
                    is_up,
                    is_loopback,
                    addresses: Vec::new(),
                    on_link_prefixes: Vec::new(),
                    description: meta.description,
                    wifi_name: meta.wifi_name,
                    kind,
                    gateway_evidence,
                    identified_network_id: None,
                }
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

/// Passively classifies an OS interface as physical Ethernet, physical Wi-Fi,
/// WSL, bridge, tunnel, virtual, or unknown without prompting or spawning
/// subprocesses (`#1287`, `#1273`).
fn passive_os_interface_kind(name: &str) -> LocalDiscoveryInterfaceKind {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return LocalDiscoveryInterfaceKind::Unknown;
    }

    #[cfg(target_os = "linux")]
    {
        let is_wsl = std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|rel| {
            let lower = rel.to_ascii_lowercase();
            lower.contains("microsoft") || lower.contains("wsl")
        });
        if is_wsl {
            return LocalDiscoveryInterfaceKind::Wsl;
        }
        let base = std::path::Path::new("/sys/class/net").join(trimmed);
        if base.join("bridge").exists() {
            return LocalDiscoveryInterfaceKind::Bridge;
        }
        if base.join("tun_flags").exists()
            || std::fs::read_to_string(base.join("type")).is_ok_and(|t| t.trim() == "65534")
        {
            return LocalDiscoveryInterfaceKind::Tunnel;
        }
        let has_device = base.join("device").exists();
        let is_wireless = base.join("wireless").exists()
            || std::fs::read_to_string(base.join("uevent"))
                .is_ok_and(|u| u.lines().any(|line| line == "DEVTYPE=wlan"));
        if is_wireless {
            return if has_device {
                LocalDiscoveryInterfaceKind::PhysicalWifi
            } else {
                LocalDiscoveryInterfaceKind::Virtual
            };
        }
        if has_device && std::fs::read_to_string(base.join("type")).is_ok_and(|t| t.trim() == "1") {
            return LocalDiscoveryInterfaceKind::PhysicalEthernet;
        }
        if base.exists() {
            return LocalDiscoveryInterfaceKind::Virtual;
        }
        LocalDiscoveryInterfaceKind::Unknown
    }

    #[cfg(not(target_os = "linux"))]
    {
        // On Windows and macOS, leave classification conservative until
        // installed-hardware corroboration is recorded per platform (#1287).
        let _ = trimmed;
        LocalDiscoveryInterfaceKind::Unknown
    }
}

type LinuxRouteTable = HashMap<String, (Option<Ipv4Addr>, bool)>;
type LinuxNeighTable = HashMap<(u32, Ipv4Addr), (Option<[u8; 6]>, bool)>;

/// Passively reads default IPv4 routes per interface on Linux from
/// `/proc/net/route` without spawning subprocesses, opening network sockets,
/// or prompting (`#1287`, `#1273`).
fn passive_os_default_routes() -> LinuxRouteTable {
    #[cfg(target_os = "linux")]
    {
        let Ok(route_text) = std::fs::read_to_string("/proc/net/route") else {
            return HashMap::new();
        };
        parse_linux_proc_net_route(&route_text)
    }

    #[cfg(not(target_os = "linux"))]
    {
        HashMap::new()
    }
}

/// Passively reads freshly confirmed (`NUD_REACHABLE`) IPv4 neighbor entries on
/// Linux via `rtnetlink` (`RTM_GETNEIGH`) without spawning subprocesses,
/// sending network probes, or prompting (`#1287`, `#1273`). `STALE`, `DELAY`,
/// `PROBE`, `INCOMPLETE`, and `FAILED` entries are intentionally rejected so
/// stale kernel ARP caches are never mislabeled as fresh corroboration.
fn passive_os_reachable_neighbors() -> LinuxNeighTable {
    #[cfg(target_os = "linux")]
    {
        query_linux_rtnetlink_ipv4_neighbors().unwrap_or_default()
    }

    #[cfg(not(target_os = "linux"))]
    {
        HashMap::new()
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn query_linux_rtnetlink_ipv4_neighbors() -> std::io::Result<LinuxNeighTable> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const RTM_GETNEIGH: u16 = 30;
    const NLM_F_REQUEST: u16 = 0x0001;
    const NLM_F_DUMP: u16 = 0x0300;
    const NLMSG_DONE: u16 = 3;
    const NLMSG_ERROR: u16 = 2;

    // SAFETY: standard Linux AF_NETLINK/NETLINK_ROUTE socket creation with
    // CLOEXEC; fd is immediately wrapped in OwnedFd for RAII cleanup.
    let raw_fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        )
    };
    if raw_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

    // Bound recv wait so a passive snapshot can never hang.
    let tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 200_000,
    };
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const tv).cast::<libc::c_void>(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }

    // Request: nlmsghdr (16 bytes) + ndmsg (12 bytes) = 28 bytes.
    let mut req = [0u8; 28];
    req[0..4].copy_from_slice(&28u32.to_ne_bytes()); // nlmsg_len
    req[4..6].copy_from_slice(&RTM_GETNEIGH.to_ne_bytes()); // nlmsg_type
    req[6..8].copy_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes()); // nlmsg_flags
    req[8..12].copy_from_slice(&1u32.to_ne_bytes()); // nlmsg_seq
    req[16] = libc::AF_INET as u8; // ndm_family

    let sent = unsafe {
        libc::send(
            fd.as_raw_fd(),
            req.as_ptr().cast::<libc::c_void>(),
            req.len(),
            0,
        )
    };
    if sent < 0 {
        return Err(std::io::Error::last_os_error());
    }

    let mut out = HashMap::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = unsafe {
            libc::recv(
                fd.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                0,
            )
        };
        if n <= 0 {
            break;
        }
        let slice = &buf[..n as usize];
        let done = parse_linux_rtnetlink_neigh_messages(slice, &mut out);
        if done
            || slice.len() >= 16 && {
                let msg_type = u16::from_ne_bytes([slice[4], slice[5]]);
                msg_type == NLMSG_DONE || msg_type == NLMSG_ERROR
            }
        {
            break;
        }
    }
    Ok(out)
}

/// Pure combiner matching one interface's `/proc/net/route` default gateway
/// against freshly confirmed (`NUD_REACHABLE`) `rtnetlink` neighbor entries
/// (`#1287`).
fn combine_linux_gateway_evidence_for_iface(
    routes: &LinuxRouteTable,
    neighbors: &LinuxNeighTable,
    iface_name: &str,
    ifindex: u32,
) -> Option<PassiveGatewaySample> {
    let (gw_opt, route_ambiguous) = routes.get(iface_name)?;
    if *route_ambiguous {
        return Some(PassiveGatewaySample {
            gateway_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            gateway_mac: [0; 6],
            ambiguous: true,
        });
    }
    let gw_ip = (*gw_opt)?;
    let (mac_opt, neigh_ambiguous) = neighbors.get(&(ifindex, gw_ip))?;
    if *neigh_ambiguous {
        return Some(PassiveGatewaySample {
            gateway_ip: IpAddr::V4(gw_ip),
            gateway_mac: [0; 6],
            ambiguous: true,
        });
    }
    let mac = (*mac_opt)?;
    Some(PassiveGatewaySample {
        gateway_ip: IpAddr::V4(gw_ip),
        gateway_mac: mac,
        ambiguous: false,
    })
}

/// Pure parser for Linux `rtnetlink` `RTM_NEWNEIGH` dump messages (compiled on
/// all platforms for deterministic unit testing; `#1287`).
///
/// Accepts ONLY `NUD_REACHABLE` (`0x02`) IPv4 neighbor entries with valid
/// unicast 6-byte link-layer addresses (`NDA_LLADDR`), rejecting `NUD_STALE`,
/// `NUD_DELAY`, `NUD_PROBE`, `NUD_FAILED`, and `NUD_INCOMPLETE` so stale ARP
/// cache entries are never treated as fresh corroboration. Returns `true` if
/// `NLMSG_DONE` or `NLMSG_ERROR` was encountered.
#[cfg(any(target_os = "linux", test))]
fn parse_linux_rtnetlink_neigh_messages(buf: &[u8], out: &mut LinuxNeighTable) -> bool {
    const NLMSG_ERROR: u16 = 2;
    const NLMSG_DONE: u16 = 3;
    const RTM_NEWNEIGH: u16 = 28;
    const AF_INET_U8: u8 = 2;
    const NUD_REACHABLE: u16 = 0x02;
    const NDA_DST: u16 = 1;
    const NDA_LLADDR: u16 = 2;

    let mut offset = 0usize;
    while offset + 16 <= buf.len() {
        let msg_len = u32::from_ne_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        if msg_len < 16 || offset + msg_len > buf.len() {
            break;
        }
        let msg_type = u16::from_ne_bytes([buf[offset + 4], buf[offset + 5]]);
        if msg_type == NLMSG_DONE || msg_type == NLMSG_ERROR {
            return true;
        }
        if msg_type == RTM_NEWNEIGH && msg_len >= 28 {
            let ndm = &buf[offset + 16..offset + msg_len];
            let family = ndm[0];
            let ifindex = i32::from_ne_bytes([ndm[4], ndm[5], ndm[6], ndm[7]]);
            let state = u16::from_ne_bytes([ndm[8], ndm[9]]);
            if family == AF_INET_U8 && ifindex > 0 && (state & NUD_REACHABLE) != 0 {
                let mut dst: Option<Ipv4Addr> = None;
                let mut lladdr: Option<[u8; 6]> = None;
                let mut attr_off = 12usize;
                while attr_off + 4 <= ndm.len() {
                    let rta_len = u16::from_ne_bytes([ndm[attr_off], ndm[attr_off + 1]]) as usize;
                    let rta_type =
                        u16::from_ne_bytes([ndm[attr_off + 2], ndm[attr_off + 3]]) & 0x3fff;
                    if rta_len < 4 || attr_off + rta_len > ndm.len() {
                        break;
                    }
                    let payload = &ndm[attr_off + 4..attr_off + rta_len];
                    match rta_type {
                        NDA_DST if payload.len() == 4 => {
                            dst = Some(Ipv4Addr::new(
                                payload[0], payload[1], payload[2], payload[3],
                            ));
                        }
                        NDA_LLADDR if payload.len() == 6 => {
                            let mac = [
                                payload[0], payload[1], payload[2], payload[3], payload[4],
                                payload[5],
                            ];
                            if GatewayLinkLayerEvidence::is_valid_unicast_mac(mac) {
                                lladdr = Some(mac);
                            }
                        }
                        _ => {}
                    }
                    let aligned = (rta_len + 3) & !3;
                    if aligned == 0 {
                        break;
                    }
                    attr_off = attr_off.saturating_add(aligned);
                }
                if let (Some(ip), Some(mac)) = (dst, lladdr) {
                    out.entry((ifindex as u32, ip))
                        .and_modify(|(existing, ambiguous)| match *existing {
                            Some(prev) if prev != mac => *ambiguous = true,
                            None => *existing = Some(mac),
                            _ => {}
                        })
                        .or_insert((Some(mac), false));
                }
            }
        }
        let aligned = (msg_len + 3) & !3;
        if aligned == 0 {
            break;
        }
        offset = offset.saturating_add(aligned);
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_net_route(text: &str) -> LinuxRouteTable {
    const RTF_UP: u32 = 0x0001;
    const RTF_GATEWAY: u32 = 0x0002;
    let mut out: LinuxRouteTable = HashMap::new();
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let (Some(iface), Some(dest), Some(gw_hex), Some(flags_hex)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if dest != "00000000" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if (flags & (RTF_UP | RTF_GATEWAY)) != (RTF_UP | RTF_GATEWAY) {
            continue;
        }
        let Ok(raw_gw) = u32::from_str_radix(gw_hex, 16) else {
            continue;
        };
        let gw_ip = Ipv4Addr::from(raw_gw.to_ne_bytes());
        if gw_ip.is_unspecified() {
            continue;
        }
        out.entry(iface.to_owned())
            .and_modify(|(existing, ambiguous)| match *existing {
                Some(prev) if prev != gw_ip => *ambiguous = true,
                None => *existing = Some(gw_ip),
                _ => {}
            })
            .or_insert((Some(gw_ip), false));
    }
    out
}

/// Passively reads human-readable interface metadata from OS state already
/// available to this process without prompting for OS permission or spawning
/// subprocesses (`#1286`, `#1247`).
fn passive_os_interface_metadata(name: &str) -> DiscoveryInterfaceMetadata {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return DiscoveryInterfaceMetadata::default();
    }

    #[cfg(target_os = "linux")]
    {
        let base = std::path::Path::new("/sys/class/net").join(trimmed);
        if let Ok(alias) = std::fs::read_to_string(base.join("ifalias")) {
            let alias = alias.trim();
            if !alias.is_empty() {
                return DiscoveryInterfaceMetadata {
                    description: Some(alias.to_owned()),
                    wifi_name: None,
                };
            }
        }
        let is_wireless = base.join("wireless").exists()
            || std::fs::read_to_string(base.join("uevent"))
                .is_ok_and(|u| u.lines().any(|line| line == "DEVTYPE=wlan"));
        if is_wireless {
            return DiscoveryInterfaceMetadata {
                description: Some("Wi-Fi".to_owned()),
                wifi_name: None,
            };
        }
        let is_physical_ethernet = base.join("device").exists()
            && std::fs::read_to_string(base.join("type")).is_ok_and(|t| t.trim() == "1");
        if is_physical_ethernet {
            return DiscoveryInterfaceMetadata {
                description: Some("Ethernet".to_owned()),
                wifi_name: None,
            };
        }
        DiscoveryInterfaceMetadata::default()
    }

    #[cfg(target_os = "windows")]
    {
        // `if_addrs` on Windows returns the OS adapter friendly name (e.g.
        // "Ethernet", "Wi-Fi"), already available without permission prompts.
        DiscoveryInterfaceMetadata {
            description: Some(trimmed.to_owned()),
            wifi_name: None,
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        // On macOS, querying Wi-Fi SSID via CoreWLAN triggers a Location
        // Services permission prompt; leave both None so the UI falls back
        // passively to the OS interface name (e.g. `en0`) or `Local network 1`.
        DiscoveryInterfaceMetadata::default()
    }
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
/// [`FakeMdnsBackend`]. Goodbye and teardown methods are async so callers
/// never block Tokio worker threads.
pub(crate) trait MdnsBackend: Send + Sync + 'static {
    fn register_interface(&self, record: &AdvertisedLanRecord) -> Result<()>;

    fn unregister_interface(
        &self,
        interface_index: u32,
        fullname: String,
    ) -> BoxFuture<'static, Result<()>>;

    fn start_browse_interface(
        &self,
        interface: &DiscoveryInterface,
        service_type: &str,
    ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>>;

    fn stop_browse_interface(
        &self,
        interface_index: u32,
        service_type: String,
    ) -> BoxFuture<'static, ()>;

    /// Non-blocking fire-and-forget teardown used only from synchronous `Drop`
    /// paths when callers did not invoke `stop().await`.
    fn unregister_interface_nowait(&self, interface_index: u32, fullname: &str);

    /// Non-blocking fire-and-forget browse stop used only from synchronous
    /// `Drop` paths.
    fn stop_browse_interface_nowait(&self, interface_index: u32, service_type: &str);
}

// ---------------------------------------------------------------------------
// Production pure-Rust per-interface `mdns-sd` adapter
// ---------------------------------------------------------------------------

struct InterfaceDaemonEntry {
    daemon: ServiceDaemon,
    registered_fullnames: HashSet<String>,
    browse_tasks: HashMap<String, JoinHandle<()>>,
    /// Active startup reservations held between opening/fetching a daemon and
    /// recording its registration or browse task under the mutex. Prevents a
    /// concurrent idle release on a shared backend from shutting down a daemon
    /// mid-startup.
    in_flight_starts: usize,
}

impl InterfaceDaemonEntry {
    fn is_idle(&self) -> bool {
        self.registered_fullnames.is_empty()
            && self.browse_tasks.is_empty()
            && self.in_flight_starts == 0
    }
}

/// Removes and returns the daemon for `interface_index` iff its combined
/// registrations, active browse tasks, and startup reservations are all zero.
fn take_idle_daemon(
    map: &mut HashMap<u32, InterfaceDaemonEntry>,
    interface_index: u32,
) -> Option<ServiceDaemon> {
    if map
        .get(&interface_index)
        .is_some_and(InterfaceDaemonEntry::is_idle)
    {
        map.remove(&interface_index).map(|entry| entry.daemon)
    } else {
        None
    }
}

/// RAII reservation holding `in_flight_starts` for one interface daemon across
/// `register_interface` / `start_browse_interface` setup outside the mutex.
/// Committing records the role entry and decrements `in_flight_starts`
/// atomically under the same lock; dropping without committing releases the
/// reservation and shuts down the daemon if it became idle.
struct InterfaceDaemonReservation<'a> {
    daemons: &'a StdMutex<HashMap<u32, InterfaceDaemonEntry>>,
    interface_index: u32,
    daemon: ServiceDaemon,
    committed: bool,
}

impl<'a> InterfaceDaemonReservation<'a> {
    fn daemon(&self) -> &ServiceDaemon {
        &self.daemon
    }

    fn commit(mut self, apply: impl FnOnce(&mut InterfaceDaemonEntry)) {
        self.committed = true;
        let idle = {
            let mut map = self
                .daemons
                .lock()
                .expect("mdns-sd daemon map lock is not poisoned");
            if let Some(entry) = map.get_mut(&self.interface_index) {
                apply(entry);
                entry.in_flight_starts = entry.in_flight_starts.saturating_sub(1);
            }
            take_idle_daemon(&mut map, self.interface_index)
        };
        if let Some(idle) = idle {
            let _ = idle.shutdown();
        }
    }
}

impl Drop for InterfaceDaemonReservation<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let idle = {
            let mut map = self
                .daemons
                .lock()
                .expect("mdns-sd daemon map lock is not poisoned");
            if let Some(entry) = map.get_mut(&self.interface_index) {
                entry.in_flight_starts = entry.in_flight_starts.saturating_sub(1);
            }
            take_idle_daemon(&mut map, self.interface_index)
        };
        if let Some(idle) = idle {
            let _ = idle.shutdown();
        }
    }
}

/// Pure-Rust per-interface `mdns-sd` adapter for macOS, Windows, and Linux
/// (including headless Linux with no Avahi or D-Bus) (ADR-0120, #1174).
///
/// Isolates records, DNS cache, and outgoing multicast queries strictly per OS
/// interface index by running one interface-pinned [`ServiceDaemon`] per active
/// interface (`disable_interface(IfKind::All)` followed by
/// `enable_interface([IndexV4(idx), IndexV6(idx)])`).
///
/// Tracks active registrations and browses per interface index and
/// automatically shuts down and releases any daemon whose refcount drops to
/// zero so VPN/interface churn cannot leak daemons or exhaust
/// [`MAX_DISCOVERY_INTERFACES`].
pub(crate) struct MdnsSdBackend {
    port: u16,
    goodbye_timeout: Duration,
    daemons: Arc<StdMutex<HashMap<u32, InterfaceDaemonEntry>>>,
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
            goodbye_timeout: DEFAULT_GOODBYE_TIMEOUT,
            daemons: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Overrides the bounded async wait used for best-effort goodbye and
    /// daemon shutdown confirmations (injectable in tests).
    #[cfg(test)]
    pub(crate) fn with_goodbye_timeout(mut self, timeout: Duration) -> Self {
        self.goodbye_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Number of currently live per-interface `ServiceDaemon` instances.
    #[cfg(test)]
    pub(crate) fn active_daemon_count(&self) -> usize {
        self.daemons
            .lock()
            .expect("mdns-sd daemon map lock is not poisoned")
            .len()
    }

    fn reserve_or_open_daemon(
        &self,
        interface_index: u32,
    ) -> Result<InterfaceDaemonReservation<'_>> {
        let mut map = self
            .daemons
            .lock()
            .expect("mdns-sd daemon map lock is not poisoned");
        if let Some(entry) = map.get_mut(&interface_index) {
            entry.in_flight_starts += 1;
            return Ok(InterfaceDaemonReservation {
                daemons: &self.daemons,
                interface_index,
                daemon: entry.daemon.clone(),
                committed: false,
            });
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
        if let Err(err) = daemon
            .disable_interface(IfKind::All)
            .context("disable all interfaces before per-interface pinning")
        {
            let _ = daemon.shutdown();
            return Err(err);
        }
        if let Err(err) = daemon
            .enable_interface(vec![
                IfKind::IndexV4(interface_index),
                IfKind::IndexV6(interface_index),
            ])
            .with_context(|| format!("enable mdns-sd on interface index {interface_index}"))
        {
            let _ = daemon.shutdown();
            return Err(err);
        }
        let cloned = daemon.clone();
        map.insert(
            interface_index,
            InterfaceDaemonEntry {
                daemon,
                registered_fullnames: HashSet::new(),
                browse_tasks: HashMap::new(),
                in_flight_starts: 1,
            },
        );
        Ok(InterfaceDaemonReservation {
            daemons: &self.daemons,
            interface_index,
            daemon: cloned,
            committed: false,
        })
    }
}

impl MdnsBackend for MdnsSdBackend {
    fn register_interface(&self, record: &AdvertisedLanRecord) -> Result<()> {
        let reservation = self.reserve_or_open_daemon(record.interface_index)?;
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
        reservation.daemon().register(info).with_context(|| {
            format!(
                "register {} on interface {}",
                record.fullname, record.interface_index
            )
        })?;
        reservation.commit(|entry| {
            entry.registered_fullnames.insert(record.fullname.clone());
        });
        Ok(())
    }

    fn unregister_interface(
        &self,
        interface_index: u32,
        fullname: String,
    ) -> BoxFuture<'static, Result<()>> {
        let daemons = Arc::clone(&self.daemons);
        let timeout = self.goodbye_timeout;
        Box::pin(async move {
            let daemon = {
                let map = daemons
                    .lock()
                    .expect("mdns-sd daemon map lock is not poisoned");
                map.get(&interface_index).map(|entry| entry.daemon.clone())
            };
            let Some(daemon) = daemon else {
                return Ok(());
            };
            if let Ok(rx) = daemon.unregister(&fullname) {
                // Async best-effort wait for RFC 6762 goodbye flush: NEVER
                // blocks a Tokio worker thread.
                let _ = tokio::time::timeout(timeout, rx.recv_async()).await;
            }
            let idle_daemon = {
                let mut map = daemons
                    .lock()
                    .expect("mdns-sd daemon map lock is not poisoned");
                if let Some(entry) = map.get_mut(&interface_index) {
                    entry.registered_fullnames.remove(&fullname);
                }
                take_idle_daemon(&mut map, interface_index)
            };
            if let Some(idle) = idle_daemon
                && let Ok(rx) = idle.shutdown()
            {
                let _ = tokio::time::timeout(timeout, rx.recv_async()).await;
            }
            Ok(())
        })
    }

    fn start_browse_interface(
        &self,
        interface: &DiscoveryInterface,
        service_type: &str,
    ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>> {
        let reservation = self.reserve_or_open_daemon(interface.index)?;
        let mdns_rx = reservation
            .daemon()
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
                        // Freshness contract: `mdns-sd` tracks RFC 6762 TTLs
                        // and refreshes live records internally without
                        // re-emitting `ServiceResolved`, emitting
                        // `ServiceRemoved` on genuine DNS expiry or goodbye.
                        // Stamp `DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL` (35 min,
                        // covering Shaman's 30 min rotation interval) so live
                        // records do not vanish at 120 s while still bounding
                        // maximum lifetime if removal is missed.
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

        let service_type_owned = service_type.to_owned();
        reservation.commit(|entry| {
            if let Some(prev) = entry.browse_tasks.insert(service_type_owned, forwarder) {
                prev.abort();
            }
        });
        Ok(rx)
    }

    fn stop_browse_interface(
        &self,
        interface_index: u32,
        service_type: String,
    ) -> BoxFuture<'static, ()> {
        let daemons = Arc::clone(&self.daemons);
        let timeout = self.goodbye_timeout;
        Box::pin(async move {
            let (daemon, idle_daemon) = {
                let mut map = daemons
                    .lock()
                    .expect("mdns-sd daemon map lock is not poisoned");
                let daemon = if let Some(entry) = map.get_mut(&interface_index) {
                    if let Some(task) = entry.browse_tasks.remove(&service_type) {
                        task.abort();
                    }
                    Some(entry.daemon.clone())
                } else {
                    None
                };
                let idle = take_idle_daemon(&mut map, interface_index);
                (daemon, idle)
            };
            if let Some(daemon) = daemon {
                let _ = daemon.stop_browse(&service_type);
            }
            if let Some(idle) = idle_daemon
                && let Ok(rx) = idle.shutdown()
            {
                let _ = tokio::time::timeout(timeout, rx.recv_async()).await;
            }
        })
    }

    fn unregister_interface_nowait(&self, interface_index: u32, fullname: &str) {
        let (daemon, idle) = {
            let mut map = self
                .daemons
                .lock()
                .expect("mdns-sd daemon map lock is not poisoned");
            let daemon = if let Some(entry) = map.get_mut(&interface_index) {
                entry.registered_fullnames.remove(fullname);
                Some(entry.daemon.clone())
            } else {
                None
            };
            let idle = take_idle_daemon(&mut map, interface_index);
            (daemon, idle)
        };
        if let Some(daemon) = daemon {
            let _ = daemon.unregister(fullname);
        }
        if let Some(idle) = idle {
            let _ = idle.shutdown();
        }
    }

    fn stop_browse_interface_nowait(&self, interface_index: u32, service_type: &str) {
        let (daemon, idle) = {
            let mut map = self
                .daemons
                .lock()
                .expect("mdns-sd daemon map lock is not poisoned");
            let daemon = if let Some(entry) = map.get_mut(&interface_index) {
                if let Some(task) = entry.browse_tasks.remove(service_type) {
                    task.abort();
                }
                Some(entry.daemon.clone())
            } else {
                None
            };
            let idle = take_idle_daemon(&mut map, interface_index);
            (daemon, idle)
        };
        if let Some(daemon) = daemon {
            let _ = daemon.stop_browse(service_type);
        }
        if let Some(idle) = idle {
            let _ = idle.shutdown();
        }
    }
}

impl Drop for MdnsSdBackend {
    fn drop(&mut self) {
        // Non-blocking fire-and-forget teardown (`try_send` inside `mdns-sd`):
        // never blocks a Tokio worker thread on synchronous Drop.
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
            let _ = entry.daemon.shutdown();
        }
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

#[derive(Clone, Eq, PartialEq)]
struct ReadyAdvertiseSnapshot {
    listener: OpenTcpListener,
    advertised_udp: Option<OpenUdpListener>,
    listener_epoch: u64,
    tcp_port: NonZeroU16,
    serving_pin: Fingerprint,
    secret_generation: u64,
    secret: DiscoverySecret,
}

struct AdvertiserState {
    discovery_enabled: bool,
    listener: Option<OpenTcpListener>,
    advertised_udp: Option<OpenUdpListener>,
    listener_epoch: u64,
    enrolled_peers: usize,
    publication: ServingDiscoveryPublication,
    active_secret_generation: Option<u64>,
    active_listener_epoch: Option<u64>,
    active: BTreeMap<u32, ActiveInterfaceAd>,
    rotation_task: Option<JoinHandle<()>>,
}

impl AdvertiserState {
    /// Single authoritative publication-eligibility check: returns `Some` iff
    /// discovery is enabled, enrolled peers > 0, the TCP listener is open on a
    /// nonzero port, and the serving discovery secret is `Ready`.
    fn ready_snapshot(&self) -> Option<ReadyAdvertiseSnapshot> {
        if !self.discovery_enabled || self.enrolled_peers == 0 {
            return None;
        }
        let listener = self.listener?;
        let tcp_port = NonZeroU16::new(listener.address.port())?;
        let ServingDiscoveryPublication::Ready {
            serving_pin,
            generation,
            secret,
        } = &self.publication
        else {
            return None;
        };
        Some(ReadyAdvertiseSnapshot {
            listener,
            advertised_udp: self.advertised_udp,
            listener_epoch: self.listener_epoch,
            tcp_port,
            serving_pin: *serving_pin,
            secret_generation: *generation,
            secret: secret.clone(),
        })
    }

    fn matches_snapshot(&self, expected: &ReadyAdvertiseSnapshot) -> bool {
        self.ready_snapshot().as_ref().is_some_and(|current| {
            current.listener == expected.listener
                && current.advertised_udp == expected.advertised_udp
                && current.listener_epoch == expected.listener_epoch
                && current.tcp_port == expected.tcp_port
                && current.serving_pin == expected.serving_pin
                && current.secret_generation == expected.secret_generation
        })
    }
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
/// Fails closed (withdrawing active announcements with best-effort goodbyes)
/// whenever eligibility fails, the listener/secret generation changes, or
/// interface scanning fails. Rotates independent per-interface instance names
/// and ephemeral SRV targets together every `rotation_interval` (default 30
/// min, injectable) and on network/interface change, wake, listener
/// restart/rebind, or secret rekey.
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
                advertised_udp: None,
                listener_epoch: 0,
                enrolled_peers: 0,
                publication: ServingDiscoveryPublication::Suppressed {
                    generation: 0,
                    reason: crate::serving::discovery_secret::SuppressionReason::Uninitialized,
                },
                active_secret_generation: None,
                active_listener_epoch: None,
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

    /// Updates the optional advertised UDP listener (`None` by default until
    /// direct QUIC advertisements are opted in and UDP is open). Changes
    /// advance `listener_epoch` so TXT `q=<port>` refreshes immediately on
    /// covered interfaces.
    pub(crate) async fn set_advertised_udp(&self, udp: Option<OpenUdpListener>) {
        let changed = {
            let mut state = self.lock_state();
            if state.advertised_udp == udp {
                false
            } else {
                state.advertised_udp = udp;
                state.listener_epoch = state.listener_epoch.saturating_add(1);
                true
            }
        };
        if changed {
            self.reconcile(true).await;
        }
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

    /// Rotates every active per-interface announcement (fresh instance name and
    /// ephemeral SRV target per interface) with best-effort goodbyes for old
    /// records.
    #[cfg(test)]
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
    /// best-effort goodbyes, without disturbing any co-resident [`LanBrowser`]
    /// sharing the same [`MdnsBackend`].
    pub(crate) async fn stop(&self) {
        let _guard = self.reconcile_lock.lock().await;
        let to_withdraw = {
            let mut state = self.lock_state();
            if let Some(task) = state.rotation_task.take() {
                task.abort();
            }
            drain_active_for_goodbye(&mut state)
        };
        self.send_goodbyes(to_withdraw).await;
    }

    /// Snapshot of currently active advertised records (for status and test
    /// inspection).
    #[cfg(test)]
    pub(crate) fn active_records(&self) -> Vec<AdvertisedLanRecord> {
        self.lock_state()
            .active
            .values()
            .map(|ad| ad.record.clone())
            .collect()
    }

    /// Reconciles active per-interface advertisements against current state
    /// and host interfaces. Fails closed (withdrawing active announcements
    /// with best-effort goodbyes) whenever eligibility fails, the
    /// listener/secret changes, or interface scanning fails.
    pub(crate) async fn reconcile(&self, force_rotate: bool) {
        let _guard = self.reconcile_lock.lock().await;

        let (snapshot, pre_scan_goodbyes) = {
            let mut state = self.lock_state();
            match state.ready_snapshot() {
                None => {
                    let goodbyes = drain_active_for_goodbye(&mut state);
                    (None, goodbyes)
                }
                Some(snap) => {
                    // Withdraw stale secret or stale listener port IMMEDIATELY
                    // before scanning so a slow or failing scan can never keep
                    // an old secret or old port advertised!
                    let generation_changed = !state.active.is_empty()
                        && (state.active_secret_generation != Some(snap.secret_generation)
                            || state.active_listener_epoch != Some(snap.listener_epoch));
                    let goodbyes = if generation_changed {
                        drain_active_for_goodbye(&mut state)
                    } else {
                        Vec::new()
                    };
                    (Some(snap), goodbyes)
                }
            }
        };

        if !pre_scan_goodbyes.is_empty() {
            self.send_goodbyes(pre_scan_goodbyes).await;
        }
        let Some(snap) = snapshot else {
            return;
        };

        let scanned = match self.scanner.scan().await {
            Ok(interfaces) => interfaces,
            Err(err) => {
                tracing::warn!(
                    "LAN discovery interface scan failed; failing closed and withdrawing active announcements: {err}"
                );
                let to_withdraw = {
                    let mut state = self.lock_state();
                    drain_active_for_goodbye(&mut state)
                };
                self.send_goodbyes(to_withdraw).await;
                return;
            }
        };
        let eligible = select_advertisable_interfaces(&scanned, snap.listener, self.policy);

        // Re-check publication fence after async interface scan so an
        // intervening removal/rekey/disable/close cannot publish stale material!
        if !self.lock_state().matches_snapshot(&snap) {
            let to_withdraw = {
                let mut state = self.lock_state();
                if state.ready_snapshot().is_none() {
                    drain_active_for_goodbye(&mut state)
                } else {
                    Vec::new()
                }
            };
            self.send_goodbyes(to_withdraw).await;
            return;
        }

        let eligible_by_idx: BTreeMap<u32, EligibleAdvertiseInterface> = eligible
            .into_iter()
            .map(|iface| (iface.index, iface))
            .collect();

        let (goodbyes, to_register): (Vec<(u32, String)>, Vec<EligibleAdvertiseInterface>) = {
            let mut state = self.lock_state();
            let global_rotate = force_rotate
                || state.active_secret_generation != Some(snap.secret_generation)
                || state.active_listener_epoch != Some(snap.listener_epoch);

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

            state.active_secret_generation = Some(snap.secret_generation);
            state.active_listener_epoch = Some(snap.listener_epoch);
            (goodbyes, to_register)
        };

        // Send best-effort goodbyes for withdrawn/rotated records BEFORE
        // registering replacements.
        self.send_goodbyes(goodbyes).await;

        for iface in to_register {
            let udp_port = snap
                .advertised_udp
                .filter(|open_udp| {
                    !iface.addresses.is_empty()
                        && iface
                            .addresses
                            .iter()
                            .all(|ip| open_udp.covers_address(*ip))
                })
                .and_then(OpenUdpListener::port);
            let Ok(record) = build_interface_record(
                &iface,
                &snap.secret,
                &snap.serving_pin,
                snap.tcp_port,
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
            let still_allowed = {
                let mut state = self.lock_state();
                if state.matches_snapshot(&snap) {
                    state.active.insert(
                        iface.index,
                        ActiveInterfaceAd {
                            interface: iface,
                            record: record.clone(),
                        },
                    );
                    true
                } else {
                    false
                }
            };
            if !still_allowed {
                let _ = self
                    .backend
                    .unregister_interface(record.interface_index, record.fullname)
                    .await;
            }
        }
    }

    async fn send_goodbyes(&self, goodbyes: Vec<(u32, String)>) {
        for (iface_idx, fullname) in goodbyes {
            if let Err(err) = self.backend.unregister_interface(iface_idx, fullname).await {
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
            self.backend
                .unregister_interface_nowait(iface_idx, &fullname);
        }
    }
}

fn drain_active_for_goodbye(state: &mut AdvertiserState) -> Vec<(u32, String)> {
    state.active_secret_generation = None;
    state.active_listener_epoch = None;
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
    /// remote eligibility, discovery policy, and current up host interfaces,
    /// populating passive interface metadata and preserving unaffected
    /// surviving interfaces (`#1286`).
    pub(crate) async fn sync(&self) {
        let _guard = self.sync_lock.lock().await;

        if !self.redeemer.lan_discovery_cache().is_policy_enabled()
            || !self.redeemer.has_discovery_eligible_remotes()
        {
            self.stop_all_browses().await;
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
        let metadata_by_idx: HashMap<u32, DiscoveryInterfaceMetadata> = scanned
            .iter()
            .filter(|iface| iface.index != 0)
            .map(|iface| {
                (
                    iface.index,
                    DiscoveryInterfaceMetadata {
                        description: iface.description.clone(),
                        wifi_name: iface.wifi_name.clone(),
                    },
                )
            })
            .collect();
        let now = tokio::time::Instant::now();
        let evidence_expires = now + DEFAULT_CORRELATION_EVIDENCE_TTL;
        let correlation_by_idx: HashMap<u32, InterfaceCorrelationEvidence> = scanned
            .iter()
            .filter(|iface| iface.index != 0)
            .map(|iface| {
                (
                    iface.index,
                    build_interface_correlation_evidence(iface, now, evidence_expires),
                )
            })
            .collect();
        let eligible = select_browsable_interfaces(&scanned, self.policy);

        // Re-check eligibility, policy, and browse_generation after async scan.
        if !self.redeemer.lan_discovery_cache().is_policy_enabled()
            || !self.redeemer.has_discovery_eligible_remotes()
            || self.redeemer.lan_discovery_cache().browse_generation() != browse_generation
        {
            self.stop_all_browses().await;
            return;
        }

        let eligible_by_idx: BTreeMap<u32, DiscoveryInterface> = eligible
            .into_iter()
            .map(|iface| (iface.index, iface))
            .collect();
        let eligible_count = eligible_by_idx.len();

        let (kept_indices, removed, to_start): (Vec<u32>, Vec<u32>, Vec<DiscoveryInterface>) = {
            let mut state = self.lock_state();
            let mut kept_indices = Vec::new();
            let mut removed = Vec::new();
            let existing: Vec<u32> = state.active.keys().copied().collect();
            for idx in existing {
                let keep = eligible_by_idx.get(&idx).is_some_and(|next| {
                    let cur = &state.active[&idx];
                    cur.browse_generation == browse_generation && cur.interface == *next
                });
                if keep {
                    kept_indices.push(idx);
                } else if let Some(old) = state.active.remove(&idx) {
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
            (kept_indices, removed, to_start)
        };

        for idx in kept_indices {
            if let Some(meta) = metadata_by_idx.get(&idx).cloned() {
                self.redeemer
                    .lan_discovery_cache()
                    .set_interface_metadata(idx, meta);
            }
            if let Some(evidence) = correlation_by_idx.get(&idx).cloned() {
                self.redeemer
                    .lan_discovery_cache()
                    .set_interface_correlation_evidence(idx, evidence);
            }
        }

        for idx in removed {
            self.backend
                .stop_browse_interface(idx, DISCOVERY_SERVICE_TYPE.to_owned())
                .await;
            self.redeemer.on_interface_removed(idx);
        }

        let mut saw_permission_denied = false;
        for iface in to_start {
            let rx = match self
                .backend
                .start_browse_interface(&iface, DISCOVERY_SERVICE_TYPE)
            {
                Ok(rx) => rx,
                Err(err) => {
                    if error_is_permission_denied(&err) {
                        saw_permission_denied = true;
                    }
                    tracing::warn!(
                        interface = %iface.name,
                        "could not start LAN discovery browse on interface: {err:#}"
                    );
                    continue;
                }
            };
            if let Some(meta) = metadata_by_idx.get(&iface.index).cloned() {
                self.redeemer
                    .lan_discovery_cache()
                    .set_interface_metadata(iface.index, meta);
            }
            if let Some(evidence) = correlation_by_idx.get(&iface.index).cloned() {
                self.redeemer
                    .lan_discovery_cache()
                    .set_interface_correlation_evidence(iface.index, evidence);
            }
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

        // If every eligible interface failed to start with OS permission denial
        // and no interface remains active, record OS permission denial
        // separately from user policy so wake/network-change retries recover.
        let active_now = !self.lock_state().active.is_empty();
        if active_now {
            let _ = self.redeemer.set_lan_discovery_os_permission_denied(false);
        } else if saw_permission_denied && eligible_count > 0 {
            let _ = self.redeemer.set_lan_discovery_os_permission_denied(true);
        }
    }

    /// Refreshes passively observed interface metadata and correlation evidence
    /// on currently active browsed interfaces when the interface/prefix
    /// signature is unchanged (`#1287`). Keeps valid corroboration fresh on a
    /// stable network and detects gateway/corroboration changes behind the
    /// same prefixes without restarting browsers or bumping `browse_generation`.
    pub(crate) fn refresh_passive_evidence(&self, scanned: &[HostLanInterface]) {
        let active_indices: HashSet<u32> = self.lock_state().active.keys().copied().collect();
        if active_indices.is_empty() {
            return;
        }
        let now = tokio::time::Instant::now();
        let expires_at = now + DEFAULT_CORRELATION_EVIDENCE_TTL;
        let cache = self.redeemer.lan_discovery_cache();
        for iface in scanned {
            if iface.index == 0 || !active_indices.contains(&iface.index) {
                continue;
            }
            cache.set_interface_metadata(
                iface.index,
                DiscoveryInterfaceMetadata {
                    description: iface.description.clone(),
                    wifi_name: iface.wifi_name.clone(),
                },
            );
            cache.set_interface_correlation_evidence(
                iface.index,
                build_interface_correlation_evidence(iface, now, expires_at),
            );
        }
    }

    /// Reconciles per-interface changes while always running transport recovery
    /// (`#1286`):
    /// - If at least one previously active interface still matches its
    ///   `(index, name, on_link_prefixes)`, runs `note_partial_interface_change`
    ///   (advancing `network_generation`, resetting UDP suppression, cancelling
    ///   direct retries, expiring stale check results) and calls `sync()` so
    ///   only removed/changed interfaces are evicted while surviving interfaces
    ///   keep their `continuity_generation`, cached associations, and custom
    ///   desktop labels.
    /// - If all previously active interfaces disappeared or changed (full
    ///   roam), performs a full `on_network_change` (transport recovery +
    ///   generation bump + full discovery clear).
    pub(crate) async fn reconcile_interfaces(&self) {
        let active_before: Vec<DiscoveryInterface> = self
            .lock_state()
            .active
            .values()
            .map(|entry| entry.interface.clone())
            .collect();
        if active_before.is_empty() {
            let _ = self.redeemer.note_partial_interface_change();
            self.sync().await;
            return;
        }

        let Ok(scanned) = self.scanner.scan().await else {
            return;
        };
        let eligible = select_browsable_interfaces(&scanned, self.policy);
        let any_survives_unchanged = active_before
            .iter()
            .any(|prev| eligible.iter().any(|next| next == prev));

        if any_survives_unchanged {
            let _ = self.redeemer.note_partial_interface_change();
            self.sync().await;
        } else {
            self.on_network_change().await;
        }
    }

    /// Handles system wake: evicts cached LAN candidates, bumps browse
    /// generation to fence stale callbacks, tears down old browsers, and
    /// restarts browsing if eligible paired remotes exist.
    pub(crate) async fn on_wake(&self) {
        self.redeemer.note_system_wake();
        {
            let _guard = self.sync_lock.lock().await;
            self.stop_all_browses().await;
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
            self.stop_all_browses().await;
        }
        self.sync().await;
    }

    /// Handles proxy or discovery policy change: evicts cached LAN candidates,
    /// bumps browse generation, tears down old browsers, and restarts browsing
    /// if policy remains enabled and eligible remotes exist.
    #[cfg(test)]
    pub(crate) async fn on_policy_change(&self) {
        self.redeemer.note_lan_discovery_policy_change();
        {
            let _guard = self.sync_lock.lock().await;
            self.stop_all_browses().await;
        }
        self.sync().await;
    }

    /// Stops all active browsers and eligibility watcher cleanly, without
    /// disturbing any co-resident [`LanAdvertiser`] sharing the same
    /// [`MdnsBackend`].
    pub(crate) async fn stop(&self) {
        let _guard = self.sync_lock.lock().await;
        if let Some(watcher) = self.lock_state().watcher_task.take() {
            watcher.abort();
        }
        self.stop_all_browses().await;
    }

    /// Currently actively browsed interface indices (for diagnostics & tests).
    #[cfg(test)]
    pub(crate) fn active_interfaces(&self) -> Vec<u32> {
        self.lock_state().active.keys().copied().collect()
    }

    async fn stop_all_browses(&self) {
        let removed: Vec<(u32, ActiveBrowseInterface)> = {
            let mut state = self.lock_state();
            std::mem::take(&mut state.active).into_iter().collect()
        };
        for (idx, entry) in removed {
            entry.task.abort();
            self.backend
                .stop_browse_interface(idx, DISCOVERY_SERVICE_TYPE.to_owned())
                .await;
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
                .stop_browse_interface_nowait(idx, DISCOVERY_SERVICE_TYPE);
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
                    // Dispatch opportunistic LAN recovery without blocking the
                    // browse loop (shared with thin client via `Redeemer`).
                    let redeemer_probe = redeemer.clone();
                    tokio::spawn(async move {
                        let _ = redeemer_probe
                            .recover_remote_on_lan_match(&remote_name)
                            .await;
                    });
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

/// Default interval between cross-platform wake-jump checks in
/// [`LiveLanDiscovery`].
const DEFAULT_WAKE_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Wall-clock vs. monotonic jump threshold interpreted as a system sleep/wake
/// transition (triggers advertiser rotation, browser restart, and LAN cache
/// eviction per ADR-0120).
const DEFAULT_WAKE_JUMP_THRESHOLD: Duration = Duration::from_secs(15);

/// Default interval for independent browser interface/prefix change detection
/// while discovery-eligible remotes exist (runs even when the serving TCP
/// listener is closed and `DirectAddressMonitor` is idle).
const DEFAULT_BROWSER_INTERFACE_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Returns the current `(wall_clock, monotonic_elapsed)` sample used by
/// [`LiveLanDiscovery`] for cross-platform sleep/wake detection.
type WakeClockFn = Arc<dyn Fn() -> (std::time::SystemTime, Duration) + Send + Sync>;

fn default_wake_clock() -> WakeClockFn {
    let origin = std::time::Instant::now();
    Arc::new(move || (std::time::SystemTime::now(), origin.elapsed()))
}

/// Detects a system sleep/wake transition across macOS, Linux, and Windows.
///
/// - On macOS/Linux, monotonic clocks pause during system sleep, so
///   `wall_elapsed - mono_elapsed >= wake_jump_threshold`.
/// - On Windows, `Instant` (`QueryPerformanceCounter`) advances during
///   standby/hibernation alongside the wall clock, so `wall_elapsed - mono_elapsed`
///   stays near zero while `mono_elapsed >= poll_interval + wake_jump_threshold`.
fn wake_jump_detected(
    prev_wall: std::time::SystemTime,
    now_wall: std::time::SystemTime,
    prev_mono: Duration,
    now_mono: Duration,
    poll_interval: Duration,
    wake_jump_threshold: Duration,
) -> bool {
    let mono_elapsed = now_mono.saturating_sub(prev_mono);
    let wall_jump = now_wall
        .duration_since(prev_wall)
        .ok()
        .map(|wall_elapsed| wall_elapsed.saturating_sub(mono_elapsed))
        .unwrap_or(Duration::ZERO);
    wall_jump >= wake_jump_threshold
        || mono_elapsed >= poll_interval.saturating_add(wake_jump_threshold)
}

/// Injectable timing & clock configuration for [`LiveLanDiscovery`].
pub(crate) struct LiveLanDiscoveryConfig {
    rotation_interval: Duration,
    wake_poll_interval: Duration,
    wake_jump_threshold: Duration,
    browser_interface_poll_interval: Duration,
    wake_clock: WakeClockFn,
}

impl Default for LiveLanDiscoveryConfig {
    fn default() -> Self {
        Self {
            rotation_interval: DEFAULT_DISCOVERY_ROTATION_INTERVAL,
            wake_poll_interval: DEFAULT_WAKE_POLL_INTERVAL,
            wake_jump_threshold: DEFAULT_WAKE_JUMP_THRESHOLD,
            browser_interface_poll_interval: DEFAULT_BROWSER_INTERFACE_POLL_INTERVAL,
            wake_clock: default_wake_clock(),
        }
    }
}

/// Detects OS permission-denied errors across both typed `io::Error` chains
/// and `mdns-sd` 0.23's flattened `Error::Msg(String)` socket error strings.
fn error_is_permission_denied(err: &anyhow::Error) -> bool {
    if err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::PermissionDenied)
    }) {
        return true;
    }
    let lowered = format!("{err:#}").to_ascii_lowercase();
    lowered.contains("permission denied")
        || lowered.contains("operation not permitted")
        || lowered.contains("access is denied")
        || lowered.contains("eperm")
        || lowered.contains("eacces")
}

/// Canonical fingerprint of the host's eligible LAN interfaces and on-link
/// prefixes used by [`LiveLanDiscovery`] to detect network changes independently
/// of `DirectAddressMonitor`.
type BrowserInterfaceSignature = Vec<DiscoveryInterface>;

fn build_interface_correlation_evidence(
    iface: &HostLanInterface,
    now: tokio::time::Instant,
    expires_at: tokio::time::Instant,
) -> InterfaceCorrelationEvidence {
    InterfaceCorrelationEvidence {
        kind: iface.kind,
        on_link_prefixes: iface.on_link_prefixes.clone(),
        identified_network: iface.identified_network_id.as_ref().map(|id| {
            IdentifiedNetworkEvidence {
                network_id: id.clone(),
                observed_at: now,
                expires_at,
            }
        }),
        gateway: iface
            .gateway_evidence
            .as_ref()
            .map(|gw| GatewayLinkLayerEvidence {
                gateway_ip: gw.gateway_ip,
                gateway_mac: gw.gateway_mac,
                observed_at: now,
                expires_at,
                ambiguous: gw.ambiguous,
            }),
        conflicting_evidence: iface
            .gateway_evidence
            .as_ref()
            .is_some_and(|gw| gw.ambiguous),
    }
}

fn browser_interface_signature_from_scanned(
    scanned: &[HostLanInterface],
    policy: DirectAddressPolicy,
) -> BrowserInterfaceSignature {
    let mut sig = select_browsable_interfaces(scanned, policy);
    for iface in &mut sig {
        iface.on_link_prefixes.sort();
        iface.on_link_prefixes.dedup();
    }
    sig.sort_by(|a, b| a.index.cmp(&b.index).then_with(|| a.name.cmp(&b.name)));
    sig
}

async fn scan_browser_interface_signature(
    scanner: &Arc<dyn LanInterfaceScanner>,
    policy: DirectAddressPolicy,
) -> Option<BrowserInterfaceSignature> {
    let scanned = scanner.scan().await.ok()?;
    Some(browser_interface_signature_from_scanned(&scanned, policy))
}

/// Live desktop LAN discovery coordinator pairing one [`LanAdvertiser`] and
/// one independent [`LanBrowser`] over a shared [`MdnsSdBackend`] (#1177).
pub(crate) struct LiveLanDiscovery {
    advertiser: Arc<LanAdvertiser>,
    browser: Arc<LanBrowser>,
    driver: JoinHandle<()>,
}

impl LiveLanDiscovery {
    /// Starts live per-interface LAN advertising and independent LAN browsing
    /// for `controller`.
    pub(crate) async fn start(controller: &crate::serving::ServingController) -> Self {
        let backend: Arc<dyn MdnsBackend> = Arc::new(MdnsSdBackend::new());
        let scanner: Arc<dyn LanInterfaceScanner> = Arc::new(OsLanInterfaceScanner);
        let policy = controller.offered_direct_address_policy();
        Self::start_with_parts(
            controller,
            scanner,
            backend,
            policy,
            LiveLanDiscoveryConfig::default(),
        )
        .await
    }

    pub(crate) async fn start_with_parts(
        controller: &crate::serving::ServingController,
        scanner: Arc<dyn LanInterfaceScanner>,
        backend: Arc<dyn MdnsBackend>,
        policy: DirectAddressPolicy,
        config: LiveLanDiscoveryConfig,
    ) -> Self {
        let advertiser = LanAdvertiser::new(
            Arc::clone(&scanner),
            Arc::clone(&backend),
            policy,
            config.rotation_interval,
        );
        let browser = LanBrowser::new(
            controller.redeemer().clone(),
            Arc::clone(&scanner),
            Arc::clone(&backend),
            policy,
        );

        let mut discovery_enabled_rx = controller.subscribe_discovery_enabled();
        let mut direct_addresses_rx = controller.direct_addresses_monitor().subscribe();
        let mut udp_listening_rx = controller.subscribe_udp_listening();
        let mut advertise_quic_rx = controller.subscribe_advertise_direct_quic();
        let mut peers_rx = controller.peer_changes();
        let mut publication_rx = controller.subscribe_discovery_publication();

        // Seed initial state before starting the periodic rotation timer and
        // background driver. Per ADR-0120, `serving.discovery` controls
        // advertising only; browsing for paired remotes stays independent.
        let initial_enabled = *discovery_enabled_rx.borrow_and_update();
        advertiser.set_discovery_enabled(initial_enabled).await;
        advertiser
            .set_listener(controller.direct_addresses_monitor().open_listener())
            .await;
        udp_listening_rx.borrow_and_update();
        advertise_quic_rx.borrow_and_update();
        advertiser
            .set_advertised_udp(controller.advertised_udp_listener())
            .await;
        advertiser.set_enrolled_peers(controller.peer_count()).await;
        let initial_publication = publication_rx.borrow_and_update().clone();
        advertiser.set_publication(initial_publication).await;
        advertiser.start_rotation_timer();

        browser.start_eligibility_watcher();
        browser.sync().await;

        let initial_browser_sig = if controller.redeemer().has_discovery_eligible_remotes() {
            scan_browser_interface_signature(&scanner, policy).await
        } else {
            None
        };

        let advertiser_bg = Arc::clone(&advertiser);
        let browser_bg = Arc::clone(&browser);
        let controller_bg = controller.clone();
        let scanner_bg = Arc::clone(&scanner);
        let driver = tokio::spawn(async move {
            let mut last_listener = controller_bg.direct_addresses_monitor().open_listener();
            let mut last_browser_sig = initial_browser_sig;
            let (mut last_wall, mut last_mono) = (config.wake_clock)();
            let effective_wake_poll = config.wake_poll_interval.max(Duration::from_millis(1));

            let mut wake_tick = tokio::time::interval(effective_wake_poll);
            wake_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            wake_tick.tick().await;

            let mut browser_iface_tick = tokio::time::interval(
                config
                    .browser_interface_poll_interval
                    .max(Duration::from_millis(1)),
            );
            browser_iface_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            browser_iface_tick.tick().await;

            loop {
                tokio::select! {
                    changed = discovery_enabled_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let enabled = *discovery_enabled_rx.borrow_and_update();
                        advertiser_bg.set_discovery_enabled(enabled).await;
                    }
                    changed = direct_addresses_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        direct_addresses_rx.borrow_and_update();
                        let current_listener = controller_bg.direct_addresses_monitor().open_listener();
                        if current_listener != last_listener {
                            last_listener = current_listener;
                            advertiser_bg.set_listener(current_listener).await;
                        } else {
                            // Interface IP set changed while listener stayed open:
                            // rotate per-interface ads and reconcile browser interfaces
                            // while preserving unaffected surviving interfaces (#1286).
                            controller_bg.invalidate_incoming_measurements();
                            advertiser_bg.on_network_change().await;
                            browser_bg.reconcile_interfaces().await;
                            if controller_bg.redeemer().has_discovery_eligible_remotes() {
                                last_browser_sig =
                                    scan_browser_interface_signature(&scanner_bg, policy).await;
                            } else {
                                last_browser_sig = None;
                            }
                        }
                    }
                    changed = udp_listening_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        udp_listening_rx.borrow_and_update();
                        advertiser_bg
                            .set_advertised_udp(controller_bg.advertised_udp_listener())
                            .await;
                    }
                    changed = advertise_quic_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        advertise_quic_rx.borrow_and_update();
                        advertiser_bg
                            .set_advertised_udp(controller_bg.advertised_udp_listener())
                            .await;
                    }
                    changed = peers_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        peers_rx.borrow_and_update();
                        advertiser_bg.set_enrolled_peers(controller_bg.peer_count()).await;
                    }
                    changed = publication_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let publication = publication_rx.borrow_and_update().clone();
                        advertiser_bg.set_publication(publication).await;
                    }
                    _ = wake_tick.tick() => {
                        let (now_wall, now_mono) = (config.wake_clock)();
                        let jumped = wake_jump_detected(
                            last_wall,
                            now_wall,
                            last_mono,
                            now_mono,
                            effective_wake_poll,
                            config.wake_jump_threshold,
                        );
                        last_wall = now_wall;
                        last_mono = now_mono;
                        if jumped {
                            // System resumed from sleep/hibernate: rotate
                            // advertisements and evict cached LAN candidates +
                            // restart browsing on a fresh generation (ADR-0120).
                            controller_bg.invalidate_incoming_measurements();
                            advertiser_bg.on_wake().await;
                            browser_bg.on_wake().await;
                            if controller_bg.redeemer().has_discovery_eligible_remotes() {
                                last_browser_sig =
                                    scan_browser_interface_signature(&scanner_bg, policy).await;
                            } else {
                                last_browser_sig = None;
                            }
                        }
                    }
                    _ = browser_iface_tick.tick() => {
                        if !controller_bg.redeemer().has_discovery_eligible_remotes() {
                            last_browser_sig = None;
                            continue;
                        }
                        let Ok(scanned) = scanner_bg.scan().await else {
                            continue;
                        };
                        let current_sig =
                            browser_interface_signature_from_scanned(&scanned, policy);
                        match &last_browser_sig {
                            Some(prev) if prev != &current_sig => {
                                last_browser_sig = Some(current_sig);
                                // Independent of serving listener / DirectAddressMonitor:
                                // reconcile per-interface changes so unaffected surviving
                                // interfaces preserve their group & generation (#1286).
                                controller_bg.invalidate_incoming_measurements();
                                browser_bg.reconcile_interfaces().await;
                                if last_listener.is_some() {
                                    advertiser_bg.on_network_change().await;
                                }
                            }
                            None => {
                                last_browser_sig = Some(current_sig);
                                browser_bg.sync().await;
                            }
                            Some(_) => {
                                // Stable network: refresh passive correlation evidence and
                                // detect gateway/corroboration changes behind unchanged
                                // prefixes without restarting browsers (#1287).
                                browser_bg.refresh_passive_evidence(&scanned);
                            }
                        }
                    }
                }
            }
        });

        Self {
            advertiser,
            browser,
            driver,
        }
    }

    /// Stops live LAN advertising (with best-effort goodbyes) and browsing
    /// cleanly.
    pub(crate) async fn stop(self) {
        self.driver.abort();
        self.advertiser.stop().await;
        self.browser.stop().await;
    }
}
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::{
        net::{Ipv4Addr, SocketAddr},
        sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    };

    use shaman_pairing::{
        DirectListenerOffer, DiscoveryApplyOutcome, GivenIdentity, IdentityMaterial, PairingHealth,
        PairingProtocol, PairingUpdate, REMOTES_FILE, RedeemerTimings, StoredRemote,
        TransportSupport,
        discovery::{DISCOVERY_INSTANCE_LEN, DiscoverySecret},
        write_private_json,
    };
    use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Remote, RemoteStatus, Way};

    use super::*;

    struct ScriptedLanScanner {
        interfaces: StdMutex<Vec<HostLanInterface>>,
        fail_next: AtomicBool,
    }

    impl ScriptedLanScanner {
        fn new(interfaces: Vec<HostLanInterface>) -> Arc<Self> {
            Arc::new(Self {
                interfaces: StdMutex::new(interfaces),
                fail_next: AtomicBool::new(false),
            })
        }

        fn set(&self, interfaces: Vec<HostLanInterface>) {
            *self.interfaces.lock().unwrap() = interfaces;
        }

        fn set_fail(&self, fail: bool) {
            self.fail_next.store(fail, Ordering::SeqCst);
        }
    }

    impl LanInterfaceScanner for ScriptedLanScanner {
        fn scan(
            &self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<HostLanInterface>>> + Send + 'static>>
        {
            if self.fail_next.load(Ordering::SeqCst) {
                return Box::pin(async { Err(std::io::Error::other("simulated OS scan error")) });
            }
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
        active_interfaces: HashSet<u32>,
    }

    #[derive(Default)]
    struct FakeMdnsBackend {
        state: Arc<StdMutex<FakeBackendState>>,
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

        fn active_interface_count(&self) -> usize {
            self.state.lock().unwrap().active_interfaces.len()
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
            if !state.active_interfaces.contains(&record.interface_index)
                && state.active_interfaces.len() >= MAX_DISCOVERY_INTERFACES
            {
                anyhow::bail!("simulated daemon cap ({MAX_DISCOVERY_INTERFACES}) exceeded");
            }
            state.active_interfaces.insert(record.interface_index);
            state.live.insert(
                (record.interface_index, record.fullname.clone()),
                record.clone(),
            );
            state.emitted_history.push(record.clone());
            Ok(())
        }

        fn unregister_interface(
            &self,
            interface_index: u32,
            fullname: String,
        ) -> BoxFuture<'static, Result<()>> {
            let state_arc = Arc::clone(&self.state);
            Box::pin(async move {
                let mut state = state_arc.lock().unwrap();
                state.live.remove(&(interface_index, fullname.clone()));
                state.goodbyes.push((interface_index, fullname));
                let has_live = state.live.keys().any(|(idx, _)| *idx == interface_index);
                let has_browse = state.browses.contains_key(&interface_index);
                if !has_live && !has_browse {
                    state.active_interfaces.remove(&interface_index);
                }
                Ok(())
            })
        }

        fn start_browse_interface(
            &self,
            interface: &DiscoveryInterface,
            _service_type: &str,
        ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>> {
            let mut state = self.state.lock().unwrap();
            if !state.active_interfaces.contains(&interface.index)
                && state.active_interfaces.len() >= MAX_DISCOVERY_INTERFACES
            {
                anyhow::bail!("simulated daemon cap ({MAX_DISCOVERY_INTERFACES}) exceeded");
            }
            state.active_interfaces.insert(interface.index);
            let (tx, rx) = mpsc::unbounded_channel();
            state.browses.entry(interface.index).or_default().push(tx);
            Ok(rx)
        }

        fn stop_browse_interface(
            &self,
            interface_index: u32,
            _service_type: String,
        ) -> BoxFuture<'static, ()> {
            let state_arc = Arc::clone(&self.state);
            Box::pin(async move {
                let mut state = state_arc.lock().unwrap();
                state.browses.remove(&interface_index);
                let has_live = state.live.keys().any(|(idx, _)| *idx == interface_index);
                if !has_live {
                    state.active_interfaces.remove(&interface_index);
                }
            })
        }

        fn unregister_interface_nowait(&self, interface_index: u32, fullname: &str) {
            let mut state = self.state.lock().unwrap();
            state.live.remove(&(interface_index, fullname.to_owned()));
            state.goodbyes.push((interface_index, fullname.to_owned()));
            let has_live = state.live.keys().any(|(idx, _)| *idx == interface_index);
            let has_browse = state.browses.contains_key(&interface_index);
            if !has_live && !has_browse {
                state.active_interfaces.remove(&interface_index);
            }
        }

        fn stop_browse_interface_nowait(&self, interface_index: u32, _service_type: &str) {
            let mut state = self.state.lock().unwrap();
            state.browses.remove(&interface_index);
            let has_live = state.live.keys().any(|(idx, _)| *idx == interface_index);
            if !has_live {
                state.active_interfaces.remove(&interface_index);
            }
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
            description: None,
            wifi_name: None,
            kind: LocalDiscoveryInterfaceKind::Unknown,
            gateway_evidence: None,
            identified_network_id: None,
        }
    }

    fn iface_v6(index: u32, name: &str, ip: &str, prefix_len: u8, is_up: bool) -> HostLanInterface {
        let parsed: std::net::Ipv6Addr = ip.parse().unwrap();
        HostLanInterface {
            index,
            name: name.to_owned(),
            is_up,
            is_loopback: parsed.is_loopback(),
            addresses: vec![IpAddr::V6(parsed)],
            on_link_prefixes: vec![IpPrefix::v6(parsed, prefix_len).unwrap()],
            description: None,
            wifi_name: None,
            kind: LocalDiscoveryInterfaceKind::Unknown,
            gateway_evidence: None,
            identified_network_id: None,
        }
    }

    fn seed_remote(
        data_dir: &std::path::Path,
        name: &str,
        server_pin: Fingerprint,
    ) -> StoredRemote {
        let stored = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: name.to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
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
    async fn advertiser_emits_txt_q_hint_only_on_covered_interfaces_and_refreshes_on_rebind() {
        let serving_pin = Fingerprint::from_bytes([0x44; 32]);
        let secret = DiscoverySecret::from_bytes([0x55; 32]);
        let eth0 = iface_v4(2, "eth0", "192.168.10.10", 24, true);
        let eth1 = iface_v6(3, "eth1", "2001:db8::10", 64, true);
        let scanner = ScriptedLanScanner::new(vec![eth0, eth1]);
        let backend = FakeMdnsBackend::new();
        let advertiser = LanAdvertiser::with_nonce_generator(
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            Duration::from_secs(1800),
            sequential_nonce_generator(),
        );
        advertiser.set_discovery_enabled(true).await;
        advertiser.set_enrolled_peers(1).await;
        advertiser
            .set_publication(ServingDiscoveryPublication::Ready {
                serving_pin,
                generation: 1,
                secret,
            })
            .await;
        advertiser
            .set_listener(Some(OpenTcpListener {
                address: "[::]:7777".parse::<SocketAddr>().unwrap(),
                dual_stack: true,
            }))
            .await;

        // Default (`advertised_udp == None`): TXT is empty on all interfaces.
        let initial = backend.live_records();
        assert_eq!(initial.len(), 2);
        assert!(initial.iter().all(|rec| rec.txt_properties.is_empty()));

        // Opt-in UDP bound to IPv4-only wildcard on equal port 7777:
        // IPv4 interface advertises `q=7777`; IPv6-only interface stays empty TXT!
        advertiser
            .set_advertised_udp(Some(OpenUdpListener {
                address: "0.0.0.0:7777".parse::<SocketAddr>().unwrap(),
                dual_stack: false,
                explicit: false,
                os_assigned_fallback: false,
            }))
            .await;
        let v4_only = backend.live_records();
        let rec_v4 = v4_only.iter().find(|r| r.interface_index == 2).unwrap();
        let rec_v6 = v4_only.iter().find(|r| r.interface_index == 3).unwrap();
        assert_eq!(
            rec_v4.txt_properties,
            vec![("q".to_owned(), "7777".to_owned())],
            "covered IPv4 interface advertises q=7777 even when equal to TCP port"
        );
        assert!(
            rec_v6.txt_properties.is_empty(),
            "uncovered IPv6 interface must NOT advertise q hint"
        );

        // Rebind to dual-stack UDP on fixed port 9443: BOTH interfaces refresh to `q=9443`!
        let prev_v4_instance = rec_v4.instance_name.clone();
        advertiser
            .set_advertised_udp(Some(OpenUdpListener {
                address: "[::]:9443".parse::<SocketAddr>().unwrap(),
                dual_stack: true,
                explicit: true,
                os_assigned_fallback: false,
            }))
            .await;
        let dual = backend.live_records();
        for rec in &dual {
            assert_eq!(
                rec.txt_properties,
                vec![("q".to_owned(), "9443".to_owned())]
            );
        }
        assert_ne!(
            dual.iter()
                .find(|r| r.interface_index == 2)
                .unwrap()
                .instance_name,
            prev_v4_instance,
            "UDP rebind refreshes announcement with a fresh instance name"
        );

        // Clearing UDP (e.g. bind failure or toggle off) withdraws `q` immediately while keeping TCP!
        advertiser.set_advertised_udp(None).await;
        let cleared = backend.live_records();
        assert_eq!(cleared.len(), 2);
        assert!(cleared.iter().all(|rec| rec.txt_properties.is_empty()));

        advertiser.stop().await;
    }

    #[tokio::test]
    async fn advertiser_fails_closed_and_withdraws_old_records_on_scan_error_after_rekey_or_rebind()
    {
        let en0 = iface_v4(4, "en0", "192.168.10.20", 24, true);
        let scanner = ScriptedLanScanner::new(vec![en0]);
        let backend = FakeMdnsBackend::new();
        let advertiser = LanAdvertiser::with_nonce_generator(
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            DEFAULT_DISCOVERY_ROTATION_INTERVAL,
            sequential_nonce_generator(),
        );

        let pin = Fingerprint::from_bytes([0xAB; 32]);
        let s1 = DiscoverySecret::from_bytes([0x11; 32]);
        let s2 = DiscoverySecret::from_bytes([0x22; 32]);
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
                secret: s1,
            })
            .await;
        let first = backend.live_records();
        assert_eq!(first.len(), 1);

        // Fail scan right as secret rotates to s2: MUST withdraw old s1 record immediately!
        scanner.set_fail(true);
        advertiser
            .set_publication(ServingDiscoveryPublication::Ready {
                serving_pin: pin,
                generation: 2,
                secret: s2.clone(),
            })
            .await;
        assert!(
            backend.live_records().is_empty(),
            "old secret announcement must be withdrawn when scan fails after rekey"
        );
        assert!(backend.goodbyes().contains(&(4, first[0].fullname.clone())));

        // Recover scan -> advertises under s2 on port 7443.
        scanner.set_fail(false);
        advertiser.reconcile(false).await;
        let second = backend.live_records();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].tcp_port.get(), 7443);

        // Fail scan right as listener rebinds to port 8443: MUST withdraw old port 7443!
        scanner.set_fail(true);
        advertiser
            .set_listener(Some(OpenTcpListener {
                address: "0.0.0.0:8443".parse::<SocketAddr>().unwrap(),
                dual_stack: false,
            }))
            .await;
        assert!(
            backend.live_records().is_empty(),
            "old port announcement must be withdrawn when scan fails after rebind"
        );
        assert!(
            backend
                .goodbyes()
                .contains(&(4, second[0].fullname.clone()))
        );

        advertiser.stop().await;
    }

    #[tokio::test]
    async fn interface_churn_past_16_distinct_indices_releases_inactive_daemons_cleanly() {
        let scanner = ScriptedLanScanner::new(Vec::new());
        let backend = FakeMdnsBackend::new();
        let advertiser = LanAdvertiser::new(
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            DEFAULT_DISCOVERY_ROTATION_INTERVAL,
        );
        let data = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x63; 32]);
        let stored = seed_remote(data.path(), "churn-host", server_pin);
        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(client_id)),
            RedeemerTimings::default(),
        )
        .unwrap()
        .with_direct_proxies(shaman_pairing::DirectProxies::given("", "*"));
        let secret = DiscoverySecret::from_bytes([0x73; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(
                &stored,
                epoch,
                seq,
                &PairingUpdate {
                    direct: DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    discovery_secret: Some(secret.clone()),
                    transport_support: TransportSupport::empty(),
                    network_sharing: None,
                },
            ),
            DiscoveryApplyOutcome::Applied
        );
        let browser = LanBrowser::new(
            redeemer.clone(),
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
        );

        advertiser
            .set_listener(Some(OpenTcpListener {
                address: "0.0.0.0:7443".parse::<SocketAddr>().unwrap(),
                dual_stack: false,
            }))
            .await;
        advertiser.set_enrolled_peers(1).await;
        advertiser
            .set_publication(ServingDiscoveryPublication::Ready {
                serving_pin: server_pin,
                generation: 1,
                secret,
            })
            .await;

        // Churn 24 distinct interface indices (> MAX_DISCOVERY_INTERFACES = 16)
        // simulating repeated VPN/interface bringup & teardown.
        for idx in 10u32..34u32 {
            let ip = format!("10.99.{}.10", idx);
            scanner.set(vec![iface_v4(idx, &format!("utun{idx}"), &ip, 24, true)]);
            advertiser.on_network_change().await;
            browser.sync().await;
            assert_eq!(advertiser.active_records().len(), 1);
            assert_eq!(advertiser.active_records()[0].interface_index, idx);
            assert_eq!(browser.active_interfaces(), vec![idx]);
            assert_eq!(
                backend.active_interface_count(),
                1,
                "previous interface daemon must be released on churn (idx={idx})"
            );
        }

        advertiser.stop().await;
        browser.stop().await;
        assert_eq!(backend.active_interface_count(), 0);
        redeemer.shutdown().await;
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
        let closed = PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: Some(secret.clone()),
            transport_support: TransportSupport::empty(),
            network_sharing: None,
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
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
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
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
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
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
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
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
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

    #[tokio::test]
    async fn browser_automatically_triggers_bounded_recovery_probe_for_closed_remote_without_relay()
    {
        use axum::{Router, routing::get};
        use hyper_util::{
            rt::{TokioExecutor, TokioIo},
            service::TowerToHyperService,
        };
        use shaman_pairing::{
            PAIRING_PROTOCOL_HEADER,
            pq::{ClientEligibility, pq_server_config, pq_tls_accept_with_context},
        };
        use tokio_rustls::TlsAcceptor;

        let os_ifaces = scan_os_lan_interfaces().expect("scan OS interfaces");
        let loopback = os_ifaces
            .into_iter()
            .find(|iface| iface.is_loopback && iface.index != 0)
            .expect("loopback interface exists");
        let loopback_v4 = HostLanInterface {
            index: loopback.index,
            name: loopback.name.clone(),
            is_up: true,
            is_loopback: true,
            addresses: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap()],
            description: None,
            wifi_name: None,
            kind: LocalDiscoveryInterfaceKind::Unknown,
            gateway_evidence: None,
            identified_network_id: None,
        };

        // Start a real pinned PQ mTLS 1.3 HTTP/2 server answering GET /health on loopback.
        let server_identity = IdentityMaterial::fresh();
        let client_identity = IdentityMaterial::fresh();
        let client_pin = client_identity.fingerprint();
        let health_hits = Arc::new(AtomicUsize::new(0));

        #[derive(Debug)]
        struct AllowOneClient(Fingerprint);
        impl ClientEligibility for AllowOneClient {
            fn is_eligible(
                &self,
                identity: &shaman_identity::CanonicalIdentity,
                _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
            ) -> bool {
                identity.fingerprint() == self.0
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_addr = listener.local_addr().unwrap();
        let server_tls = pq_server_config(
            &server_identity.signer,
            Arc::new(AllowOneClient(client_pin)),
            vec![shaman_pairing::MULTIPLEXED.to_vec()],
            true,
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(server_tls.config);
        let hits_for_app = Arc::clone(&health_hits);
        let app = Router::new().route(
            "/health",
            get(move || {
                let hits = Arc::clone(&hits_for_app);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let body = serde_json::to_vec(&PairingHealth {
                        protocol_version: PairingProtocol::CURRENT.version,
                        host: None,
                        grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                            .into(),
                        transport_support: shaman_pairing::TransportSupport::empty(),
                    })
                    .unwrap();
                    axum::http::Response::builder()
                        .status(axum::http::StatusCode::OK)
                        .header(
                            PAIRING_PROTOCOL_HEADER,
                            PairingProtocol::CURRENT.header_value(),
                        )
                        .header(axum::http::header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                }
            }),
        );
        let server_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let app = app.clone();
                tokio::spawn(async move {
                    if let Ok(tls_stream) = pq_tls_accept_with_context(
                        &acceptor,
                        stream,
                        shaman_identity::SignContext::default(),
                    )
                    .await
                    {
                        let io = TokioIo::new(tls_stream);
                        let svc = TowerToHyperService::new(app);
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(io, svc)
                            .await;
                    }
                });
            }
        });

        // Closed remote with NO relays and a suspended saved manual IP that must NOT be hit!
        let manual_hits = Arc::new(AtomicUsize::new(0));
        let manual_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let manual_addr = manual_listener.local_addr().unwrap();
        let manual_hits_task = Arc::clone(&manual_hits);
        let manual_task = tokio::spawn(async move {
            while manual_listener.accept().await.is_ok() {
                manual_hits_task.fetch_add(1, Ordering::SeqCst);
            }
        });

        let data = tempfile::tempdir().unwrap();
        let stored = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "offline-lan".to_owned(),
                fingerprint: server_identity.fingerprint().to_hex(),
                ways: vec![], // ZERO relays!
                status: RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: server_identity.fingerprint(),
            answered: Vec::new(),
            generation: 0,
            offer: None,
            uncommitted: false,
            direct_ways: shaman_pairing::StoredDirectWays {
                tracked: true,
                listener_state: shaman_pairing::StoredListenerState::Closed,
                automatic_ips: vec![],
                configured_hostnames: vec![],
                manual_ips: vec![
                    shaman_pairing::DirectIpOffer::from_socket_addr(
                        manual_addr,
                        DirectAddressPolicy::ALLOWING_LOOPBACK,
                    )
                    .unwrap(),
                ],
                invite_only_hostnames: vec![],
                answered_direct: vec![],
            },
        };
        write_private_json(&data.path().join(REMOTES_FILE), &vec![stored.clone()]).unwrap();

        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(client_identity)),
            RedeemerTimings {
                direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                ..RedeemerTimings::default()
            },
        )
        .unwrap()
        .with_direct_proxies(shaman_pairing::DirectProxies::given("", "*"));

        let secret = DiscoverySecret::from_bytes([0x4E; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(
                &stored,
                epoch,
                seq,
                &PairingUpdate {
                    direct: DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    discovery_secret: Some(secret.clone()),
                    transport_support: TransportSupport::empty(),
                    network_sharing: None,
                },
            ),
            DiscoveryApplyOutcome::Applied
        );
        assert!(redeemer.is_direct_suspended("offline-lan"));

        let scanner = ScriptedLanScanner::new(vec![loopback_v4.clone()]);
        let backend = FakeMdnsBackend::new();
        let browser = LanBrowser::new(
            redeemer.clone(),
            scanner,
            backend.clone(),
            DirectAddressPolicy::ALLOWING_LOOPBACK,
        );
        browser.sync().await;
        assert_eq!(browser.active_interfaces(), vec![loopback_v4.index]);

        // Inject a fresh matched LAN announcement: LanBrowser MUST trigger bounded recovery
        // automatically, prove pinned PQ mTLS 1.3 + /health, install ephemeral standing LAN
        // carrier, NEVER dial saved manual_addr, and keep saved ways suspended!
        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &server_identity.fingerprint(),
            DiscoveryNonce::from_bytes([0x55; 16]),
        )
        .encode();
        backend.inject_event(
            loopback_v4.index,
            BrowseBackendEvent::Resolved {
                interface_index: loopback_v4.index,
                instance_name: inst,
                srv_target: "recovered.local.".to_owned(),
                tcp_port: server_addr.port(),
                txt_properties: vec![],
                addresses: vec![server_addr.ip()],
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
            },
        );

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(client) = redeemer.client_of("offline-lan")
                && let Some((key, _)) = client.standing_lan_direct()
            {
                assert_eq!(key.tcp_socket_addr(), server_addr);
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "LanBrowser must trigger bounded recovery probe for Closed remote without relay"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(health_hits.load(Ordering::SeqCst), 1);
        assert_eq!(manual_hits.load(Ordering::SeqCst), 0);
        assert!(
            redeemer.is_direct_suspended("offline-lan"),
            "saved ways must remain suspended until an authenticated PairingUpdate confirms reopening"
        );

        browser.stop().await;
        server_task.abort();
        manual_task.abort();
        redeemer.shutdown().await;
    }

    /// Real `mdns-sd` adapter responder-coexistence, emitted record inspection,
    /// and goodbye round-trip test on an isolated custom UDP port
    /// (`ServiceDaemon::new_with_port`), proving:
    /// - Two `MdnsSdBackend` daemons coexist on the exact same port via
    ///   `SO_REUSEADDR`/`SO_REUSEPORT`.
    /// - Real `mdns-sd` resolved packets carry `_shaman._tcp.local.`, actual
    ///   SRV port, 53-byte instance, ephemeral `.local.` target, empty TXT in
    ///   Phase 1, ONLY the advertised interface IP, and ZERO leaks of machine
    ///   hostname, fingerprint, peer count, secret, or foreign IPs.
    /// - `unregister_interface` emits real RFC 6762 goodbye (`ServiceRemoved`)
    ///   and automatically releases inactive per-interface daemons back to 0.
    fn require_native_mdns() -> bool {
        std::env::var("SHAMAN_REQUIRE_NATIVE_MDNS")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    }

    #[tokio::test]
    async fn mdns_sd_backend_coexists_emits_leak_free_resolved_record_and_sends_goodbye() {
        let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let interfaces = scan_os_lan_interfaces().expect("scan OS interfaces");
        // Prefer an up non-loopback IPv4 interface for real multicast loopback
        // delivery, falling back to loopback when running on an isolated host.
        let target_iface = interfaces
            .iter()
            .find(|iface| {
                iface.is_up
                    && !iface.is_loopback
                    && iface.index != 0
                    && iface.addresses.iter().any(|ip| {
                        DirectAddressPolicy::STANDARD
                            .normalize_ip(*ip)
                            .is_ok_and(|norm| norm.is_ipv4())
                    })
            })
            .or_else(|| {
                interfaces
                    .iter()
                    .find(|iface| iface.is_loopback && iface.index != 0)
            })
            .expect("host has at least one up interface with nonzero index")
            .clone();

        let advertised_ip = target_iface
            .addresses
            .iter()
            .find_map(|ip| match ip.to_canonical() {
                IpAddr::V4(v4) if !v4.is_link_local() && !v4.is_unspecified() => {
                    Some(IpAddr::V4(v4))
                }
                _ => None,
            })
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

        let responder_a =
            MdnsSdBackend::with_port(port).with_goodbye_timeout(Duration::from_millis(50));
        let responder_b =
            MdnsSdBackend::with_port(port).with_goodbye_timeout(Duration::from_millis(50));

        let pin = Fingerprint::from_bytes([0x44; 32]);
        let secret = DiscoverySecret::from_bytes([0x77; 32]);
        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &pin,
            DiscoveryNonce::from_bytes([0x19; 16]),
        );
        let record = AdvertisedLanRecord {
            interface_index: target_iface.index,
            interface_name: target_iface.name.clone(),
            service_type: DISCOVERY_SERVICE_TYPE.to_owned(),
            instance_name: inst.encode(),
            fullname: format!("{}.{DISCOVERY_SERVICE_TYPE}", inst.encode()),
            srv_target: inst.ephemeral_srv_target(),
            tcp_port: NonZeroU16::new(7443).unwrap(),
            txt_properties: format_discovery_txt_records(None),
            addresses: vec![advertised_ip],
        };

        let browse_iface = DiscoveryInterface {
            index: target_iface.index,
            name: target_iface.name.clone(),
            on_link_prefixes: if target_iface.on_link_prefixes.is_empty() {
                vec![IpPrefix::v4(Ipv4Addr::new(127, 0, 0, 0), 8).unwrap()]
            } else {
                target_iface.on_link_prefixes.clone()
            },
        };
        let mut browse_rx = responder_b
            .start_browse_interface(&browse_iface, DISCOVERY_SERVICE_TYPE)
            .expect("second mdns-sd daemon coexists on same UDP port");
        responder_a
            .register_interface(&record)
            .expect("register _shaman._tcp.local. on pinned interface");
        assert_eq!(responder_a.active_daemon_count(), 1);
        assert_eq!(responder_b.active_daemon_count(), 1);

        // Wait for real mDNS resolution across the two coexisting daemons and
        // inspect EVERY emitted field for zero address/metadata leaks!
        let local_hostname = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let pin_hex = pin.to_hex();
        let secret_b64 = secret.to_base64url().to_ascii_lowercase();

        let resolved = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(event) = browse_rx.recv().await {
                if let BrowseBackendEvent::Resolved {
                    interface_index,
                    instance_name,
                    srv_target,
                    tcp_port,
                    txt_properties,
                    addresses,
                    ttl,
                } = event
                    && instance_name.eq_ignore_ascii_case(&record.instance_name)
                {
                    return Some((
                        interface_index,
                        instance_name,
                        srv_target,
                        tcp_port,
                        txt_properties,
                        addresses,
                        ttl,
                    ));
                }
            }
            None
        })
        .await;

        let saw_resolved = if let Ok(Some((
            interface_index,
            instance_name,
            srv_target,
            tcp_port,
            txt_properties,
            addresses,
            ttl,
        ))) = resolved
        {
            assert_eq!(interface_index, target_iface.index);
            assert_eq!(instance_name.len(), DISCOVERY_INSTANCE_LEN);
            let parsed = DiscoveryInstance::parse(&instance_name).unwrap();
            assert!(parsed.matches(&pin, &secret));
            assert_eq!(srv_target.to_ascii_lowercase(), inst.ephemeral_srv_target());
            assert_eq!(tcp_port, 7443);
            assert!(
                txt_properties.is_empty(),
                "Phase 1 real mDNS TXT must carry no q or identifying metadata"
            );
            assert_eq!(addresses, vec![advertised_ip]);
            assert_eq!(ttl, DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL);

            let joined =
                format!("{instance_name}|{srv_target}|{txt_properties:?}").to_ascii_lowercase();
            assert!(!joined.contains(&pin_hex));
            assert!(!joined.contains(&pin_hex[..12]));
            assert!(!joined.contains(&secret_b64));
            if local_hostname.len() >= 4 {
                assert!(
                    !joined.contains(&local_hostname),
                    "real mDNS packet must not leak machine hostname"
                );
            }
            true
        } else {
            // Some restricted sandboxes block multicast loopback; CI sets
            // `SHAMAN_REQUIRE_NATIVE_MDNS=1` so silent skips are impossible there.
            assert!(
                !require_native_mdns(),
                "SHAMAN_REQUIRE_NATIVE_MDNS=1 is set, but real mDNS did not deliver ServiceResolved within 3s on interface {} (index {})",
                target_iface.name,
                target_iface.index,
            );
            eprintln!(
                "NOTE: multicast loopback did not deliver ServiceResolved within 3s in this environment; skipping real mDNS wire assertions"
            );
            false
        };

        // Best-effort async goodbye & automatic daemon release!
        responder_a
            .unregister_interface(record.interface_index, record.fullname.clone())
            .await
            .expect("best-effort goodbye succeeds");
        assert_eq!(
            responder_a.active_daemon_count(),
            0,
            "idle advertiser daemon must shut down automatically"
        );

        if saw_resolved {
            let removed = tokio::time::timeout(Duration::from_secs(3), async {
                while let Some(event) = browse_rx.recv().await {
                    if let BrowseBackendEvent::Removed {
                        interface_index,
                        instance_name,
                    } = event
                        && interface_index == target_iface.index
                        && instance_name.eq_ignore_ascii_case(&record.instance_name)
                    {
                        return true;
                    }
                }
                false
            })
            .await
            .unwrap_or(false);
            assert!(removed, "real mDNS goodbye must deliver ServiceRemoved");
        }

        responder_b
            .stop_browse_interface(browse_iface.index, DISCOVERY_SERVICE_TYPE.to_owned())
            .await;
        assert_eq!(
            responder_b.active_daemon_count(),
            0,
            "idle browser daemon must shut down automatically"
        );
    }

    #[tokio::test]
    async fn advertiser_rotates_on_wake_and_network_change_and_default_interval_is_30_min() {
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
                &PairingUpdate {
                    direct: DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    discovery_secret: Some(secret.clone()),
                    transport_support: TransportSupport::empty(),
                    network_sharing: None,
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
                    ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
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

    #[tokio::test]
    async fn shared_backend_stops_advertiser_and_browser_independently() {
        let data = tempfile::tempdir().unwrap();
        let client_id = IdentityMaterial::fresh();
        let server_pin = Fingerprint::from_bytes([0x93; 32]);
        let stored = seed_remote(data.path(), "mini", server_pin);

        let en0 = iface_v4(4, "en0", "192.168.4.10", 24, true);
        let scanner = ScriptedLanScanner::new(vec![en0]);
        let shared_backend = FakeMdnsBackend::new();

        let redeemer = Redeemer::new(
            data.path(),
            PairingProtocol::CURRENT,
            Arc::new(GivenIdentity(client_id)),
            RedeemerTimings::default(),
        )
        .unwrap()
        .with_direct_proxies(shaman_pairing::DirectProxies::given("", "*"));
        let secret = DiscoverySecret::from_bytes([0x4D; 32]);
        let epoch = redeemer.identity_epoch();
        let seq = redeemer.next_discovery_update_seq();
        assert_eq!(
            redeemer.apply_staged_update_discovery(
                &stored,
                epoch,
                seq,
                &PairingUpdate {
                    direct: DirectListenerOffer::Closed,
                    relays: vec![],
                    offer: None,
                    grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask)
                        .into(),
                    discovery_secret: Some(secret.clone()),
                    transport_support: TransportSupport::empty(),
                    network_sharing: None,
                },
            ),
            DiscoveryApplyOutcome::Applied
        );

        let advertiser = LanAdvertiser::with_nonce_generator(
            scanner.clone(),
            shared_backend.clone(),
            DirectAddressPolicy::STANDARD,
            Duration::from_secs(60),
            sequential_nonce_generator(),
        );
        let browser = LanBrowser::new(
            redeemer.clone(),
            scanner.clone(),
            shared_backend.clone(),
            DirectAddressPolicy::STANDARD,
        );

        async fn start_advertiser(adv: &LanAdvertiser) {
            let pin = Fingerprint::from_bytes([0x66; 32]);
            let sec = DiscoverySecret::from_bytes([0x77; 32]);
            adv.set_listener(Some(OpenTcpListener {
                address: "0.0.0.0:7443".parse::<SocketAddr>().unwrap(),
                dual_stack: false,
            }))
            .await;
            adv.set_enrolled_peers(1).await;
            adv.set_publication(ServingDiscoveryPublication::Ready {
                serving_pin: pin,
                generation: 1,
                secret: sec,
            })
            .await;
        }

        // 1. Both roles share interface 4 on one backend.
        start_advertiser(&advertiser).await;
        browser.sync().await;
        assert_eq!(advertiser.active_records().len(), 1);
        assert_eq!(browser.active_interfaces(), vec![4]);
        assert_eq!(shared_backend.active_interface_count(), 1);

        // 2. Stopping the advertiser must leave browsing active and receiving events.
        advertiser.stop().await;
        assert!(advertiser.active_records().is_empty());
        assert!(shared_backend.live_records().is_empty());
        assert_eq!(browser.active_interfaces(), vec![4]);
        assert_eq!(shared_backend.active_interface_count(), 1);

        let inst = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0x8A; 16]),
        )
        .encode();
        shared_backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: inst,
                srv_target: "ephemeral.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec!["192.168.4.55".parse().unwrap()],
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
            },
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while redeemer.fresh_lan_candidates_for(&stored).is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "browser must stay active and receive events after advertiser stops on a shared backend"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 3. Re-start advertising, then stop the browser first: advertising must stay active!
        start_advertiser(&advertiser).await;
        assert_eq!(advertiser.active_records().len(), 1);
        assert_eq!(shared_backend.live_records().len(), 1);

        browser.stop().await;
        assert!(browser.active_interfaces().is_empty());
        assert_eq!(
            advertiser.active_records().len(),
            1,
            "advertiser must stay active after browser stops on a shared backend"
        );
        assert_eq!(shared_backend.live_records().len(), 1);
        assert_eq!(shared_backend.active_interface_count(), 1);

        // 4. Stopping the remaining role releases all per-interface daemons back to 0.
        advertiser.stop().await;
        assert!(shared_backend.live_records().is_empty());
        assert_eq!(shared_backend.active_interface_count(), 0);

        redeemer.shutdown().await;
    }

    #[tokio::test]
    async fn mdns_sd_backend_reservation_prevents_idle_release_mid_startup() {
        let backend = MdnsSdBackend::with_port(0).with_goodbye_timeout(Duration::from_millis(50));
        let reservation = match backend.reserve_or_open_daemon(42) {
            Ok(reservation) => reservation,
            Err(err) => {
                assert!(
                    !require_native_mdns(),
                    "SHAMAN_REQUIRE_NATIVE_MDNS=1 is set, but MdnsSdBackend failed to open daemon: {err:#}"
                );
                return;
            }
        };
        assert_eq!(backend.active_daemon_count(), 1);

        // While the reservation is held, a concurrent idle check on the same
        // interface must NOT remove or shut down the freshly opened daemon.
        {
            let mut map = backend.daemons.lock().unwrap();
            assert!(
                take_idle_daemon(&mut map, 42).is_none(),
                "reserved daemon must not be treated as idle before commit"
            );
        }
        assert_eq!(backend.active_daemon_count(), 1);

        // Dropping an uncommitted reservation releases the daemon immediately.
        drop(reservation);
        assert_eq!(
            backend.active_daemon_count(),
            0,
            "dropping uncommitted reservation must release idle daemon"
        );
    }

    #[tokio::test]
    async fn live_lan_discovery_triggers_advertiser_rotation_and_browser_eviction_on_wake() {
        use crate::serving::{IdentityKey, ServingController};

        let dir = tempfile::tempdir().unwrap();
        let peer_pin = IdentityMaterial::fresh().fingerprint();

        // Seed a paired Remote before constructing ServingController so its
        // Redeemer loads the Remote on startup.
        let remote_id = IdentityMaterial::fresh();
        let remote_secret = DiscoverySecret::from_bytes([0x71; 32]);
        let _ = seed_remote(dir.path(), "studio", remote_id.fingerprint());

        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        controller
            .adopt(shaman_protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                discovery: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let invite = controller
            .issue_invite(shaman_protocol::IssueInviteRequest::offering(vec![
                Way::Direct(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                    controller.address().unwrap().port(),
                )),
            ]))
            .await
            .unwrap_or_else(|e| panic!("issue invite: {}", e.message));
        let parsed = shaman_pairing::invite_v2::parse_invite_v2(&invite.invite.0).unwrap();
        controller.enroll_test_peer_pin(peer_pin, parsed.token, "peer-a");

        let stored = controller.redeemer().stored_remote("studio").ok().unwrap();
        let seq = controller.redeemer().next_discovery_update_seq();
        controller.redeemer().apply_staged_update_discovery(
            &stored,
            controller.redeemer().identity_epoch(),
            seq,
            &PairingUpdate {
                direct: DirectListenerOffer::Closed,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: Some(remote_secret.clone()),
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
        );

        let scanner = ScriptedLanScanner::new(vec![iface_v4(4, "en0", "192.0.2.10", 24, true)]);
        let backend = FakeMdnsBackend::new();
        let wall_offset_secs = Arc::new(AtomicU64::new(0));
        let base_wall = std::time::SystemTime::now();
        let origin = std::time::Instant::now();
        let wall_offset_for_clock = Arc::clone(&wall_offset_secs);
        let live = LiveLanDiscovery::start_with_parts(
            &controller,
            scanner,
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            LiveLanDiscoveryConfig {
                rotation_interval: Duration::from_secs(3600),
                wake_poll_interval: Duration::from_millis(10),
                wake_jump_threshold: Duration::from_secs(10),
                browser_interface_poll_interval: Duration::from_secs(3600),
                wake_clock: Arc::new(move || {
                    (
                        base_wall
                            + Duration::from_secs(wall_offset_for_clock.load(Ordering::Acquire)),
                        origin.elapsed(),
                    )
                }),
            },
        )
        .await;

        let before_records = live.advertiser.active_records();
        assert_eq!(before_records.len(), 1);
        let before_instance = before_records[0].instance_name.clone();
        let before_target = before_records[0].srv_target.clone();
        let before_net_gen = controller.redeemer().network_generation();
        let before_browse_gen = controller
            .redeemer()
            .lan_discovery_cache()
            .browse_generation();

        // Ingest one pre-sleep candidate and confirm it is cached.
        let pre_inst = DiscoveryInstance::for_announcement(
            &remote_secret,
            &remote_id.fingerprint(),
            shaman_pairing::discovery::DiscoveryNonce::from_bytes([0x31; 16]),
        );
        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: pre_inst.encode(),
                srv_target: "pre.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 50))],
                ttl: Duration::from_secs(120),
            },
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while controller
                .redeemer()
                .fresh_lan_candidates_for(&stored)
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("pre-sleep LAN candidate cached");

        // Simulate a 30-second sleep/wake jump via the injected wall clock.
        wall_offset_secs.store(30, Ordering::Release);

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let records = live.advertiser.active_records();
                if records.len() == 1
                    && records[0].instance_name != before_instance
                    && records[0].srv_target != before_target
                    && controller.redeemer().network_generation() > before_net_gen
                    && controller
                        .redeemer()
                        .lan_discovery_cache()
                        .browse_generation()
                        > before_browse_gen
                    && controller
                        .redeemer()
                        .fresh_lan_candidates_for(&stored)
                        .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("wake jump rotates advertisements and evicts cached LAN candidates");

        live.stop().await;
        controller.shutdown().await;
    }

    /// Simulates Windows standby/hibernation where Rust's `Instant`
    /// (`QueryPerformanceCounter`) advances together with the wall clock
    /// (`wall_elapsed - mono_elapsed == 0`), verifying that `LiveLanDiscovery`
    /// still detects wake and invokes `advertiser.on_wake()`,
    /// `browser.on_wake()`, and `redeemer.note_system_wake()`.
    #[tokio::test]
    async fn live_lan_discovery_triggers_wake_when_wall_and_monotonic_clocks_jump_together_windows()
    {
        use crate::serving::{IdentityKey, ServingController};

        let dir = tempfile::tempdir().unwrap();
        let peer_pin = IdentityMaterial::fresh().fingerprint();
        let remote_id = IdentityMaterial::fresh();
        let remote_secret = DiscoverySecret::from_bytes([0x73; 32]);
        let _ = seed_remote(dir.path(), "studio", remote_id.fingerprint());

        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        controller
            .adopt(shaman_protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                discovery: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let invite = controller
            .issue_invite(shaman_protocol::IssueInviteRequest::offering(vec![
                Way::Direct(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                    controller.address().unwrap().port(),
                )),
            ]))
            .await
            .unwrap_or_else(|e| panic!("issue invite: {}", e.message));
        let parsed = shaman_pairing::invite_v2::parse_invite_v2(&invite.invite.0).unwrap();
        controller.enroll_test_peer_pin(peer_pin, parsed.token, "peer-a");

        let stored = controller.redeemer().stored_remote("studio").ok().unwrap();
        let seq = controller.redeemer().next_discovery_update_seq();
        controller.redeemer().apply_staged_update_discovery(
            &stored,
            controller.redeemer().identity_epoch(),
            seq,
            &PairingUpdate {
                direct: DirectListenerOffer::Closed,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: Some(remote_secret.clone()),
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
        );

        let scanner = ScriptedLanScanner::new(vec![iface_v4(4, "en0", "192.0.2.10", 24, true)]);
        let backend = FakeMdnsBackend::new();
        let shared_offset_secs = Arc::new(AtomicU64::new(0));
        let base_wall = std::time::SystemTime::now();
        let origin = std::time::Instant::now();
        let offset_for_clock = Arc::clone(&shared_offset_secs);
        let live = LiveLanDiscovery::start_with_parts(
            &controller,
            scanner,
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            LiveLanDiscoveryConfig {
                rotation_interval: Duration::from_secs(3600),
                wake_poll_interval: Duration::from_millis(10),
                wake_jump_threshold: Duration::from_secs(10),
                browser_interface_poll_interval: Duration::from_secs(3600),
                wake_clock: Arc::new(move || {
                    let jump = Duration::from_secs(offset_for_clock.load(Ordering::Acquire));
                    let elapsed = origin.elapsed();
                    // Both wall and monotonic advance by the EXACT same jump
                    // (wall_elapsed - mono_elapsed == 0), matching Windows QPC!
                    (base_wall + elapsed + jump, elapsed + jump)
                }),
            },
        )
        .await;

        let before_records = live.advertiser.active_records();
        assert_eq!(before_records.len(), 1);
        let before_instance = before_records[0].instance_name.clone();
        let before_target = before_records[0].srv_target.clone();
        let before_net_gen = controller.redeemer().network_generation();
        let before_browse_gen = controller
            .redeemer()
            .lan_discovery_cache()
            .browse_generation();

        // Ingest one pre-sleep candidate and confirm it is cached (and normal
        // ticks without a sleep jump do NOT trigger false-positive wake).
        let pre_inst = DiscoveryInstance::for_announcement(
            &remote_secret,
            &remote_id.fingerprint(),
            shaman_pairing::discovery::DiscoveryNonce::from_bytes([0x42; 16]),
        );
        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: pre_inst.encode(),
                srv_target: "pre-win.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 50))],
                ttl: Duration::from_secs(120),
            },
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            while controller
                .redeemer()
                .fresh_lan_candidates_for(&stored)
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("pre-sleep LAN candidate cached");

        // Let a couple normal ticks run and confirm no false-positive wake.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(controller.redeemer().network_generation(), before_net_gen);
        assert_eq!(
            controller
                .redeemer()
                .lan_discovery_cache()
                .browse_generation(),
            before_browse_gen
        );
        assert!(
            !controller
                .redeemer()
                .fresh_lan_candidates_for(&stored)
                .is_empty()
        );

        // Simulate a 30-second Windows standby where BOTH wall and monotonic
        // clocks advance together by 30 seconds.
        shared_offset_secs.store(30, Ordering::Release);

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let records = live.advertiser.active_records();
                if records.len() == 1
                    && records[0].instance_name != before_instance
                    && records[0].srv_target != before_target
                    && controller.redeemer().network_generation() > before_net_gen
                    && controller
                        .redeemer()
                        .lan_discovery_cache()
                        .browse_generation()
                        > before_browse_gen
                    && controller
                        .redeemer()
                        .fresh_lan_candidates_for(&stored)
                        .is_empty()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Windows co-advancing clock jump rotates ads and evicts cached LAN candidates");

        live.stop().await;
        controller.shutdown().await;
    }

    #[tokio::test]
    async fn live_lan_discovery_browser_detects_interface_and_prefix_change_while_serving_listener_is_closed()
     {
        use crate::serving::{IdentityKey, ServingController};

        let dir = tempfile::tempdir().unwrap();
        let remote_id = IdentityMaterial::fresh();
        let remote_secret = DiscoverySecret::from_bytes([0x82; 32]);
        let _ = seed_remote(dir.path(), "studio", remote_id.fingerprint());

        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        // Keep serving listener CLOSED (DirectAddressMonitor does not scan!).
        controller
            .adopt(shaman_protocol::ServingSettings {
                enabled: true,
                listener: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            controller
                .direct_addresses_monitor()
                .open_listener()
                .is_none()
        );

        let stored = controller.redeemer().stored_remote("studio").ok().unwrap();
        let seq = controller.redeemer().next_discovery_update_seq();
        controller.redeemer().apply_staged_update_discovery(
            &stored,
            controller.redeemer().identity_epoch(),
            seq,
            &PairingUpdate {
                direct: DirectListenerOffer::Closed,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: Some(remote_secret.clone()),
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
        );

        let scanner = ScriptedLanScanner::new(vec![iface_v4(4, "en0", "192.0.2.10", 24, true)]);
        let backend = FakeMdnsBackend::new();
        let live = LiveLanDiscovery::start_with_parts(
            &controller,
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            LiveLanDiscoveryConfig {
                rotation_interval: Duration::from_secs(3600),
                wake_poll_interval: Duration::from_secs(3600),
                wake_jump_threshold: Duration::from_secs(15),
                browser_interface_poll_interval: Duration::from_millis(15),
                wake_clock: default_wake_clock(),
            },
        )
        .await;

        assert_eq!(live.browser.active_interfaces(), vec![4]);

        // Move the laptop onto a new network/interface (index 9, 198.51.100.0/24)
        // while the serving listener remains CLOSED.
        scanner.set(vec![iface_v4(9, "en1", "198.51.100.12", 24, true)]);
        tokio::time::timeout(Duration::from_secs(2), async {
            while live.browser.active_interfaces() != vec![9] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("browser independently switches to new interface while serving listener is closed");

        // Emit a fresh match on the new interface/prefix and verify it is admitted.
        let new_inst = DiscoveryInstance::for_announcement(
            &remote_secret,
            &remote_id.fingerprint(),
            shaman_pairing::discovery::DiscoveryNonce::from_bytes([0x55; 16]),
        );
        backend.inject_event(
            9,
            BrowseBackendEvent::Resolved {
                interface_index: 9,
                instance_name: new_inst.encode(),
                srv_target: "new.local.".to_owned(),
                tcp_port: 8443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77))],
                ttl: Duration::from_secs(120),
            },
        );
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let candidates = controller.redeemer().fresh_lan_candidates_for(&stored);
                if candidates.iter().any(|c| {
                    c.interface_index == 9
                        && c.tcp_socket_addr()
                            == SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)), 8443)
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("match on new network prefix is admitted while serving listener stays closed");

        live.stop().await;
        controller.shutdown().await;
    }

    #[tokio::test]
    async fn live_lan_discovery_populates_metadata_preserves_surviving_interface_on_single_drop_and_surfaces_disabled_standing()
     {
        use crate::serving::{IdentityKey, ServingController};

        let dir = tempfile::tempdir().unwrap();
        let remote_id = IdentityMaterial::fresh();
        let remote_secret = DiscoverySecret::from_bytes([0x83; 32]);
        let _ = seed_remote(dir.path(), "studio", remote_id.fingerprint());

        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        controller
            .adopt(shaman_protocol::ServingSettings {
                enabled: true,
                listener: false,
                discovery: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let stored = controller.redeemer().stored_remote("studio").ok().unwrap();
        let seq = controller.redeemer().next_discovery_update_seq();
        controller.redeemer().apply_staged_update_discovery(
            &stored,
            controller.redeemer().identity_epoch(),
            seq,
            &PairingUpdate {
                direct: DirectListenerOffer::Closed,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: Some(remote_secret.clone()),
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
        );

        let mut eth = iface_v4(4, "en0", "192.0.2.10", 24, true);
        eth.description = Some("Ethernet".to_owned());
        let mut wifi = iface_v4(9, "en1", "198.51.100.12", 24, true);
        wifi.description = Some("Wi-Fi".to_owned());
        wifi.wifi_name = Some("Studio Wi-Fi".to_owned());

        let scanner = ScriptedLanScanner::new(vec![eth, wifi.clone()]);
        let backend = FakeMdnsBackend::new();
        let live = LiveLanDiscovery::start_with_parts(
            &controller,
            scanner.clone(),
            backend.clone(),
            DirectAddressPolicy::STANDARD,
            LiveLanDiscoveryConfig {
                rotation_interval: Duration::from_secs(3600),
                wake_poll_interval: Duration::from_secs(3600),
                wake_jump_threshold: Duration::from_secs(15),
                browser_interface_poll_interval: Duration::from_millis(15),
                wake_clock: default_wake_clock(),
            },
        )
        .await;

        assert_eq!(live.browser.active_interfaces(), vec![4, 9]);

        let inst_eth = DiscoveryInstance::for_announcement(
            &remote_secret,
            &remote_id.fingerprint(),
            shaman_pairing::discovery::DiscoveryNonce::from_bytes([0x61; 16]),
        );
        let inst_wifi = DiscoveryInstance::for_announcement(
            &remote_secret,
            &remote_id.fingerprint(),
            shaman_pairing::discovery::DiscoveryNonce::from_bytes([0x62; 16]),
        );
        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: inst_eth.encode(),
                srv_target: "eth.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 40))],
                ttl: Duration::from_secs(120),
            },
        );
        backend.inject_event(
            9,
            BrowseBackendEvent::Resolved {
                interface_index: 9,
                instance_name: inst_wifi.encode(),
                srv_target: "wifi.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(198, 51, 100, 40))],
                ttl: Duration::from_secs(120),
            },
        );

        let initial_snap = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 2 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both per-interface groups should be observed");

        assert_eq!(
            initial_snap.standing,
            shaman_protocol::LocalDiscoveryStanding::Active
        );
        let g4 = initial_snap
            .groups
            .iter()
            .find(|g| g.interface_index == 4)
            .unwrap();
        let g9 = initial_snap
            .groups
            .iter()
            .find(|g| g.interface_index == 9)
            .unwrap();
        assert_eq!(g4.interface_description.as_deref(), Some("Ethernet"));
        assert_eq!(g9.interface_description.as_deref(), Some("Wi-Fi"));
        assert_eq!(g9.wifi_name.as_deref(), Some("Studio Wi-Fi"));
        let initial_wifi_continuity = g9.continuity_generation;
        let initial_net_gen = controller.redeemer().network_generation();

        // Unplug Ethernet (index 4) while Wi-Fi (index 9) remains unchanged:
        // - Transport recovery MUST still run (network_generation advances)!
        // - Ethernet is evicted while Wi-Fi preserves its continuity_generation and group!
        scanner.set(vec![wifi.clone()]);
        let after_eth_drop = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 1 && snap.groups[0].interface_index == 9 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("dropping Ethernet must evict only Ethernet and preserve Wi-Fi");

        assert!(
            controller.redeemer().network_generation() > initial_net_gen,
            "partial interface change must still run transport recovery (advance network_generation)"
        );
        assert_eq!(
            after_eth_drop.groups[0].continuity_generation, initial_wifi_continuity,
            "unaffected surviving Wi-Fi interface must keep its per-interface continuity generation"
        );
        assert_eq!(
            after_eth_drop.groups[0].wifi_name.as_deref(),
            Some("Studio Wi-Fi")
        );

        // Per ADR-0120, turning `serving.discovery` off stops advertising only;
        // independent browsing for paired remotes must continue undisturbed.
        controller
            .adopt(shaman_protocol::ServingSettings {
                enabled: true,
                listener: false,
                discovery: false,
                ..Default::default()
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let still_browsing = controller.redeemer().local_discovery_snapshot();
        assert_eq!(
            still_browsing.standing,
            shaman_protocol::LocalDiscoveryStanding::Active,
            "turning serving.discovery off must not stop independent LAN browsing (ADR-0120)"
        );
        assert_eq!(still_browsing.groups.len(), 1);
        assert_eq!(still_browsing.groups[0].interface_index, 9);

        // Single-interface roam: Wi-Fi switches prefix while Ethernet stays up (re-add Ethernet
        // first, then roam Wi-Fi to a new prefix): Ethernet keeps its continuity_generation,
        // while roamed Wi-Fi gets a brand-new continuity_generation!
        let mut eth_back = iface_v4(4, "en0", "192.0.2.10", 24, true);
        eth_back.description = Some("Ethernet".to_owned());
        scanner.set(vec![eth_back.clone(), wifi]);
        tokio::time::timeout(Duration::from_secs(2), async {
            while live.browser.active_interfaces() != vec![4, 9] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Ethernet should resume browsing");
        backend.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: inst_eth.encode(),
                srv_target: "eth.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 40))],
                ttl: Duration::from_secs(120),
            },
        );
        let before_wifi_roam = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 2 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both groups present before Wi-Fi roam");
        let eth_continuity_before = before_wifi_roam
            .groups
            .iter()
            .find(|g| g.interface_index == 4)
            .unwrap()
            .continuity_generation;

        // Now Wi-Fi roams to a different prefix (203.0.113.0/24) while Ethernet is unchanged.
        let mut wifi_roamed = iface_v4(9, "en1", "203.0.113.12", 24, true);
        wifi_roamed.description = Some("Wi-Fi".to_owned());
        wifi_roamed.wifi_name = Some("Coffee Shop".to_owned());
        scanner.set(vec![eth_back, wifi_roamed]);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 1 && snap.groups[0].interface_index == 4 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("roamed Wi-Fi must be evicted while Ethernet survives");
        backend.inject_event(
            9,
            BrowseBackendEvent::Resolved {
                interface_index: 9,
                instance_name: inst_wifi.encode(),
                srv_target: "wifi-roamed.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 40))],
                ttl: Duration::from_secs(120),
            },
        );
        let after_wifi_roam = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 2 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("roamed Wi-Fi should be observed on its new network");
        let eth_after = after_wifi_roam
            .groups
            .iter()
            .find(|g| g.interface_index == 4)
            .unwrap();
        let wifi_after = after_wifi_roam
            .groups
            .iter()
            .find(|g| g.interface_index == 9)
            .unwrap();
        assert_eq!(
            eth_after.continuity_generation, eth_continuity_before,
            "unchanged Ethernet must keep its continuity generation across Wi-Fi roam"
        );
        assert!(
            wifi_after.continuity_generation > initial_wifi_continuity,
            "roamed Wi-Fi must receive a new per-interface continuity generation"
        );

        live.stop().await;
        controller.shutdown().await;
    }

    #[tokio::test]
    async fn live_lan_discovery_surfaces_os_permission_denial_from_mdns_error_and_recovers_on_wake()
    {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::serving::{IdentityKey, ServingController};

        struct DenyingMdnsBackend {
            inner: Arc<FakeMdnsBackend>,
            deny_browse: Arc<AtomicBool>,
        }

        impl MdnsBackend for DenyingMdnsBackend {
            fn register_interface(&self, record: &AdvertisedLanRecord) -> Result<()> {
                self.inner.register_interface(record)
            }

            fn unregister_interface(
                &self,
                interface_index: u32,
                fullname: String,
            ) -> BoxFuture<'static, Result<()>> {
                self.inner.unregister_interface(interface_index, fullname)
            }

            fn start_browse_interface(
                &self,
                interface: &DiscoveryInterface,
                service_type: &str,
            ) -> Result<mpsc::UnboundedReceiver<BrowseBackendEvent>> {
                if self.deny_browse.load(Ordering::Acquire) {
                    // Matches mdns-sd 0.23 flattened `Error::Msg(String)` format.
                    anyhow::bail!(
                        "mdns-sd browse failed on {}: Operation not permitted (EPERM)",
                        interface.name
                    );
                }
                self.inner.start_browse_interface(interface, service_type)
            }

            fn stop_browse_interface(
                &self,
                interface_index: u32,
                service_type: String,
            ) -> BoxFuture<'static, ()> {
                self.inner
                    .stop_browse_interface(interface_index, service_type)
            }

            fn unregister_interface_nowait(&self, interface_index: u32, fullname: &str) {
                self.inner
                    .unregister_interface_nowait(interface_index, fullname);
            }

            fn stop_browse_interface_nowait(&self, interface_index: u32, service_type: &str) {
                self.inner
                    .stop_browse_interface_nowait(interface_index, service_type);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let remote_id = IdentityMaterial::fresh();
        let remote_secret = DiscoverySecret::from_bytes([0x84; 32]);
        let _ = seed_remote(dir.path(), "studio", remote_id.fingerprint());

        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        let stored = controller.redeemer().stored_remote("studio").ok().unwrap();
        let seq = controller.redeemer().next_discovery_update_seq();
        controller.redeemer().apply_staged_update_discovery(
            &stored,
            controller.redeemer().identity_epoch(),
            seq,
            &PairingUpdate {
                direct: DirectListenerOffer::Closed,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: Some(remote_secret.clone()),
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
        );

        let scanner = ScriptedLanScanner::new(vec![iface_v4(4, "en0", "192.0.2.10", 24, true)]);
        let inner = FakeMdnsBackend::new();
        let deny_browse = Arc::new(AtomicBool::new(true));
        let backend: Arc<dyn MdnsBackend> = Arc::new(DenyingMdnsBackend {
            inner: Arc::clone(&inner),
            deny_browse: Arc::clone(&deny_browse),
        });

        let live = LiveLanDiscovery::start_with_parts(
            &controller,
            scanner,
            backend,
            DirectAddressPolicy::STANDARD,
            LiveLanDiscoveryConfig {
                rotation_interval: Duration::from_secs(3600),
                wake_poll_interval: Duration::from_secs(3600),
                wake_jump_threshold: Duration::from_secs(15),
                browser_interface_poll_interval: Duration::from_secs(3600),
                wake_clock: default_wake_clock(),
            },
        )
        .await;

        let denied_snap = controller.redeemer().local_discovery_snapshot();
        assert_eq!(
            denied_snap.standing,
            shaman_protocol::LocalDiscoveryStanding::DeniedOrDisabled,
            "flattened mdns-sd EPERM error must surface DeniedOrDisabled"
        );
        assert!(denied_snap.groups.is_empty());
        assert!(
            controller
                .redeemer()
                .lan_discovery_cache()
                .is_policy_enabled(),
            "OS permission denial must not overwrite user policy"
        );

        // User grants permission and system wakes: browser retries, succeeds, clears OS denial,
        // and admits fresh announcements.
        deny_browse.store(false, Ordering::Release);
        live.browser.on_wake().await;
        assert_eq!(live.browser.active_interfaces(), vec![4]);
        assert_eq!(
            controller.redeemer().local_discovery_snapshot().standing,
            shaman_protocol::LocalDiscoveryStanding::Active
        );

        let inst = DiscoveryInstance::for_announcement(
            &remote_secret,
            &remote_id.fingerprint(),
            shaman_pairing::discovery::DiscoveryNonce::from_bytes([0x65; 16]),
        );
        inner.inject_event(
            4,
            BrowseBackendEvent::Resolved {
                interface_index: 4,
                instance_name: inst.encode(),
                srv_target: "recovered.local.".to_owned(),
                tcp_port: 7443,
                txt_properties: vec![],
                addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 40))],
                ttl: Duration::from_secs(120),
            },
        );
        let recovered = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 1 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fresh discovery should succeed after OS permission recovery on wake");
        assert_eq!(recovered.groups[0].interface_index, 4);

        live.stop().await;
        controller.shutdown().await;
    }

    #[test]
    fn linux_proc_gateway_parser_extracts_valid_gateway_and_flags_ambiguity() {
        fn build_rtm_newneigh(ifindex: i32, state: u16, ip: [u8; 4], mac: [u8; 6]) -> Vec<u8> {
            const RTM_NEWNEIGH: u16 = 28;
            const AF_INET_U8: u8 = 2;
            const NDA_DST: u16 = 1;
            const NDA_LLADDR: u16 = 2;

            // NDA_DST: 4-byte header + 4-byte IPv4 = 8 bytes (already 4-byte aligned)
            // NDA_LLADDR: 4-byte header + 6-byte MAC = 10 bytes, padded to 12 bytes
            let total_len: u32 = 16 + 12 + 8 + 12;
            let mut msg = vec![0u8; total_len as usize];
            msg[0..4].copy_from_slice(&total_len.to_ne_bytes());
            msg[4..6].copy_from_slice(&RTM_NEWNEIGH.to_ne_bytes());
            msg[16] = AF_INET_U8;
            msg[20..24].copy_from_slice(&ifindex.to_ne_bytes());
            msg[24..26].copy_from_slice(&state.to_ne_bytes());

            // NDA_DST attribute at offset 28
            msg[28..30].copy_from_slice(&8u16.to_ne_bytes());
            msg[30..32].copy_from_slice(&NDA_DST.to_ne_bytes());
            msg[32..36].copy_from_slice(&ip);

            // NDA_LLADDR attribute at offset 36
            msg[36..38].copy_from_slice(&10u16.to_ne_bytes());
            msg[38..40].copy_from_slice(&NDA_LLADDR.to_ne_bytes());
            msg[40..46].copy_from_slice(&mac);
            msg
        }

        const NUD_REACHABLE: u16 = 0x02;
        const NUD_STALE: u16 = 0x04;
        const NUD_DELAY: u16 = 0x08;

        let gw1 = format!("{:08X}", u32::from_ne_bytes([192, 168, 10, 1]));
        let gw2 = format!("{:08X}", u32::from_ne_bytes([192, 168, 10, 2]));
        let route = format!(
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
             eth0\t00000000\t{gw1}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
             wlan0\t00000000\t{gw1}\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
             eth1\t00000000\t{gw1}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
             eth1\t00000000\t{gw2}\t0003\t0\t0\t200\t00000000\t0\t0\t0\n\
             eth2\t00000000\t{gw1}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
             eth3\t00000000\t{gw1}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n"
        );
        let routes = parse_linux_proc_net_route(&route);

        let mut neigh_stream = Vec::new();
        // eth0 (ifindex 4): NUD_REACHABLE -> accepted as fresh
        neigh_stream.extend(build_rtm_newneigh(
            4,
            NUD_REACHABLE,
            [192, 168, 10, 1],
            [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
        ));
        // wlan0 (ifindex 9): NUD_REACHABLE -> accepted as fresh
        neigh_stream.extend(build_rtm_newneigh(
            9,
            NUD_REACHABLE,
            [192, 168, 10, 1],
            [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
        ));
        // eth2 (ifindex 12): NUD_STALE -> MUST NOT be accepted as fresh corroboration
        neigh_stream.extend(build_rtm_newneigh(
            12,
            NUD_STALE,
            [192, 168, 10, 1],
            [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
        ));
        // eth3 (ifindex 13): NUD_DELAY -> MUST NOT be accepted as fresh corroboration
        neigh_stream.extend(build_rtm_newneigh(
            13,
            NUD_DELAY,
            [192, 168, 10, 1],
            [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
        ));

        let mut neighbors = HashMap::new();
        assert!(!parse_linux_rtnetlink_neigh_messages(
            &neigh_stream,
            &mut neighbors
        ));

        let eth0 = combine_linux_gateway_evidence_for_iface(&routes, &neighbors, "eth0", 4);
        assert_eq!(
            eth0,
            Some(PassiveGatewaySample {
                gateway_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 10, 1)),
                gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
                ambiguous: false,
            })
        );
        assert_eq!(
            combine_linux_gateway_evidence_for_iface(&routes, &neighbors, "wlan0", 9),
            eth0
        );
        assert!(
            combine_linux_gateway_evidence_for_iface(&routes, &neighbors, "eth1", 11)
                .is_some_and(|sample| sample.ambiguous),
            "multiple distinct default gateways on one interface must be flagged ambiguous"
        );
        assert_eq!(
            combine_linux_gateway_evidence_for_iface(&routes, &neighbors, "eth2", 12),
            None,
            "NUD_STALE neighbor entries must NOT be accepted as fresh corroboration"
        );
        assert_eq!(
            combine_linux_gateway_evidence_for_iface(&routes, &neighbors, "eth3", 13),
            None,
            "NUD_DELAY neighbor entries must NOT be accepted as fresh corroboration"
        );
    }

    #[tokio::test]
    async fn live_lan_discovery_correlation_feeds_refreshes_on_stable_network_and_splits_on_gateway_change()
     {
        use crate::serving::{IdentityKey, ServingController};

        let dir = tempfile::tempdir().unwrap();
        let remote_id = IdentityMaterial::fresh();
        let remote_secret = DiscoverySecret::from_bytes([0x91; 32]);
        let _ = seed_remote(dir.path(), "studio", remote_id.fingerprint());

        let controller = ServingController::for_tests(
            dir.path(),
            IdentityKey::new(dir.path()),
            "http://127.0.0.1:9",
        );
        controller
            .redeemer()
            .lan_discovery_cache()
            .set_correlation_policy(shaman_pairing::CrossInterfaceCorrelationPolicy::enabled());
        let stored = controller.redeemer().stored_remote("studio").ok().unwrap();
        let seq = controller.redeemer().next_discovery_update_seq();
        controller.redeemer().apply_staged_update_discovery(
            &stored,
            controller.redeemer().identity_epoch(),
            seq,
            &PairingUpdate {
                direct: DirectListenerOffer::Closed,
                relays: vec![],
                offer: None,
                grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
                discovery_secret: Some(remote_secret.clone()),
                transport_support: TransportSupport::empty(),
                network_sharing: None,
            },
        );

        let gw_same = PassiveGatewaySample {
            gateway_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 10, 1)),
            gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
            ambiguous: false,
        };
        let mut eth = iface_v4(4, "eth0", "192.168.10.10", 24, true);
        eth.kind = LocalDiscoveryInterfaceKind::PhysicalEthernet;
        eth.gateway_evidence = Some(gw_same.clone());
        let mut wifi = iface_v4(9, "wlan0", "192.168.10.11", 24, true);
        wifi.kind = LocalDiscoveryInterfaceKind::PhysicalWifi;
        wifi.gateway_evidence = Some(gw_same);

        let scanner = ScriptedLanScanner::new(vec![eth.clone(), wifi.clone()]);
        let backend = FakeMdnsBackend::new();
        let live = LiveLanDiscovery::start_with_parts(
            &controller,
            Arc::clone(&scanner) as Arc<dyn LanInterfaceScanner>,
            Arc::clone(&backend) as Arc<dyn MdnsBackend>,
            DirectAddressPolicy::STANDARD,
            LiveLanDiscoveryConfig {
                rotation_interval: Duration::from_secs(3600),
                wake_poll_interval: Duration::from_secs(3600),
                wake_jump_threshold: Duration::from_secs(15),
                browser_interface_poll_interval: Duration::from_millis(25),
                wake_clock: default_wake_clock(),
            },
        )
        .await;

        let nonce = DiscoveryNonce::from_bytes([0x5a; 16]);
        let inst =
            DiscoveryInstance::for_announcement(&remote_secret, &remote_id.fingerprint(), nonce);
        for iface_idx in [4u32, 9u32] {
            backend.inject_event(
                iface_idx,
                BrowseBackendEvent::Resolved {
                    interface_index: iface_idx,
                    instance_name: inst.encode(),
                    srv_target: "studio.local.".to_owned(),
                    tcp_port: 7443,
                    txt_properties: vec![],
                    addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 10, 42))],
                    ttl: Duration::from_secs(120),
                },
            );
        }

        // 1. Initial sync feeds passive interface kind + gateway evidence -> inferred group forms.
        let initial = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.inferred_groups.len() == 1 {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("sync should feed passive correlation evidence through to an inferred merge");
        assert_eq!(initial.inferred_groups[0].interface_indices, vec![4, 9]);
        let gen_before = initial.browse_generation;

        // 2. Stable-network poll tick refreshes passive corroboration without bumping browse_generation.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let refreshed = controller.redeemer().local_discovery_snapshot();
        assert_eq!(refreshed.browse_generation, gen_before);
        assert_eq!(refreshed.inferred_groups.len(), 1);
        assert!(
            refreshed.inferred_groups[0].corroboration_age_ms < 60,
            "stable-network poll tick must refresh corroboration age (got {} ms)",
            refreshed.inferred_groups[0].corroboration_age_ms
        );

        // 3. Gateway MAC changes on Wi-Fi behind the exact same unchanged prefixes:
        //    next poll tick detects it and splits immediately without restarting browsers.
        let mut wifi_changed_gw = wifi;
        wifi_changed_gw.gateway_evidence = Some(PassiveGatewaySample {
            gateway_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 10, 1)),
            gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x99],
            ambiguous: false,
        });
        scanner.set(vec![eth, wifi_changed_gw]);

        let split = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snap = controller.redeemer().local_discovery_snapshot();
                if snap.groups.len() == 2 && snap.inferred_groups.is_empty() {
                    return snap;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("gateway change behind unchanged prefixes must split promptly on poll tick");
        assert_eq!(split.browse_generation, gen_before);

        live.stop().await;
        controller.shutdown().await;
    }
}
