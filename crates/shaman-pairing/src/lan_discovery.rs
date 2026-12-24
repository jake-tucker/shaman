//! Shared LAN discovery TXT `q` codec, interface-confined on-link validation,
//! and memory-only candidate cache (Spec #1168, ADR-0120, #1174, #1175).
//!
//! Shared by both desktop platforms (fed by `shaman-server`'s `mdns-sd`
//! adapter) and iOS (`shaman-thin-client` fed by Swift `NWBrowser` +
//! `DNSServiceResolve` + `DNSServiceGetAddrInfo` over UniFFI).
//!
//! Invariants:
//! - Strictly memory-only: candidates never serialize to `remotes.json` or any
//!   other file on disk.
//! - Admits ONLY matched paired-remote announcements (verified via
//!   [`crate::Redeemer::match_discovery_instance`] with private
//!   [`crate::discovery::DiscoverySecret`], never by fingerprint alone) whose
//!   addresses are eligible under [`DirectAddressPolicy`], provably on-link for
//!   the receiving [`DiscoveryInterface`], and NOT intercepted by
//!   [`DirectProxies`].
//! - Keys candidates by `(interface_index, ip, ports)` so overlapping subnets
//!   across distinct interfaces (e.g. `192.168.1.0/24` on two NICs) stay
//!   strictly isolated while duplicate announcements on the same interface
//!   coalesce without re-triggering probes.
//! - Fences callbacks by monotonic `browse_generation` and evicts immediately
//!   on TTL expiry, system wake, network/interface change, policy change,
//!   goodbye (`ServiceRemoved`), remote removal/revocation/re-pair/secret
//!   rotation, or local identity replacement.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
    num::NonZeroU16,
    sync::Mutex as StdMutex,
    time::Duration,
};

use shaman_identity::Fingerprint;
use shaman_protocol::{
    LocalDiscoveryAssociation, LocalDiscoveryCorroborationKind, LocalDiscoveryInferredGroup,
    LocalDiscoveryInterfaceGroup, LocalDiscoveryInterfaceKind, LocalDiscoveryPlatformSupport,
    LocalDiscoverySnapshot, LocalDiscoveryStanding,
};

use crate::{
    DirectAddressPolicy, DirectPorts, DirectProxies, MatchedRemoteDiscovery, redeemer::PairingKey,
};

/// DNS-SD TXT attribute key carrying the optional QUIC UDP port hint
/// (ADR-0120). Absent in Phase 1 until QUIC opens; readers always parse it
/// optionally and ignore malformed or unknown TXT attributes cleanly.
pub const DISCOVERY_QUIC_TXT_KEY: &str = "q";

/// Maximum TTL honoured for a cached LAN discovery candidate (35 minutes,
/// covering Shaman's 30-minute per-interface announcement rotation window plus
/// grace; injectable in tests).
///
/// Freshness contract:
/// - Desktop `mdns-sd` refreshes unchanged live records internally per RFC 6762
///   without re-emitting `ServiceResolved`, and emits `ServiceRemoved` on real
///   DNS TTL expiry or goodbye. Passing a 35-minute upper TTL ensures live
///   `mdns-sd` candidates do not vanish prematurely at 120 s between 30-minute
///   rotations while still bounding lifetime if a removal event is ever missed.
/// - Callers with shorter explicit record TTLs (e.g. iOS `#1175` or tests)
///   still expire strictly at `observed_at + observed.ttl.clamp(min_ttl, max_ttl)`.
/// - All candidates are evicted immediately on `ServiceRemoved`/goodbye, wake,
///   network/interface/policy change, remote removal/revocation/re-pair/secret
///   rotation, or local identity replacement regardless of remaining TTL.
pub const DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL: Duration = Duration::from_secs(35 * 60);

/// Minimum non-zero TTL floor for a cached LAN discovery candidate (injectable
/// in tests).
pub const DEFAULT_DISCOVERY_CANDIDATE_MIN_TTL: Duration = Duration::from_secs(1);

/// Maximum cached ephemeral LAN candidates retained per paired Remote.
pub const MAX_CACHED_LAN_CANDIDATES_PER_REMOTE: usize = 32;

/// Maximum cached ephemeral LAN candidates retained across all paired Remotes.
pub const MAX_CACHED_LAN_CANDIDATES_TOTAL: usize = 256;

/// Parses the optional QUIC UDP port (`q=<nonzero u16>`) from DNS-SD TXT
/// `(key, value)` entries (ADR-0120, RFC 6763 §6.4).
///
/// Rules:
/// - Key comparison is ASCII case-insensitive (`"q"` / `"Q"`).
/// - Per RFC 6763 §6.4, only the first occurrence of `"q"` is inspected;
///   subsequent duplicates and unknown keys are ignored cleanly.
/// - Value must be strict unpadded ASCII decimal in `1..=65535` with no
///   leading zeros, no whitespace, and no sign.
/// - Missing, empty, non-UTF-8, zero, out-of-range, or malformed `"q"` returns
///   `None` without failing the announcement (leaving TCP fully usable).
pub fn parse_discovery_txt_quic_port<'a>(
    entries: impl IntoIterator<Item = (&'a str, Option<&'a [u8]>)>,
) -> Option<NonZeroU16> {
    for (key, value) in entries {
        if !key.eq_ignore_ascii_case(DISCOVERY_QUIC_TXT_KEY) {
            continue;
        }
        let raw = value?;
        let text = std::str::from_utf8(raw).ok()?;
        return parse_strict_nonzero_port(text);
    }
    None
}

/// Formats DNS-SD TXT properties for an announcement.
///
/// In Phase 1, `udp_port` is always `None` so an empty TXT list is emitted
/// (zero `q` hint and zero identifying metadata). When QUIC opens in Phase 2,
/// `Some(port)` emits solely `("q", "<port>")`.
pub fn format_discovery_txt_records(udp_port: Option<NonZeroU16>) -> Vec<(String, String)> {
    match udp_port {
        Some(port) => vec![(DISCOVERY_QUIC_TXT_KEY.to_owned(), port.get().to_string())],
        None => Vec::new(),
    }
}

fn parse_strict_nonzero_port(text: &str) -> Option<NonZeroU16> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > 5 || bytes[0] == b'0' {
        return None;
    }
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let parsed: u16 = text.parse().ok()?;
    NonZeroU16::new(parsed)
}

/// An on-link IPv4 or IPv6 subnet prefix assigned to a local network interface,
/// used to verify that a discovered candidate address is genuinely on-link on
/// the receiving interface.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum IpPrefix {
    V4 { network: Ipv4Addr, prefix_len: u8 },
    V6 { network: Ipv6Addr, prefix_len: u8 },
}

impl IpPrefix {
    /// Constructs a canonical IPv4 on-link prefix (`1..=32`, rejecting `/0`
    /// default routes so off-link Internet targets are never treated as
    /// on-link).
    pub fn v4(ip: Ipv4Addr, prefix_len: u8) -> Option<Self> {
        if prefix_len == 0 || prefix_len > 32 {
            return None;
        }
        let mask = u32::MAX << (32 - prefix_len);
        let network = Ipv4Addr::from(u32::from(ip) & mask);
        Some(Self::V4 {
            network,
            prefix_len,
        })
    }

    /// Constructs a canonical IPv6 on-link prefix (`1..=128`, rejecting `/0`
    /// default routes).
    pub fn v6(ip: Ipv6Addr, prefix_len: u8) -> Option<Self> {
        if prefix_len == 0 || prefix_len > 128 {
            return None;
        }
        let mask = u128::MAX << (128 - prefix_len);
        let network = Ipv6Addr::from(u128::from(ip) & mask);
        Some(Self::V6 {
            network,
            prefix_len,
        })
    }

    /// Constructs a canonical IPv4 on-link prefix from an address and OS
    /// subnet mask, rejecting `/0` and non-contiguous masks.
    pub fn from_v4_netmask(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Self> {
        let mask = u32::from(netmask);
        let ones = mask.leading_ones();
        if ones == 0 || mask.trailing_zeros() + ones != 32 {
            return None;
        }
        Self::v4(ip, ones as u8)
    }

    /// Constructs a canonical IPv6 on-link prefix from an address and OS
    /// subnet mask, rejecting `/0` and non-contiguous masks.
    pub fn from_v6_netmask(ip: Ipv6Addr, netmask: Ipv6Addr) -> Option<Self> {
        let mask = u128::from(netmask);
        let ones = mask.leading_ones();
        if ones == 0 || mask.trailing_zeros() + ones != 128 {
            return None;
        }
        Self::v6(ip, ones as u8)
    }

    /// Whether normalized `ip` lies within this on-link prefix.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip.to_canonical()) {
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                IpAddr::V4(v4),
            ) => {
                let mask = u32::MAX << (32 - prefix_len);
                (u32::from(v4) & mask) == u32::from(network)
            }
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                IpAddr::V6(v6),
            ) => {
                let mask = u128::MAX << (128 - prefix_len);
                (u128::from(v6) & mask) == u128::from(network)
            }
            _ => false,
        }
    }
}

/// The receiving local network interface on which an mDNS/Bonjour service was
/// observed, together with its on-link prefixes for confinement verification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryInterface {
    /// Nonzero OS interface index (`0` is treated as uncertain confinement).
    pub index: u32,
    /// Non-empty OS interface name (e.g. `en0`, `eth0`, `Ethernet`).
    pub name: String,
    /// On-link IPv4/IPv6 prefixes configured on this interface. An empty list
    /// means on-link confinement cannot be established and candidates are
    /// rejected.
    pub on_link_prefixes: Vec<IpPrefix>,
}

impl DiscoveryInterface {
    /// Whether this interface has sufficient metadata to enforce on-link and
    /// socket-level confinement.
    pub fn is_confined(&self) -> bool {
        self.index != 0 && !self.name.is_empty() && !self.on_link_prefixes.is_empty()
    }

    /// Whether normalized `ip` is provably on-link for this interface.
    pub fn contains_on_link(&self, ip: IpAddr) -> bool {
        self.is_confined()
            && self
                .on_link_prefixes
                .iter()
                .any(|prefix| prefix.contains(ip))
    }
}

/// One resolved `_shaman._tcp.local.` observation delivered by a desktop
/// `mdns-sd` adapter, a fake discovery source in tests, or iOS Swift Bonjour
/// over UniFFI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedLanService {
    /// Unescaped 53-byte DNS-SD instance label `<b32(nonce)>-<b32(tag)>`.
    pub instance_name: String,
    /// Resolved SRV TCP port (must be nonzero).
    pub tcp_port: u16,
    /// Optional QUIC UDP port parsed from TXT `q` (`None` when absent or
    /// malformed).
    pub udp_port: Option<NonZeroU16>,
    /// Candidate IP addresses resolved on `interface`.
    pub addresses: Vec<IpAddr>,
    /// Receiving interface metadata and on-link prefixes.
    pub interface: DiscoveryInterface,
    /// Record TTL (`Duration::ZERO` is treated as a goodbye withdrawal).
    pub ttl: Duration,
    /// Browse generation captured when the browser/callback started, fencing
    /// late callbacks across wake, network/policy change, or restart.
    pub browse_generation: u64,
}

/// Interface-scoped canonical deduplication key for a cached LAN candidate.
///
/// Includes `interface_index` so identical IP addresses on overlapping subnets
/// across distinct interfaces (e.g. `192.168.1.42` on both `en0` and `en1`)
/// stay strictly isolated, while duplicate announcements on the same interface
/// coalesce cleanly.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiscoveryCandidateKey {
    pub interface_index: u32,
    pub ip: IpAddr,
    pub ports: DirectPorts,
}

impl DiscoveryCandidateKey {
    pub fn new(interface_index: u32, ip: IpAddr, ports: DirectPorts) -> Self {
        Self {
            interface_index,
            ip: ip.to_canonical(),
            ports,
        }
    }

    /// Canonical TCP socket address for this candidate (never carries an IPv6
    /// scope_id; interface confinement is enforced separately via socket
    /// options).
    pub fn tcp_socket_addr(&self) -> SocketAddr {
        match self.ip {
            IpAddr::V4(v4) => SocketAddr::V4(SocketAddrV4::new(v4, self.ports.tcp.get())),
            IpAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(v6, self.ports.tcp.get(), 0, 0)),
        }
    }
}

/// One admitted, memory-only, interface-confined LAN discovery candidate for a
/// paired Remote.
///
/// Intentionally does NOT implement `Serialize` or `Deserialize`: discovered
/// LAN endpoints are never persisted to `remotes.json` or anywhere on disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LanDiscoveryCandidate {
    pub remote_name: String,
    pub server_pin: Fingerprint,
    pub pairing_generation: u64,
    pub interface_index: u32,
    pub interface_name: String,
    pub ip: IpAddr,
    pub ports: DirectPorts,
    pub observed_at: tokio::time::Instant,
    pub expires_at: tokio::time::Instant,
    pub browse_generation: u64,
    /// Lowercased instance label that advertised this candidate on
    /// `interface_index` (used to process mDNS goodbye removals).
    pub instance_name: String,
}

impl LanDiscoveryCandidate {
    /// Interface-scoped deduplication key.
    pub fn key(&self) -> DiscoveryCandidateKey {
        DiscoveryCandidateKey::new(self.interface_index, self.ip, self.ports)
    }

    /// Canonical TCP socket address (always normalized, never carrying an IPv6
    /// interface scope_id).
    pub fn tcp_socket_addr(&self) -> SocketAddr {
        self.key().tcp_socket_addr()
    }

    /// Whether this candidate is still fresh at `now`.
    pub fn is_fresh(&self, now: tokio::time::Instant) -> bool {
        now < self.expires_at
    }
}

/// Why an [`ObservedLanService`] was rejected whole before admitting any
/// candidates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LanCandidateRejection {
    /// LAN discovery policy is disabled or denied.
    PolicyDisabled,
    /// Callback arrived from an older superseded browse generation.
    StaleBrowseGeneration,
    /// Announcement carried port 0.
    ZeroPort,
    /// Receiving interface index, name, or on-link prefixes were missing.
    UncertainConfinement,
    /// Announcement did not match any committed paired Remote's discovery
    /// secret.
    UnmatchedInstance,
    /// Every resolved address was ineligible, off-link, or intercepted by an
    /// HTTP proxy.
    NoEligibleOnLinkAddresses,
}

/// Result of ingesting one [`ObservedLanService`] into [`LanDiscoveryCache`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LanDiscoveryIngestOutcome {
    /// Number of `(remote, candidate)` entries admitted or refreshed.
    pub admitted: usize,
    /// Remotes whose cached candidate set genuinely changed (new candidate
    /// added or replaced — NOT duplicate refreshes of an already-cached key).
    pub changed_remotes: Vec<(String, Fingerprint, u64)>,
    /// Number of addresses skipped because an HTTP proxy would intercept them.
    pub skipped_proxy: usize,
    /// Number of addresses skipped because they were ineligible under
    /// [`DirectAddressPolicy`] or not on-link for the receiving interface.
    pub skipped_ineligible_or_off_link: usize,
    /// Whole-observation rejection reason when nothing could be admitted.
    pub rejected: Option<LanCandidateRejection>,
}

/// Passively available human-readable metadata for one receiving interface
/// (never obtained via OS permission prompts or subprocesses; `#1286`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiscoveryInterfaceMetadata {
    /// Human-readable interface description, when passively known.
    pub description: Option<String>,
    /// Already available Wi-Fi network name (SSID), when passively known
    /// without prompting for permission.
    pub wifi_name: Option<String>,
}

/// Platform enablement policy for cross-interface Ethernet + Wi-Fi discovery
/// grouping (`#1287`, `#1273`).
///
/// Production builds default to [`Self::for_current_platform`], which keeps
/// cross-interface merging disabled (`PendingHardwareVerification` on desktop
/// platforms and `Unsupported` on iOS) until corroborated installed-hardware
/// examples are recorded for each platform, while keeping separate
/// per-interface groups fully usable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrossInterfaceCorrelationPolicy {
    pub support: LocalDiscoveryPlatformSupport,
}

impl Default for CrossInterfaceCorrelationPolicy {
    fn default() -> Self {
        Self::for_current_platform()
    }
}

impl CrossInterfaceCorrelationPolicy {
    /// Default policy for the current build target (`#1287`, `#1273`).
    pub const fn for_current_platform() -> Self {
        #[cfg(target_os = "linux")]
        {
            // Linux has a passive physical-interface and rtnetlink
            // `NUD_REACHABLE` gateway collector implemented; merging stays
            // disabled until corroborated installed-hardware examples are
            // recorded (#1287).
            Self::pending_hardware_verification()
        }
        #[cfg(not(target_os = "linux"))]
        {
            // Windows, macOS, and iOS do not yet supply an implemented passive
            // independent-corroboration collector (Windows/macOS collector
            // pending; no equivalent established on iPhone per #1273).
            Self::unsupported()
        }
    }

    /// Enables pairwise Ethernet + Wi-Fi correlation (used in tests and once
    /// installed-hardware corroboration is recorded for a platform).
    pub const fn enabled() -> Self {
        Self {
            support: LocalDiscoveryPlatformSupport::Enabled,
        }
    }

    /// Keeps per-interface groups separate while recording that cross-interface
    /// merging awaits corroborated installed-hardware verification.
    pub const fn pending_hardware_verification() -> Self {
        Self {
            support: LocalDiscoveryPlatformSupport::PendingHardwareVerification,
        }
    }

    /// Keeps per-interface groups separate because the platform supplies no
    /// independent corroboration signal.
    pub const fn unsupported() -> Self {
        Self {
            support: LocalDiscoveryPlatformSupport::Unsupported,
        }
    }
}

/// Fresh, unambiguous passive gateway IP and link-layer (MAC) evidence on one
/// receiving interface (`#1287`, `#1273`). Strictly memory-only; never
/// serialized or exposed in protocol snapshots, logs, or diagnostic copies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatewayLinkLayerEvidence {
    pub gateway_ip: IpAddr,
    pub gateway_mac: [u8; 6],
    pub observed_at: tokio::time::Instant,
    pub expires_at: tokio::time::Instant,
    /// `true` when the OS routing/neighbour table reported multiple competing
    /// default gateways or conflicting/incomplete link-layer entries on this
    /// interface; forces correlation to fail closed.
    pub ambiguous: bool,
}

impl GatewayLinkLayerEvidence {
    /// Returns `true` for a non-zero, non-broadcast, unicast IEEE 802 MAC
    /// address.
    pub const fn is_valid_unicast_mac(mac: [u8; 6]) -> bool {
        let all_zero =
            mac[0] == 0 && mac[1] == 0 && mac[2] == 0 && mac[3] == 0 && mac[4] == 0 && mac[5] == 0;
        let all_ff = mac[0] == 0xff
            && mac[1] == 0xff
            && mac[2] == 0xff
            && mac[3] == 0xff
            && mac[4] == 0xff
            && mac[5] == 0xff;
        let multicast = (mac[0] & 0x01) != 0;
        !all_zero && !all_ff && !multicast
    }

    /// Whether this gateway evidence is fresh at `now`, unambiguous, and
    /// carries a valid unicast link-layer address.
    pub fn is_usable(&self, now: tokio::time::Instant) -> bool {
        !self.ambiguous && now < self.expires_at && Self::is_valid_unicast_mac(self.gateway_mac)
    }

    /// Whether this gateway sample is still within its validity window at `now`.
    pub fn is_fresh(&self, now: tokio::time::Instant) -> bool {
        now < self.expires_at
    }
}

/// Fresh OS identified-network evidence covering one receiving adapter (e.g.
/// Windows Network List Manager network ID; `#1287`, `#1273`). Strictly
/// memory-only; `network_id` is never serialized or exposed to the UI or logs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdentifiedNetworkEvidence {
    pub network_id: String,
    pub observed_at: tokio::time::Instant,
    pub expires_at: tokio::time::Instant,
}

impl IdentifiedNetworkEvidence {
    /// Whether this identified-network sample is fresh at `now` and non-empty.
    pub fn is_usable(&self, now: tokio::time::Instant) -> bool {
        !self.network_id.trim().is_empty() && now < self.expires_at
    }
}

/// Passive per-interface evidence used to evaluate pairwise Ethernet + Wi-Fi
/// correlation (`#1287`, `#1273`). Strictly memory-only and cleared on
/// interface removal, network change, wake, policy change, or denial.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InterfaceCorrelationEvidence {
    pub kind: LocalDiscoveryInterfaceKind,
    pub on_link_prefixes: Vec<IpPrefix>,
    pub identified_network: Option<IdentifiedNetworkEvidence>,
    pub gateway: Option<GatewayLinkLayerEvidence>,
    /// Set when the OS reported conflicting profiles, VLANs, or route state on
    /// this interface; prevents merging.
    pub conflicting_evidence: bool,
}

type InferredPairContinuityKey = (u32, u64, u32, u64, LocalDiscoveryCorroborationKind);

struct CacheState {
    browse_generation: u64,
    policy_enabled: bool,
    os_permission_denied: bool,
    correlation_policy: CrossInterfaceCorrelationPolicy,
    min_ttl: Duration,
    max_ttl: Duration,
    entries: HashMap<PairingKey, Vec<LanDiscoveryCandidate>>,
    interface_metadata: HashMap<u32, DiscoveryInterfaceMetadata>,
    interface_correlation: HashMap<u32, InterfaceCorrelationEvidence>,
    next_interface_continuity: u64,
    interface_continuity: HashMap<u32, u64>,
    next_inferred_continuity: u64,
    inferred_continuity: HashMap<InferredPairContinuityKey, u64>,
}

/// Memory-only, interface-scoped LAN discovery candidate cache shared by
/// desktop servers and thin clients (`Redeemer`).
pub struct LanDiscoveryCache {
    state: StdMutex<CacheState>,
}

impl Default for LanDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LanDiscoveryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.lock_state();
        let count: usize = state.entries.values().map(Vec::len).sum();
        f.debug_struct("LanDiscoveryCache")
            .field("browse_generation", &state.browse_generation)
            .field("policy_enabled", &state.policy_enabled)
            .field("cached_candidates", &count)
            .finish()
    }
}

impl LanDiscoveryCache {
    /// Creates an empty memory-only cache with standard TTL bounds
    /// (`1 s..=120 s`).
    pub fn new() -> Self {
        Self::with_ttl_bounds(
            DEFAULT_DISCOVERY_CANDIDATE_MIN_TTL,
            DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
        )
    }

    /// Creates an empty memory-only cache with injectable TTL bounds for tests.
    pub fn with_ttl_bounds(min_ttl: Duration, max_ttl: Duration) -> Self {
        let min_ttl = min_ttl.max(Duration::from_millis(1));
        let max_ttl = max_ttl.max(min_ttl);
        Self {
            state: StdMutex::new(CacheState {
                browse_generation: 1,
                policy_enabled: true,
                os_permission_denied: false,
                correlation_policy: CrossInterfaceCorrelationPolicy::for_current_platform(),
                min_ttl,
                max_ttl,
                entries: HashMap::new(),
                interface_metadata: HashMap::new(),
                interface_correlation: HashMap::new(),
                next_interface_continuity: 1,
                interface_continuity: HashMap::new(),
                next_inferred_continuity: 1,
                inferred_continuity: HashMap::new(),
            }),
        }
    }

    /// Sets the platform correlation policy (used by tests and once
    /// installed-hardware corroboration is recorded for a platform; `#1287`).
    pub fn set_correlation_policy(&self, policy: CrossInterfaceCorrelationPolicy) {
        let mut state = self.lock_state();
        if state.correlation_policy != policy {
            state.correlation_policy = policy;
            state.inferred_continuity.clear();
        }
    }

    /// Current platform correlation policy (`#1287`).
    pub fn correlation_policy(&self) -> CrossInterfaceCorrelationPolicy {
        self.lock_state().correlation_policy
    }

    /// Current monotonic browse generation used to stamp active browsers and
    /// fence stale callbacks.
    pub fn browse_generation(&self) -> u64 {
        self.lock_state().browse_generation
    }

    /// Whether discovery admission policy is currently enabled.
    pub fn is_policy_enabled(&self) -> bool {
        self.lock_state().policy_enabled
    }

    /// Whether OS local-network browse permission is currently denied.
    pub fn is_os_permission_denied(&self) -> bool {
        self.lock_state().os_permission_denied
    }

    /// Records OS-level local-network permission denial separately from user
    /// policy (`#1286`). Setting `denied = true` bumps `browse_generation` and
    /// evicts cached candidates immediately; setting `denied = false` (e.g.
    /// after a retry on wake/network change succeeds) restores active standing.
    pub fn set_os_permission_denied(&self, denied: bool) -> (u64, usize) {
        let mut state = self.lock_state();
        if state.os_permission_denied == denied {
            return (state.browse_generation, 0);
        }
        state.os_permission_denied = denied;
        if denied {
            state.browse_generation = state.browse_generation.saturating_add(1);
            state.interface_metadata.clear();
            state.interface_correlation.clear();
            state.interface_continuity.clear();
            state.inferred_continuity.clear();
            let evicted = clear_all_entries(&mut state.entries);
            (state.browse_generation, evicted)
        } else {
            (state.browse_generation, 0)
        }
    }

    /// Enables or disables discovery admission policy (e.g. OS local-network
    /// permission change). Any change bumps `browse_generation` and evicts all
    /// cached candidates immediately.
    pub fn set_policy_enabled(&self, enabled: bool) -> (u64, usize) {
        let mut state = self.lock_state();
        if state.policy_enabled == enabled {
            return (state.browse_generation, 0);
        }
        state.policy_enabled = enabled;
        state.browse_generation = state.browse_generation.saturating_add(1);
        state.interface_metadata.clear();
        state.interface_correlation.clear();
        state.interface_continuity.clear();
        state.inferred_continuity.clear();
        let evicted = clear_all_entries(&mut state.entries);
        (state.browse_generation, evicted)
    }

    /// Validates, filters, and ingests one [`ObservedLanService`] matched
    /// against paired Remotes `matched`.
    ///
    /// Enforces:
    /// - Policy enabled and exact `browse_generation` match.
    /// - Nonzero TCP port and valid interface confinement (`index != 0`,
    ///   non-empty `name`, non-empty `on_link_prefixes`).
    /// - Matched paired remote list non-empty (no unpaired devices).
    /// - Each IP normalized via `policy`, provably on-link on
    ///   `observed.interface`, and NOT intercepted by `proxies`.
    /// - Duplicate announcements on the same `(pairing, interface, ip, ports)`
    ///   refresh freshness without reporting a candidate-set change.
    /// - `ttl == Duration::ZERO` withdraws existing candidates for
    ///   `(instance_name, interface.index)` instead of admitting.
    pub fn ingest_matched(
        &self,
        observed: &ObservedLanService,
        matched: &[MatchedRemoteDiscovery],
        policy: DirectAddressPolicy,
        proxies: &DirectProxies,
        now: tokio::time::Instant,
    ) -> LanDiscoveryIngestOutcome {
        let mut state = self.lock_state();
        evict_expired_locked(&mut state.entries, now);

        if !state.policy_enabled || state.os_permission_denied {
            return LanDiscoveryIngestOutcome {
                rejected: Some(LanCandidateRejection::PolicyDisabled),
                ..Default::default()
            };
        }
        if observed.browse_generation != state.browse_generation {
            return LanDiscoveryIngestOutcome {
                rejected: Some(LanCandidateRejection::StaleBrowseGeneration),
                ..Default::default()
            };
        }
        if !observed.interface.is_confined() {
            return LanDiscoveryIngestOutcome {
                rejected: Some(LanCandidateRejection::UncertainConfinement),
                ..Default::default()
            };
        }

        let instance_lower = observed.instance_name.to_ascii_lowercase();
        if observed.ttl.is_zero() {
            remove_instance_locked(
                &mut state.entries,
                &instance_lower,
                observed.interface.index,
            );
            return LanDiscoveryIngestOutcome::default();
        }

        let Some(tcp) = NonZeroU16::new(observed.tcp_port) else {
            return LanDiscoveryIngestOutcome {
                rejected: Some(LanCandidateRejection::ZeroPort),
                ..Default::default()
            };
        };
        if matched.is_empty() {
            return LanDiscoveryIngestOutcome {
                rejected: Some(LanCandidateRejection::UnmatchedInstance),
                ..Default::default()
            };
        }

        let ports = DirectPorts {
            tcp,
            udp: observed.udp_port,
        };
        let mut eligible_ips = Vec::new();
        let mut seen_ips = HashSet::new();
        let mut skipped_proxy = 0usize;
        let mut skipped_ineligible_or_off_link = 0usize;

        for &raw_ip in &observed.addresses {
            let Ok(normalized_ip) = policy.normalize_ip(raw_ip) else {
                skipped_ineligible_or_off_link += 1;
                continue;
            };
            if !observed.interface.contains_on_link(normalized_ip) {
                skipped_ineligible_or_off_link += 1;
                continue;
            }
            let tcp_addr =
                DiscoveryCandidateKey::new(observed.interface.index, normalized_ip, ports)
                    .tcp_socket_addr();
            if proxies.for_address(tcp_addr).is_some() {
                skipped_proxy += 1;
                continue;
            }
            if seen_ips.insert(normalized_ip) {
                eligible_ips.push(normalized_ip);
            }
        }

        if eligible_ips.is_empty() {
            return LanDiscoveryIngestOutcome {
                skipped_proxy,
                skipped_ineligible_or_off_link,
                rejected: Some(LanCandidateRejection::NoEligibleOnLinkAddresses),
                ..Default::default()
            };
        }

        let clamped_ttl = observed.ttl.clamp(state.min_ttl, state.max_ttl);
        let expires_at = now + clamped_ttl;
        if !state
            .interface_continuity
            .contains_key(&observed.interface.index)
        {
            let continuity = state.next_interface_continuity;
            state.next_interface_continuity = state.next_interface_continuity.saturating_add(1);
            state
                .interface_continuity
                .insert(observed.interface.index, continuity);
        }
        let mut outcome = LanDiscoveryIngestOutcome {
            skipped_proxy,
            skipped_ineligible_or_off_link,
            ..Default::default()
        };

        for remote in matched {
            let pairing_key = PairingKey(remote.server_pin, remote.generation);
            let mut remote_changed = false;

            for &ip in &eligible_ips {
                let key = DiscoveryCandidateKey::new(observed.interface.index, ip, ports);
                let candidate = LanDiscoveryCandidate {
                    remote_name: remote.remote_name.clone(),
                    server_pin: remote.server_pin,
                    pairing_generation: remote.generation,
                    interface_index: observed.interface.index,
                    interface_name: observed.interface.name.clone(),
                    ip,
                    ports,
                    observed_at: now,
                    expires_at,
                    browse_generation: observed.browse_generation,
                    instance_name: instance_lower.clone(),
                };

                let list = state.entries.entry(pairing_key).or_default();
                if let Some(existing) = list.iter_mut().find(|entry| entry.key() == key) {
                    // Duplicate announcement on the same interface: refresh
                    // timestamps and instance name without triggering new probes.
                    existing.remote_name = candidate.remote_name;
                    existing.interface_name = candidate.interface_name;
                    existing.observed_at = now;
                    existing.expires_at = expires_at;
                    existing.instance_name = candidate.instance_name;
                    outcome.admitted += 1;
                    continue;
                }

                // Enforce per-remote bound by evicting the oldest entry first.
                while list.len() >= MAX_CACHED_LAN_CANDIDATES_PER_REMOTE {
                    if let Some((oldest_idx, _)) = list
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, entry)| entry.observed_at)
                    {
                        list.swap_remove(oldest_idx);
                    } else {
                        break;
                    }
                }
                list.push(candidate);
                remote_changed = true;
                outcome.admitted += 1;
            }

            // Enforce global cache bound across all remotes by evicting the
            // oldest entry overall if exceeded.
            enforce_global_cap(&mut state.entries);

            if remote_changed {
                outcome.changed_remotes.push((
                    remote.remote_name.clone(),
                    remote.server_pin,
                    remote.generation,
                ));
            }
        }

        outcome
    }

    /// Returns currently fresh, non-proxied, interface-confined LAN candidates
    /// for `(server_pin, pairing_generation)`, newest observation first.
    ///
    /// Lazily evicts expired entries before returning and skips any candidate
    /// that `proxies` would currently intercept.
    pub fn candidates_for(
        &self,
        server_pin: Fingerprint,
        pairing_generation: u64,
        proxies: &DirectProxies,
        now: tokio::time::Instant,
    ) -> Vec<LanDiscoveryCandidate> {
        let mut state = self.lock_state();
        evict_expired_locked(&mut state.entries, now);
        if !state.policy_enabled || state.os_permission_denied {
            return Vec::new();
        }
        let key = PairingKey(server_pin, pairing_generation);
        let Some(list) = state.entries.get(&key) else {
            return Vec::new();
        };
        let mut out: Vec<LanDiscoveryCandidate> = list
            .iter()
            .filter(|entry| {
                entry.is_fresh(now) && proxies.for_address(entry.tcp_socket_addr()).is_none()
            })
            .cloned()
            .collect();
        // Newest observation first, deterministic tie-breaking by key.
        out.sort_by(|a, b| {
            b.observed_at
                .cmp(&a.observed_at)
                .then_with(|| a.key().cmp(&b.key()))
        });
        out
    }

    /// Records passively available human-readable metadata (description and/or
    /// already available Wi-Fi name) for one receiving interface (`#1286`).
    /// Never initiates discovery or prompts for OS permission.
    pub fn set_interface_metadata(
        &self,
        interface_index: u32,
        metadata: DiscoveryInterfaceMetadata,
    ) {
        if interface_index == 0 {
            return;
        }
        let mut state = self.lock_state();
        if metadata.description.is_none() && metadata.wifi_name.is_none() {
            state.interface_metadata.remove(&interface_index);
        } else {
            state.interface_metadata.insert(interface_index, metadata);
        }
    }

    /// Records passively collected per-interface correlation evidence (kind,
    /// on-link prefixes, OS identified network, and/or fresh gateway IP + MAC)
    /// for one receiving interface (`#1287`). Never initiates discovery,
    /// prompts for OS permission, or spawns subprocesses.
    pub fn set_interface_correlation_evidence(
        &self,
        interface_index: u32,
        evidence: InterfaceCorrelationEvidence,
    ) {
        if interface_index == 0 {
            return;
        }
        let mut state = self.lock_state();
        state
            .interface_correlation
            .insert(interface_index, evidence);
    }

    /// Passively builds a coherent snapshot of accepted, current per-interface
    /// local discovery groups and any pairwise-corroborated inferred Ethernet +
    /// Wi-Fi groups at `now` (`#1286`, `#1287`).
    ///
    /// Lazily evicts expired candidates, filters out proxied candidates, groups
    /// strictly by receiving `interface_index` (never merging overlapping
    /// prefixes or duplicate names), deduplicates multiple addresses for the
    /// same full identity fingerprint within one interface group, and only
    /// emits reversible pairwise `inferred_groups` when the platform gate is
    /// enabled and all three `#1273` tests pass.
    pub fn snapshot_at(
        &self,
        proxies: &DirectProxies,
        now: tokio::time::Instant,
    ) -> LocalDiscoverySnapshot {
        let mut state = self.lock_state();
        evict_expired_locked(&mut state.entries, now);
        let browse_generation = state.browse_generation;
        let correlation_support = state.correlation_policy.support;
        if !state.policy_enabled || state.os_permission_denied {
            state.inferred_continuity.clear();
            return LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::DeniedOrDisabled,
                browse_generation,
                correlation_support,
                groups: Vec::new(),
                inferred_groups: Vec::new(),
            };
        }

        // Group strictly by receiving `interface_index` so overlapping subnets
        // and duplicate names stay completely independent.
        struct GroupAccum {
            interface_name: String,
            by_fingerprint: HashMap<String, LocalDiscoveryAssociation>,
            fresh_candidates: Vec<LanDiscoveryCandidate>,
        }

        let mut grouped: BTreeMap<u32, GroupAccum> = BTreeMap::new();
        for list in state.entries.values() {
            for candidate in list {
                if !candidate.is_fresh(now)
                    || proxies.for_address(candidate.tcp_socket_addr()).is_some()
                {
                    continue;
                }
                let age_ms = now
                    .saturating_duration_since(candidate.observed_at)
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64;
                let expires_in_ms = candidate
                    .expires_at
                    .saturating_duration_since(now)
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64;
                let fp = candidate.server_pin.to_string();

                let accum =
                    grouped
                        .entry(candidate.interface_index)
                        .or_insert_with(|| GroupAccum {
                            interface_name: candidate.interface_name.clone(),
                            by_fingerprint: HashMap::new(),
                            fresh_candidates: Vec::new(),
                        });
                accum.fresh_candidates.push(candidate.clone());
                accum
                    .by_fingerprint
                    .entry(fp.clone())
                    .and_modify(|existing| {
                        if age_ms < existing.age_ms {
                            existing.age_ms = age_ms;
                            existing.remote_name = candidate.remote_name.clone();
                        }
                        if expires_in_ms > existing.expires_in_ms {
                            existing.expires_in_ms = expires_in_ms;
                        }
                    })
                    .or_insert_with(|| LocalDiscoveryAssociation {
                        fingerprint: fp,
                        remote_name: candidate.remote_name.clone(),
                        age_ms,
                        expires_in_ms,
                    });
            }
        }

        let mut groups = Vec::with_capacity(grouped.len());
        let mut candidates_by_iface: HashMap<u32, Vec<LanDiscoveryCandidate>> =
            HashMap::with_capacity(grouped.len());
        for (interface_index, accum) in grouped {
            let mut associations: Vec<LocalDiscoveryAssociation> =
                accum.by_fingerprint.into_values().collect();
            if associations.is_empty() {
                continue;
            }
            associations.sort_by(|a, b| {
                a.remote_name
                    .to_ascii_lowercase()
                    .cmp(&b.remote_name.to_ascii_lowercase())
                    .then_with(|| a.fingerprint.cmp(&b.fingerprint))
            });
            let freshest_age_ms = associations.iter().map(|a| a.age_ms).min().unwrap_or(0);
            let meta = state.interface_metadata.get(&interface_index);
            let interface_kind = state
                .interface_correlation
                .get(&interface_index)
                .map_or(LocalDiscoveryInterfaceKind::Unknown, |ev| ev.kind);
            let continuity_generation = state
                .interface_continuity
                .get(&interface_index)
                .copied()
                .unwrap_or(browse_generation);
            candidates_by_iface.insert(interface_index, accum.fresh_candidates);
            groups.push(LocalDiscoveryInterfaceGroup {
                interface_index,
                interface_name: accum.interface_name,
                interface_kind,
                interface_description: meta.and_then(|m| m.description.clone()),
                wifi_name: meta.and_then(|m| m.wifi_name.clone()),
                browse_generation,
                continuity_generation,
                freshest_age_ms,
                associations,
            });
        }

        let inferred_groups =
            correlate_interfaces_locked(&mut state, &groups, &candidates_by_iface, now);

        LocalDiscoverySnapshot {
            standing: LocalDiscoveryStanding::Active,
            browse_generation,
            correlation_support,
            groups,
            inferred_groups,
        }
    }

    /// Evicts all expired candidates at `now`, returning the number evicted.
    pub fn evict_expired(&self, now: tokio::time::Instant) -> usize {
        let mut state = self.lock_state();
        evict_expired_locked(&mut state.entries, now)
    }

    /// Evicts all candidates and bumps `browse_generation` on system wake
    /// (even if the machine resumed with the same IP address).
    pub fn on_wake(&self) -> (u64, usize) {
        self.bump_and_clear()
    }

    /// Evicts all candidates and bumps `browse_generation` on network or route
    /// change.
    pub fn on_network_change(&self) -> (u64, usize) {
        self.bump_and_clear()
    }

    /// Evicts all candidates and bumps `browse_generation` on proxy or
    /// discovery policy change.
    pub fn on_policy_change(&self) -> (u64, usize) {
        self.bump_and_clear()
    }

    /// Evicts all candidates learned on `interface_index` when that interface
    /// goes down or disappears.
    pub fn on_interface_removed(&self, interface_index: u32) -> usize {
        let mut state = self.lock_state();
        state.interface_metadata.remove(&interface_index);
        state.interface_correlation.remove(&interface_index);
        state.interface_continuity.remove(&interface_index);
        state
            .inferred_continuity
            .retain(|key, _| key.0 != interface_index && key.2 != interface_index);
        let mut evicted = 0usize;
        state.entries.retain(|_, list| {
            let before = list.len();
            list.retain(|entry| entry.interface_index != interface_index);
            evicted += before - list.len();
            !list.is_empty()
        });
        evicted
    }

    /// Evicts all candidates belonging to `(server_pin, pairing_generation)`
    /// on removal, revocation, re-pair, or discovery secret rotation/clear.
    pub fn on_remote_membership_change(
        &self,
        server_pin: Fingerprint,
        pairing_generation: u64,
    ) -> usize {
        let mut state = self.lock_state();
        state
            .entries
            .remove(&PairingKey(server_pin, pairing_generation))
            .map_or(0, |list| list.len())
    }

    /// Evicts all candidates whose `server_pin` matches (e.g. startup take-back
    /// or bulk revocation for a server pin).
    pub fn on_server_pin_removed(&self, server_pin: Fingerprint) -> usize {
        let mut state = self.lock_state();
        let mut evicted = 0usize;
        state.entries.retain(|key, list| {
            if key.0 == server_pin {
                evicted += list.len();
                false
            } else {
                true
            }
        });
        evicted
    }

    /// Updates `remote_name` on cached entries after a local Remote rename.
    pub fn rename_remote(&self, old_name: &str, new_name: &str) {
        let mut state = self.lock_state();
        for list in state.entries.values_mut() {
            for entry in list {
                if entry.remote_name == old_name {
                    new_name.clone_into(&mut entry.remote_name);
                }
            }
        }
    }

    /// Evicts all candidates and bumps `browse_generation` on local identity
    /// replacement/reset.
    pub fn on_identity_replacement(&self) -> (u64, usize) {
        self.bump_and_clear()
    }

    /// Removes candidates advertised by `instance_name` on `interface_index`
    /// (for example when an mDNS goodbye / `ServiceRemoved` event arrives).
    pub fn remove_instance(&self, instance_name: &str, interface_index: u32) -> usize {
        let mut state = self.lock_state();
        let lower = instance_name.to_ascii_lowercase();
        remove_instance_locked(&mut state.entries, &lower, interface_index)
    }

    /// Total number of currently fresh cached candidates across all Remotes.
    pub fn total_cached(&self, now: tokio::time::Instant) -> usize {
        let mut state = self.lock_state();
        evict_expired_locked(&mut state.entries, now);
        state.entries.values().map(Vec::len).sum()
    }

    fn bump_and_clear(&self) -> (u64, usize) {
        let mut state = self.lock_state();
        state.browse_generation = state.browse_generation.saturating_add(1);
        state.interface_metadata.clear();
        state.interface_correlation.clear();
        state.interface_continuity.clear();
        state.inferred_continuity.clear();
        let evicted = clear_all_entries(&mut state.entries);
        (state.browse_generation, evicted)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state
            .lock()
            .expect("LAN discovery cache lock is not poisoned")
    }
}

fn clear_all_entries(entries: &mut HashMap<PairingKey, Vec<LanDiscoveryCandidate>>) -> usize {
    let count: usize = entries.values().map(Vec::len).sum();
    entries.clear();
    count
}

fn evict_expired_locked(
    entries: &mut HashMap<PairingKey, Vec<LanDiscoveryCandidate>>,
    now: tokio::time::Instant,
) -> usize {
    let mut evicted = 0usize;
    entries.retain(|_, list| {
        let before = list.len();
        list.retain(|entry| entry.is_fresh(now));
        evicted += before - list.len();
        !list.is_empty()
    });
    evicted
}

fn remove_instance_locked(
    entries: &mut HashMap<PairingKey, Vec<LanDiscoveryCandidate>>,
    instance_lower: &str,
    interface_index: u32,
) -> usize {
    let mut evicted = 0usize;
    entries.retain(|_, list| {
        let before = list.len();
        list.retain(|entry| {
            !(entry.interface_index == interface_index && entry.instance_name == instance_lower)
        });
        evicted += before - list.len();
        !list.is_empty()
    });
    evicted
}

fn enforce_global_cap(entries: &mut HashMap<PairingKey, Vec<LanDiscoveryCandidate>>) {
    let mut total: usize = entries.values().map(Vec::len).sum();
    while total > MAX_CACHED_LAN_CANDIDATES_TOTAL {
        let oldest = entries
            .iter()
            .flat_map(|(key, list)| {
                list.iter()
                    .enumerate()
                    .map(move |(idx, entry)| (*key, idx, entry.observed_at))
            })
            .min_by_key(|(_, _, observed)| *observed);
        let Some((key, idx, _)) = oldest else {
            break;
        };
        if let Some(list) = entries.get_mut(&key) {
            list.swap_remove(idx);
            if list.is_empty() {
                entries.remove(&key);
            }
        }
        total = total.saturating_sub(1);
    }
}

fn duration_to_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

fn is_ethernet_and_wifi_pair(
    a: LocalDiscoveryInterfaceKind,
    b: LocalDiscoveryInterfaceKind,
) -> bool {
    matches!(
        (a, b),
        (
            LocalDiscoveryInterfaceKind::PhysicalEthernet,
            LocalDiscoveryInterfaceKind::PhysicalWifi
        ) | (
            LocalDiscoveryInterfaceKind::PhysicalWifi,
            LocalDiscoveryInterfaceKind::PhysicalEthernet
        )
    )
}

fn shares_canonical_prefix_for_ip(
    prefixes_a: &[IpPrefix],
    prefixes_b: &[IpPrefix],
    ip: IpAddr,
) -> bool {
    prefixes_a
        .iter()
        .any(|p| p.contains(ip) && prefixes_b.contains(p))
}

struct CandidateInferredPair {
    idx_a: u32,
    cont_a: u64,
    idx_b: u32,
    cont_b: u64,
    corroboration: LocalDiscoveryCorroborationKind,
    corroboration_age_ms: u64,
    corroboration_expires_in_ms: u64,
    shared_announcement_count: u32,
}

fn evaluate_interface_pair(
    group_a: &LocalDiscoveryInterfaceGroup,
    group_b: &LocalDiscoveryInterfaceGroup,
    cands_a: &[LanDiscoveryCandidate],
    cands_b: &[LanDiscoveryCandidate],
    ev_a: &InterfaceCorrelationEvidence,
    ev_b: &InterfaceCorrelationEvidence,
    now: tokio::time::Instant,
) -> Option<CandidateInferredPair> {
    if ev_a.conflicting_evidence || ev_b.conflicting_evidence {
        return None;
    }
    if !is_ethernet_and_wifi_pair(ev_a.kind, ev_b.kind) {
        return None;
    }
    if let (Some(wa), Some(wb)) = (group_a.wifi_name.as_deref(), group_b.wifi_name.as_deref())
        && !wa.trim().eq_ignore_ascii_case(wb.trim())
    {
        return None;
    }

    // Test 1: Matching current announcements grouped by `(identity,
    // rotating_instance)` across their on-link `(address, tcp_port, udp_port)`
    // tuples so multi-address (e.g. dual-stack IPv4 + IPv6) announcements from
    // the same rotating instance do not self-contradict, while genuine
    // contradictions (conflicting identity, address, or port) still reject.
    type InstanceKey<'a> = (Fingerprint, u64, &'a str);
    let mut by_inst_a: HashMap<InstanceKey<'_>, HashSet<(IpAddr, DirectPorts)>> = HashMap::new();
    for c in cands_a {
        by_inst_a
            .entry((c.server_pin, c.pairing_generation, c.instance_name.as_str()))
            .or_default()
            .insert((c.ip, c.ports));
    }
    let mut by_inst_b: HashMap<InstanceKey<'_>, HashSet<(IpAddr, DirectPorts)>> = HashMap::new();
    for c in cands_b {
        by_inst_b
            .entry((c.server_pin, c.pairing_generation, c.instance_name.as_str()))
            .or_default()
            .insert((c.ip, c.ports));
    }

    // Contradiction check A: identical IP or identical rotating instance seen
    // across the two interfaces with disagreeing identity/instance/ports.
    for ca in cands_a {
        for cb in cands_b {
            if ca.ip == cb.ip
                && (
                    ca.server_pin,
                    ca.pairing_generation,
                    ca.instance_name.as_str(),
                    ca.ports,
                ) != (
                    cb.server_pin,
                    cb.pairing_generation,
                    cb.instance_name.as_str(),
                    cb.ports,
                )
            {
                return None;
            }
            if ca.instance_name == cb.instance_name
                && (ca.server_pin, ca.pairing_generation, ca.ports)
                    != (cb.server_pin, cb.pairing_generation, cb.ports)
            {
                return None;
            }
        }
    }

    // Contradiction check B & shared-announcement count: for every rotating
    // instance seen on both interfaces, every endpoint whose IP is on-link for
    // the opposite interface must also be present on the opposite interface
    // with identical ports, and every matched endpoint IP must lie on a shared
    // canonical prefix (Test 2).
    let mut shared_instances = 0u32;
    for (inst_key, endpoints_a) in &by_inst_a {
        let Some(endpoints_b) = by_inst_b.get(inst_key) else {
            continue;
        };
        for &(ip, ports) in endpoints_a {
            if ev_b.on_link_prefixes.iter().any(|p| p.contains(ip))
                && !endpoints_b.contains(&(ip, ports))
            {
                return None;
            }
        }
        for &(ip, ports) in endpoints_b {
            if ev_a.on_link_prefixes.iter().any(|p| p.contains(ip))
                && !endpoints_a.contains(&(ip, ports))
            {
                return None;
            }
        }
        let mut matched_any_on_shared_prefix = false;
        for &(ip, ports) in endpoints_a {
            if endpoints_b.contains(&(ip, ports)) {
                if !shares_canonical_prefix_for_ip(
                    &ev_a.on_link_prefixes,
                    &ev_b.on_link_prefixes,
                    ip,
                ) {
                    return None;
                }
                matched_any_on_shared_prefix = true;
            }
        }
        if matched_any_on_shared_prefix {
            shared_instances = shared_instances.saturating_add(1);
        }
    }
    if shared_instances == 0 {
        return None;
    }

    // Test 3: Independent corroboration with zero conflicting evidence.
    let id_a = ev_a
        .identified_network
        .as_ref()
        .filter(|id| id.is_usable(now));
    let id_b = ev_b
        .identified_network
        .as_ref()
        .filter(|id| id.is_usable(now));
    let identified_match = match (id_a, id_b) {
        (Some(a), Some(b)) => {
            if a.network_id != b.network_id {
                return None;
            }
            let age_ms = duration_to_ms(
                now.saturating_duration_since(a.observed_at)
                    .max(now.saturating_duration_since(b.observed_at)),
            );
            let expires_in_ms = duration_to_ms(
                a.expires_at
                    .saturating_duration_since(now)
                    .min(b.expires_at.saturating_duration_since(now)),
            );
            Some((age_ms, expires_in_ms))
        }
        _ => None,
    };

    let gw_a = ev_a.gateway.as_ref().filter(|g| g.is_fresh(now));
    let gw_b = ev_b.gateway.as_ref().filter(|g| g.is_fresh(now));
    if gw_a.is_some_and(|g| g.ambiguous) || gw_b.is_some_and(|g| g.ambiguous) {
        return None;
    }
    let gateway_match = match (gw_a, gw_b) {
        (Some(a), Some(b)) => {
            if !a.is_usable(now) || !b.is_usable(now) {
                return None;
            }
            if a.gateway_ip != b.gateway_ip || a.gateway_mac != b.gateway_mac {
                return None;
            }
            if !shares_canonical_prefix_for_ip(
                &ev_a.on_link_prefixes,
                &ev_b.on_link_prefixes,
                a.gateway_ip,
            ) {
                return None;
            }
            let age_ms = duration_to_ms(
                now.saturating_duration_since(a.observed_at)
                    .max(now.saturating_duration_since(b.observed_at)),
            );
            let expires_in_ms = duration_to_ms(
                a.expires_at
                    .saturating_duration_since(now)
                    .min(b.expires_at.saturating_duration_since(now)),
            );
            Some((age_ms, expires_in_ms))
        }
        _ => None,
    };

    let (corroboration, corroboration_age_ms, corroboration_expires_in_ms) =
        if let Some((age, exp)) = identified_match {
            (LocalDiscoveryCorroborationKind::IdentifiedNetwork, age, exp)
        } else if let Some((age, exp)) = gateway_match {
            (LocalDiscoveryCorroborationKind::GatewayLinkLayer, age, exp)
        } else {
            return None;
        };

    Some(CandidateInferredPair {
        idx_a: group_a.interface_index,
        cont_a: group_a.continuity_generation,
        idx_b: group_b.interface_index,
        cont_b: group_b.continuity_generation,
        corroboration,
        corroboration_age_ms,
        corroboration_expires_in_ms,
        shared_announcement_count: shared_instances,
    })
}

fn correlate_interfaces_locked(
    state: &mut CacheState,
    groups: &[LocalDiscoveryInterfaceGroup],
    candidates_by_iface: &HashMap<u32, Vec<LanDiscoveryCandidate>>,
    now: tokio::time::Instant,
) -> Vec<LocalDiscoveryInferredGroup> {
    if state.correlation_policy.support != LocalDiscoveryPlatformSupport::Enabled
        || groups.len() < 2
    {
        state.inferred_continuity.clear();
        return Vec::new();
    }

    let mut candidate_pairs = Vec::new();
    for i in 0..groups.len() {
        for j in (i + 1)..groups.len() {
            let group_a = &groups[i];
            let group_b = &groups[j];
            let (Some(cands_a), Some(cands_b)) = (
                candidates_by_iface.get(&group_a.interface_index),
                candidates_by_iface.get(&group_b.interface_index),
            ) else {
                continue;
            };
            let (Some(ev_a), Some(ev_b)) = (
                state.interface_correlation.get(&group_a.interface_index),
                state.interface_correlation.get(&group_b.interface_index),
            ) else {
                continue;
            };
            if let Some(pair) =
                evaluate_interface_pair(group_a, group_b, cands_a, cands_b, ev_a, ev_b, now)
            {
                candidate_pairs.push(pair);
            }
        }
    }

    // Strict pairwise non-ambiguity: if an interface participates in more than
    // one valid candidate pair, refuse to guess or transitively chain.
    let mut degree: HashMap<u32, usize> = HashMap::new();
    for pair in &candidate_pairs {
        *degree.entry(pair.idx_a).or_insert(0) += 1;
        *degree.entry(pair.idx_b).or_insert(0) += 1;
    }

    let mut active_keys: HashSet<InferredPairContinuityKey> = HashSet::new();
    let mut inferred = Vec::new();
    for pair in candidate_pairs {
        if degree.get(&pair.idx_a).copied().unwrap_or(0) != 1
            || degree.get(&pair.idx_b).copied().unwrap_or(0) != 1
        {
            continue;
        }
        let key: InferredPairContinuityKey = (
            pair.idx_a,
            pair.cont_a,
            pair.idx_b,
            pair.cont_b,
            pair.corroboration,
        );
        active_keys.insert(key);
        let continuity_generation = if let Some(&existing) = state.inferred_continuity.get(&key) {
            existing
        } else {
            let next = state.next_inferred_continuity;
            state.next_inferred_continuity = state.next_inferred_continuity.saturating_add(1);
            state.inferred_continuity.insert(key, next);
            next
        };
        inferred.push(LocalDiscoveryInferredGroup {
            interface_indices: vec![pair.idx_a, pair.idx_b],
            corroboration: pair.corroboration,
            corroboration_age_ms: pair.corroboration_age_ms,
            corroboration_expires_in_ms: pair.corroboration_expires_in_ms,
            shared_announcement_count: pair.shared_announcement_count,
            continuity_generation,
        });
    }

    // Prune any continuity keys whose inferred pair is no longer active so a
    // split-and-reform never silently reuses a pre-split continuity ID/label.
    state
        .inferred_continuity
        .retain(|key, _| active_keys.contains(key));

    inferred
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret};

    fn test_interface(index: u32, name: &str, cidr: (&str, u8)) -> DiscoveryInterface {
        let prefix = match cidr.0.parse::<IpAddr>().unwrap() {
            IpAddr::V4(v4) => IpPrefix::v4(v4, cidr.1).unwrap(),
            IpAddr::V6(v6) => IpPrefix::v6(v6, cidr.1).unwrap(),
        };
        DiscoveryInterface {
            index,
            name: name.to_owned(),
            on_link_prefixes: vec![prefix],
        }
    }

    fn matched_remote(name: &str, pin_byte: u8, pairing_gen: u64) -> MatchedRemoteDiscovery {
        let pin = Fingerprint::from_bytes([pin_byte; 32]);
        let secret = DiscoverySecret::from_bytes([pin_byte.wrapping_add(1); 32]);
        let nonce = DiscoveryNonce::from_bytes([0x42; 16]);
        let inst = DiscoveryInstance::for_announcement(&secret, &pin, nonce);
        MatchedRemoteDiscovery {
            remote_name: name.to_owned(),
            server_pin: pin,
            generation: pairing_gen,
            nonce,
            ephemeral_srv_target: inst.ephemeral_srv_target(),
        }
    }

    #[test]
    fn txt_q_parser_handles_absent_valid_case_insensitive_unknown_and_malformed_hints() {
        // Absent `q` (Phase 1 default): returns None cleanly.
        assert_eq!(parse_discovery_txt_quic_port(std::iter::empty()), None);
        assert_eq!(format_discovery_txt_records(None), Vec::new());

        // Valid `q=<nonzero u16>` (case-insensitive key, unknown keys ignored).
        assert_eq!(
            parse_discovery_txt_quic_port([
                ("foo", Some(b"bar".as_slice())),
                ("q", Some(b"7777".as_slice())),
                ("unknown", None),
            ]),
            NonZeroU16::new(7777)
        );
        assert_eq!(
            parse_discovery_txt_quic_port([("Q", Some(b"65535".as_slice()))]),
            NonZeroU16::new(65535)
        );
        assert_eq!(
            parse_discovery_txt_quic_port([("q", Some(b"1".as_slice()))]),
            NonZeroU16::new(1)
        );
        assert_eq!(
            format_discovery_txt_records(NonZeroU16::new(7777)),
            vec![("q".to_owned(), "7777".to_owned())]
        );

        // RFC 6763 §6.4: first occurrence of `q` wins; malformed first `q` is ignored cleanly.
        assert_eq!(
            parse_discovery_txt_quic_port([
                ("q", Some(b"4433".as_slice())),
                ("q", Some(b"9999".as_slice())),
            ]),
            NonZeroU16::new(4433)
        );
        assert_eq!(
            parse_discovery_txt_quic_port([
                ("q", Some(b"bad".as_slice())),
                ("q", Some(b"4433".as_slice())),
            ]),
            None
        );

        // Malformed values: zero, leading zero, overflow, negative/plus, spaces, non-UTF-8, absent value.
        for bad in [
            None,
            Some(b"".as_slice()),
            Some(b"0".as_slice()),
            Some(b"0443".as_slice()),
            Some(b"65536".as_slice()),
            Some(b"999999".as_slice()),
            Some(b"+443".as_slice()),
            Some(b"-1".as_slice()),
            Some(b" 443".as_slice()),
            Some(b"443 ".as_slice()),
            Some(b"abc".as_slice()),
            Some(&[0xFF, 0xFE][..]),
        ] {
            assert_eq!(
                parse_discovery_txt_quic_port([("q", bad)]),
                None,
                "malformed q={bad:?} must be ignored cleanly"
            );
        }
    }

    #[test]
    fn ip_prefix_rejects_default_routes_and_non_contiguous_netmasks() {
        assert!(IpPrefix::v4("0.0.0.0".parse().unwrap(), 0).is_none());
        assert!(IpPrefix::v4("192.168.1.0".parse().unwrap(), 33).is_none());
        assert!(IpPrefix::v6("::".parse().unwrap(), 0).is_none());
        assert!(IpPrefix::v6("fd00::".parse().unwrap(), 129).is_none());
        assert!(
            IpPrefix::from_v4_netmask("192.168.1.10".parse().unwrap(), "0.0.0.0".parse().unwrap())
                .is_none()
        );
        assert!(
            IpPrefix::from_v4_netmask(
                "192.168.1.10".parse().unwrap(),
                "255.0.255.0".parse().unwrap()
            )
            .is_none()
        );

        let v4 = IpPrefix::from_v4_netmask(
            "192.168.1.10".parse().unwrap(),
            "255.255.255.0".parse().unwrap(),
        )
        .unwrap();
        assert!(v4.contains("192.168.1.42".parse().unwrap()));
        assert!(v4.contains("::ffff:192.168.1.42".parse().unwrap()));
        assert!(!v4.contains("192.168.2.42".parse().unwrap()));
        assert!(!v4.contains("10.0.0.1".parse().unwrap()));

        let v6 = IpPrefix::from_v6_netmask(
            "fd7a:115c:a1e0::1".parse().unwrap(),
            "ffff:ffff:ffff:ffff::".parse().unwrap(),
        )
        .unwrap();
        assert!(v6.contains("fd7a:115c:a1e0::99".parse().unwrap()));
        assert!(!v6.contains("fd7a:115c:a1e1::1".parse().unwrap()));
    }

    #[test]
    fn admits_only_on_link_interface_confined_non_proxied_matches_and_isolates_overlapping_subnets()
    {
        let cache = LanDiscoveryCache::new();
        let browse_gen = cache.browse_generation();
        let now = tokio::time::Instant::now();
        let no_proxy = DirectProxies::given("", "*");
        let remote = matched_remote("studio", 0x33, 1);

        // Two distinct interfaces with OVERLAPPING 192.168.1.0/24 subnets!
        let en0 = test_interface(4, "en0", ("192.168.1.10", 24));
        let en1 = test_interface(7, "en1", ("192.168.1.11", 24));

        // 1. Uncertain confinement (index 0, empty name, or empty prefixes) -> rejected.
        for bad_iface in [
            DiscoveryInterface {
                index: 0,
                name: "en0".to_owned(),
                on_link_prefixes: en0.on_link_prefixes.clone(),
            },
            DiscoveryInterface {
                index: 4,
                name: String::new(),
                on_link_prefixes: en0.on_link_prefixes.clone(),
            },
            DiscoveryInterface {
                index: 4,
                name: "en0".to_owned(),
                on_link_prefixes: Vec::new(),
            },
        ] {
            let outcome = cache.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-a".to_owned(),
                    tcp_port: 7777,
                    udp_port: None,
                    addresses: vec!["192.168.1.42".parse().unwrap()],
                    interface: bad_iface,
                    ttl: Duration::from_secs(60),
                    browse_generation: browse_gen,
                },
                std::slice::from_ref(&remote),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                now,
            );
            assert_eq!(
                outcome.rejected,
                Some(LanCandidateRejection::UncertainConfinement)
            );
            assert_eq!(outcome.admitted, 0);
        }

        // 2. Link-local, loopback, off-link IPs rejected; valid on-link IP on en0 admitted.
        let outcome_en0 = cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-en0".to_owned(),
                tcp_port: 7777,
                udp_port: NonZeroU16::new(7777),
                addresses: vec![
                    "169.254.1.2".parse().unwrap(),         // link-local -> rejected
                    "fe80::1".parse().unwrap(),             // IPv6 link-local -> rejected
                    "127.0.0.1".parse().unwrap(),           // loopback -> rejected
                    "10.0.0.99".parse().unwrap(),           // off-link for en0 -> rejected
                    "::ffff:192.168.1.42".parse().unwrap(), // mapped IPv4 on-link -> normalized & admitted
                ],
                interface: en0.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: browse_gen,
            },
            std::slice::from_ref(&remote),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            now,
        );
        assert_eq!(outcome_en0.admitted, 1);
        assert_eq!(outcome_en0.skipped_ineligible_or_off_link, 4);
        assert_eq!(outcome_en0.changed_remotes.len(), 1);

        // 3. Duplicate announcement on en0 coalesces cleanly (changed_remotes is EMPTY!).
        let dup = cache.ingest_matched(
            &ObservedLanService {
                instance_name: "INST-EN0".to_owned(),
                tcp_port: 7777,
                udp_port: NonZeroU16::new(7777),
                addresses: vec!["192.168.1.42".parse().unwrap()],
                interface: en0.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: browse_gen,
            },
            std::slice::from_ref(&remote),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            now + Duration::from_secs(5),
        );
        assert_eq!(dup.admitted, 1);
        assert!(dup.changed_remotes.is_empty(), "duplicate must coalesce");

        // 4. Same IP 192.168.1.42 observed on en1 (overlapping subnet!) stays SEPARATE!
        let outcome_en1 = cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-en1".to_owned(),
                tcp_port: 7777,
                udp_port: None,
                addresses: vec!["192.168.1.42".parse().unwrap()],
                interface: en1.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: browse_gen,
            },
            std::slice::from_ref(&remote),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            now + Duration::from_secs(6),
        );
        assert_eq!(outcome_en1.admitted, 1);
        assert_eq!(outcome_en1.changed_remotes.len(), 1);

        let candidates = cache.candidates_for(
            remote.server_pin,
            remote.generation,
            &no_proxy,
            now + Duration::from_secs(7),
        );
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].interface_index, 7);
        assert_eq!(candidates[0].interface_name, "en1");
        assert_eq!(candidates[0].ports.udp, None);
        assert_eq!(candidates[1].interface_index, 4);
        assert_eq!(candidates[1].interface_name, "en0");
        assert_eq!(candidates[1].ports.udp, NonZeroU16::new(7777));

        // 5. Proxy interception: never admit or return candidates intercepted by HTTP proxy!
        let intercepting_proxy = DirectProxies::given("http://proxy.corp.invalid:3128", "");
        assert!(
            cache
                .candidates_for(
                    remote.server_pin,
                    remote.generation,
                    &intercepting_proxy,
                    now + Duration::from_secs(7)
                )
                .is_empty()
        );
        let proxied_ingest = cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-proxied".to_owned(),
                tcp_port: 7777,
                udp_port: None,
                addresses: vec!["192.168.1.50".parse().unwrap()],
                interface: en0,
                ttl: Duration::from_secs(60),
                browse_generation: browse_gen,
            },
            std::slice::from_ref(&remote),
            DirectAddressPolicy::STANDARD,
            &intercepting_proxy,
            now + Duration::from_secs(7),
        );
        assert_eq!(proxied_ingest.admitted, 0);
        assert_eq!(proxied_ingest.skipped_proxy, 1);
        assert_eq!(
            proxied_ingest.rejected,
            Some(LanCandidateRejection::NoEligibleOnLinkAddresses)
        );
    }

    #[test]
    fn evicts_immediately_on_expiry_goodbye_wake_network_policy_and_membership_change() {
        let cache = LanDiscoveryCache::with_ttl_bounds(
            Duration::from_millis(10),
            Duration::from_millis(500),
        );
        let no_proxy = DirectProxies::given("", "*");
        let en0 = test_interface(4, "en0", ("192.168.1.10", 24));
        let remote = matched_remote("laptop", 0x55, 2);
        let now = tokio::time::Instant::now();

        let ingest_at = |browse_gen: u64, at: tokio::time::Instant, ttl: Duration| {
            cache.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-1".to_owned(),
                    tcp_port: 8443,
                    udp_port: None,
                    addresses: vec!["192.168.1.88".parse().unwrap()],
                    interface: en0.clone(),
                    ttl,
                    browse_generation: browse_gen,
                },
                std::slice::from_ref(&remote),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                at,
            )
        };

        // 1. Expiry (injectable short TTL).
        let gen1 = cache.browse_generation();
        assert_eq!(ingest_at(gen1, now, Duration::from_millis(50)).admitted, 1);
        assert_eq!(cache.total_cached(now + Duration::from_millis(49)), 1);
        assert_eq!(cache.total_cached(now + Duration::from_millis(50)), 0);

        assert_eq!(
            cache.evict_expired(now + Duration::from_millis(50)),
            0,
            "already lazily evicted at expiry"
        );
        assert_eq!(ingest_at(gen1, now, Duration::from_millis(50)).admitted, 1);
        assert_eq!(cache.evict_expired(now + Duration::from_millis(50)), 1);
        assert_eq!(cache.total_cached(now + Duration::from_millis(50)), 0);

        // 2. Wake bumps generation, evicts immediately, and fences stale gen1 callbacks.
        assert_eq!(ingest_at(gen1, now, Duration::from_millis(200)).admitted, 1);
        let (gen2, evicted) = cache.on_wake();
        assert_eq!(evicted, 1);
        assert!(gen2 > gen1);
        assert_eq!(
            ingest_at(gen1, now, Duration::from_millis(200)).rejected,
            Some(LanCandidateRejection::StaleBrowseGeneration)
        );

        // 3. Network change evicts immediately.
        assert_eq!(ingest_at(gen2, now, Duration::from_millis(200)).admitted, 1);
        let (gen3, evicted) = cache.on_network_change();
        assert_eq!(evicted, 1);
        assert!(gen3 > gen2);

        // 4. Policy disabled evicts and rejects subsequent ingests until re-enabled.
        assert_eq!(ingest_at(gen3, now, Duration::from_millis(200)).admitted, 1);
        let (gen4, evicted) = cache.set_policy_enabled(false);
        assert_eq!(evicted, 1);
        assert_eq!(
            ingest_at(gen4, now, Duration::from_millis(200)).rejected,
            Some(LanCandidateRejection::PolicyDisabled)
        );
        let (gen5, _) = cache.set_policy_enabled(true);

        // 5. Membership change (removal/revocation/secret rotation) evicts that remote.
        assert_eq!(ingest_at(gen5, now, Duration::from_millis(200)).admitted, 1);
        assert_eq!(
            cache.on_remote_membership_change(remote.server_pin, remote.generation),
            1
        );
        assert_eq!(cache.total_cached(now), 0);

        // 6. Goodbye (`ttl == 0` or `remove_instance`) evicts matching instance on that interface.
        assert_eq!(ingest_at(gen5, now, Duration::from_millis(200)).admitted, 1);
        assert_eq!(cache.remove_instance("INST-1", 4), 1);
        assert_eq!(cache.total_cached(now), 0);

        assert_eq!(ingest_at(gen5, now, Duration::from_millis(200)).admitted, 1);
        let goodbye = ingest_at(gen5, now, Duration::ZERO);
        assert_eq!(goodbye.admitted, 0);
        assert_eq!(cache.total_cached(now), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn live_mdns_sd_candidate_survives_past_120s_while_evicting_on_removal_wake_or_max_ttl() {
        let cache = LanDiscoveryCache::new();
        let browse_gen = cache.browse_generation();
        let no_proxy = DirectProxies::given("", "*");
        let en0 = test_interface(4, "en0", ("192.168.1.10", 24));
        let remote = matched_remote("studio", 0x44, 1);

        let now = tokio::time::Instant::now();
        let outcome = cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-live".to_owned(),
                tcp_port: 7443,
                udp_port: None,
                addresses: vec!["192.168.1.42".parse().unwrap()],
                interface: en0.clone(),
                ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
                browse_generation: browse_gen,
            },
            std::slice::from_ref(&remote),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            now,
        );
        assert_eq!(outcome.admitted, 1);

        // Past 120 s (RFC 6762 host TTL) and 15 min (mid-rotation window): MUST stay fresh!
        tokio::time::advance(Duration::from_secs(121)).await;
        assert_eq!(
            cache
                .candidates_for(
                    remote.server_pin,
                    remote.generation,
                    &no_proxy,
                    tokio::time::Instant::now()
                )
                .len(),
            1,
            "live mdns-sd candidate must not vanish after 120 s without ServiceRemoved"
        );
        tokio::time::advance(Duration::from_secs(15 * 60)).await;
        assert_eq!(
            cache
                .candidates_for(
                    remote.server_pin,
                    remote.generation,
                    &no_proxy,
                    tokio::time::Instant::now()
                )
                .len(),
            1,
            "live mdns-sd candidate must remain fresh across 30-min rotation window"
        );

        // Explicit `ServiceRemoved` evicts immediately even while TTL remains.
        assert_eq!(cache.remove_instance("inst-live", 4), 1);
        assert!(
            cache
                .candidates_for(
                    remote.server_pin,
                    remote.generation,
                    &no_proxy,
                    tokio::time::Instant::now()
                )
                .is_empty()
        );

        // Re-ingest and verify upper safety bound still expires after 35 min if removal is missed.
        let t2 = tokio::time::Instant::now();
        assert_eq!(
            cache
                .ingest_matched(
                    &ObservedLanService {
                        instance_name: "inst-live-2".to_owned(),
                        tcp_port: 7443,
                        udp_port: None,
                        addresses: vec!["192.168.1.42".parse().unwrap()],
                        interface: en0,
                        ttl: DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL,
                        browse_generation: browse_gen,
                    },
                    std::slice::from_ref(&remote),
                    DirectAddressPolicy::STANDARD,
                    &no_proxy,
                    t2,
                )
                .admitted,
            1
        );
        tokio::time::advance(DEFAULT_DISCOVERY_CANDIDATE_MAX_TTL).await;
        assert!(
            cache
                .candidates_for(
                    remote.server_pin,
                    remote.generation,
                    &no_proxy,
                    tokio::time::Instant::now()
                )
                .is_empty(),
            "upper safety TTL bound still evicts stale candidates if ServiceRemoved is missed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn snapshot_groups_per_interface_independently_with_overlapping_prefixes_and_deduplicates_per_identity()
     {
        let cache = LanDiscoveryCache::new();
        let no_proxy = DirectProxies::given("", "");
        let gen0 = cache.browse_generation();
        let studio = matched_remote("Studio", 0x11, 1);
        let pocket = matched_remote("Pocket", 0x22, 1);

        // Two distinct physical interfaces with overlapping 192.168.1.0/24 prefixes
        // and duplicate friendly names stay strictly separate per-interface groups.
        let eth = test_interface(4, "en0", ("192.168.1.0", 24));
        let wifi = test_interface(9, "en1", ("192.168.1.0", 24));
        cache.set_interface_metadata(
            4,
            DiscoveryInterfaceMetadata {
                description: Some("Ethernet".to_owned()),
                wifi_name: None,
            },
        );
        cache.set_interface_metadata(
            9,
            DiscoveryInterfaceMetadata {
                description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Studio Wi-Fi".to_owned()),
            },
        );

        let t0 = tokio::time::Instant::now();
        // Studio announces on both Ethernet and Wi-Fi with identical overlapping IP,
        // plus a second address on Ethernet so per-identity deduplication is verified.
        let eth_multi = DiscoveryInterface {
            index: 4,
            name: "en0".to_owned(),
            on_link_prefixes: vec![
                IpPrefix::v4(Ipv4Addr::new(192, 168, 1, 0), 24).unwrap(),
                IpPrefix::v6("fd00:1::".parse().unwrap(), 64).unwrap(),
            ],
        };
        assert_eq!(
            cache
                .ingest_matched(
                    &ObservedLanService {
                        instance_name: "inst-studio-eth".to_owned(),
                        tcp_port: 7443,
                        udp_port: None,
                        addresses: vec![
                            "192.168.1.42".parse().unwrap(),
                            "fd00:1::42".parse().unwrap(),
                        ],
                        interface: eth_multi,
                        ttl: Duration::from_secs(60),
                        browse_generation: gen0,
                    },
                    std::slice::from_ref(&studio),
                    DirectAddressPolicy::STANDARD,
                    &no_proxy,
                    t0,
                )
                .admitted,
            2
        );

        tokio::time::advance(Duration::from_secs(5)).await;
        let t1 = tokio::time::Instant::now();
        assert_eq!(
            cache
                .ingest_matched(
                    &ObservedLanService {
                        instance_name: "inst-studio-wifi".to_owned(),
                        tcp_port: 7443,
                        udp_port: None,
                        addresses: vec!["192.168.1.42".parse().unwrap()],
                        interface: wifi.clone(),
                        ttl: Duration::from_secs(60),
                        browse_generation: gen0,
                    },
                    std::slice::from_ref(&studio),
                    DirectAddressPolicy::STANDARD,
                    &no_proxy,
                    t1,
                )
                .admitted,
            1
        );
        assert_eq!(
            cache
                .ingest_matched(
                    &ObservedLanService {
                        instance_name: "inst-pocket-eth".to_owned(),
                        tcp_port: 7443,
                        udp_port: None,
                        addresses: vec!["192.168.1.50".parse().unwrap()],
                        interface: eth,
                        ttl: Duration::from_secs(60),
                        browse_generation: gen0,
                    },
                    std::slice::from_ref(&pocket),
                    DirectAddressPolicy::STANDARD,
                    &no_proxy,
                    t1,
                )
                .admitted,
            1
        );

        tokio::time::advance(Duration::from_secs(3)).await;
        let t2 = tokio::time::Instant::now();
        let snap = cache.snapshot_at(&no_proxy, t2);
        assert_eq!(
            snap.standing,
            shaman_protocol::LocalDiscoveryStanding::Active
        );
        assert_eq!(snap.browse_generation, gen0);
        assert_eq!(
            snap.groups.len(),
            2,
            "overlapping prefixes must never merge"
        );

        let g_eth = &snap.groups[0];
        assert_eq!(g_eth.interface_index, 4);
        assert_eq!(g_eth.interface_name, "en0");
        assert_eq!(g_eth.interface_description.as_deref(), Some("Ethernet"));
        assert_eq!(g_eth.wifi_name, None);
        assert_eq!(g_eth.freshest_age_ms, 3_000);
        assert_eq!(
            g_eth.associations.len(),
            2,
            "Studio deduplicated across v4+v6"
        );
        assert_eq!(g_eth.associations[0].remote_name, "Pocket");
        assert_eq!(g_eth.associations[0].age_ms, 3_000);
        assert_eq!(g_eth.associations[1].remote_name, "Studio");
        assert_eq!(g_eth.associations[1].age_ms, 8_000);

        let g_wifi = &snap.groups[1];
        assert_eq!(g_wifi.interface_index, 9);
        assert_eq!(g_wifi.interface_name, "en1");
        assert_eq!(g_wifi.wifi_name.as_deref(), Some("Studio Wi-Fi"));
        assert_eq!(g_wifi.freshest_age_ms, 3_000);
        assert_eq!(g_wifi.associations.len(), 1);
        assert_eq!(
            g_wifi.associations[0].fingerprint,
            studio.server_pin.to_string()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn snapshot_invalidates_on_expiry_denial_roam_wake_rejects_late_and_preserves_independent_interface()
     {
        let cache = LanDiscoveryCache::new();
        let no_proxy = DirectProxies::given("", "");
        let gen0 = cache.browse_generation();
        let studio = matched_remote("Studio", 0x33, 1);
        let eth = test_interface(4, "en0", ("192.168.1.0", 24));
        let wifi = test_interface(9, "en1", ("10.0.0.0", 24));

        let t0 = tokio::time::Instant::now();
        // Short TTL on Ethernet (10s), longer TTL on Wi-Fi (60s).
        cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-eth".to_owned(),
                tcp_port: 7443,
                udp_port: None,
                addresses: vec!["192.168.1.10".parse().unwrap()],
                interface: eth.clone(),
                ttl: Duration::from_secs(10),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t0,
        );
        cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-wifi".to_owned(),
                tcp_port: 7443,
                udp_port: None,
                addresses: vec!["10.0.0.10".parse().unwrap()],
                interface: wifi.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t0,
        );

        // Expiry: after 10s, Ethernet expires while independent Wi-Fi evidence survives.
        tokio::time::advance(Duration::from_secs(10)).await;
        let snap = cache.snapshot_at(&no_proxy, tokio::time::Instant::now());
        assert_eq!(snap.groups.len(), 1);
        assert_eq!(snap.groups[0].interface_index, 9);

        // Re-add Ethernet, then remove only Wi-Fi interface: Ethernet survives independently.
        let t1 = tokio::time::Instant::now();
        cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-eth-2".to_owned(),
                tcp_port: 7443,
                udp_port: None,
                addresses: vec!["192.168.1.10".parse().unwrap()],
                interface: eth.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t1,
        );
        cache.on_interface_removed(9);
        let snap = cache.snapshot_at(&no_proxy, t1);
        assert_eq!(snap.groups.len(), 1);
        assert_eq!(snap.groups[0].interface_index, 4);

        // Wake invalidates all groups and bumps browse_generation; late observation is rejected.
        let (gen_wake, _) = cache.on_wake();
        assert!(gen_wake > gen0);
        assert!(cache.snapshot_at(&no_proxy, t1).groups.is_empty());
        let late = cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-late".to_owned(),
                tcp_port: 7443,
                udp_port: None,
                addresses: vec!["192.168.1.10".parse().unwrap()],
                interface: eth.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t1,
        );
        assert_eq!(
            late.rejected,
            Some(LanCandidateRejection::StaleBrowseGeneration)
        );
        assert!(cache.snapshot_at(&no_proxy, t1).groups.is_empty());

        // Roam (network change) invalidates fresh observations too.
        cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-post-wake".to_owned(),
                tcp_port: 7443,
                udp_port: None,
                addresses: vec!["192.168.1.10".parse().unwrap()],
                interface: eth.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen_wake,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t1,
        );
        assert_eq!(cache.snapshot_at(&no_proxy, t1).groups.len(), 1);
        let (gen_roam, _) = cache.on_network_change();
        assert!(gen_roam > gen_wake);
        assert!(cache.snapshot_at(&no_proxy, t1).groups.is_empty());

        // Denial sets standing to DeniedOrDisabled and clears groups.
        let (gen_denied, _) = cache.set_policy_enabled(false);
        assert!(gen_denied > gen_roam);
        let denied_snap = cache.snapshot_at(&no_proxy, t1);
        assert_eq!(
            denied_snap.standing,
            shaman_protocol::LocalDiscoveryStanding::DeniedOrDisabled
        );
        assert!(denied_snap.groups.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn cross_interface_correlation_requires_platform_gate_all_three_tests_and_splits_on_expiry_or_contradiction()
     {
        let cache =
            LanDiscoveryCache::with_ttl_bounds(Duration::from_secs(1), Duration::from_secs(120));
        let no_proxy = DirectProxies::given("", "");
        let studio = matched_remote("Studio", 0x31, 1);
        let gen0 = cache.browse_generation();
        let t0 = tokio::time::Instant::now();

        let prefix = IpPrefix::v4("192.168.10.0".parse().unwrap(), 24).unwrap();
        let eth = test_interface(4, "en0", ("192.168.10.0", 24));
        let wifi = test_interface(9, "en1", ("192.168.10.0", 24));

        let gw_ok = GatewayLinkLayerEvidence {
            gateway_ip: "192.168.10.1".parse().unwrap(),
            gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
            observed_at: t0,
            expires_at: t0 + Duration::from_secs(30),
            ambiguous: false,
        };

        cache.set_interface_metadata(
            4,
            DiscoveryInterfaceMetadata {
                description: Some("Ethernet".to_owned()),
                wifi_name: None,
            },
        );
        cache.set_interface_metadata(
            9,
            DiscoveryInterfaceMetadata {
                description: Some("Wi-Fi".to_owned()),
                wifi_name: Some("Studio LAN".to_owned()),
            },
        );
        cache.set_interface_correlation_evidence(
            4,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                on_link_prefixes: vec![prefix],
                identified_network: None,
                gateway: Some(gw_ok.clone()),
                conflicting_evidence: false,
            },
        );
        cache.set_interface_correlation_evidence(
            9,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                on_link_prefixes: vec![prefix],
                identified_network: None,
                gateway: Some(gw_ok.clone()),
                conflicting_evidence: false,
            },
        );

        let shared_ip: IpAddr = "192.168.10.42".parse().unwrap();
        let udp = NonZeroU16::new(7443);
        for iface in [&eth, &wifi] {
            cache.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-shared-1".to_owned(),
                    tcp_port: 7443,
                    udp_port: udp,
                    addresses: vec![shared_ip],
                    interface: iface.clone(),
                    ttl: Duration::from_secs(90),
                    browse_generation: gen0,
                },
                std::slice::from_ref(&studio),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                t0,
            );
        }

        // Default platform gate keeps merging off until hardware-corroborated,
        // while keeping both separate per-interface groups fully usable.
        let default_snap = cache.snapshot_at(&no_proxy, t0);
        assert_ne!(
            default_snap.correlation_support,
            LocalDiscoveryPlatformSupport::Enabled
        );
        assert_eq!(default_snap.groups.len(), 2);
        assert!(default_snap.inferred_groups.is_empty());

        // Enable platform gate: all three tests pass -> one pairwise inferred group.
        cache.set_correlation_policy(CrossInterfaceCorrelationPolicy::enabled());
        let merged = cache.snapshot_at(&no_proxy, t0);
        assert_eq!(
            merged.correlation_support,
            LocalDiscoveryPlatformSupport::Enabled
        );
        assert_eq!(merged.groups.len(), 2);
        assert_eq!(merged.inferred_groups.len(), 1);
        let inf = &merged.inferred_groups[0];
        assert_eq!(inf.interface_indices, vec![4, 9]);
        assert_eq!(
            inf.corroboration,
            LocalDiscoveryCorroborationKind::GatewayLinkLayer
        );
        assert_eq!(inf.shared_announcement_count, 1);
        let first_continuity = inf.continuity_generation;
        assert!(first_continuity >= 1);

        // Corroboration expiry at +30s splits immediately while separate groups survive.
        tokio::time::advance(Duration::from_secs(30)).await;
        let t_expired = tokio::time::Instant::now();
        let split_snap = cache.snapshot_at(&no_proxy, t_expired);
        assert_eq!(split_snap.groups.len(), 2);
        assert!(split_snap.inferred_groups.is_empty());

        // Refreshing corroboration after a split allocates a NEW continuity_generation
        // so custom labels never auto-restore across a break in continuity.
        let gw_fresh = GatewayLinkLayerEvidence {
            gateway_ip: "192.168.10.1".parse().unwrap(),
            gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
            observed_at: t_expired,
            expires_at: t_expired + Duration::from_secs(45),
            ambiguous: false,
        };
        for (idx, kind) in [
            (4, LocalDiscoveryInterfaceKind::PhysicalEthernet),
            (9, LocalDiscoveryInterfaceKind::PhysicalWifi),
        ] {
            cache.set_interface_correlation_evidence(
                idx,
                InterfaceCorrelationEvidence {
                    kind,
                    on_link_prefixes: vec![prefix],
                    identified_network: None,
                    gateway: Some(gw_fresh.clone()),
                    conflicting_evidence: false,
                },
            );
        }
        let reformed = cache.snapshot_at(&no_proxy, t_expired);
        assert_eq!(reformed.inferred_groups.len(), 1);
        assert!(
            reformed.inferred_groups[0].continuity_generation > first_continuity,
            "reformed inferred group must receive a fresh continuity generation"
        );

        // Contradiction: different gateway MAC on Wi-Fi splits immediately.
        cache.set_interface_correlation_evidence(
            9,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                on_link_prefixes: vec![prefix],
                identified_network: None,
                gateway: Some(GatewayLinkLayerEvidence {
                    gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x99],
                    ..gw_fresh.clone()
                }),
                conflicting_evidence: false,
            },
        );
        assert!(
            cache
                .snapshot_at(&no_proxy, t_expired)
                .inferred_groups
                .is_empty()
        );

        // Contradiction: matching gateway + conflicting OS identified network splits too.
        cache.set_interface_correlation_evidence(
            4,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                on_link_prefixes: vec![prefix],
                identified_network: Some(IdentifiedNetworkEvidence {
                    network_id: "net-a".to_owned(),
                    observed_at: t_expired,
                    expires_at: t_expired + Duration::from_secs(45),
                }),
                gateway: Some(gw_fresh.clone()),
                conflicting_evidence: false,
            },
        );
        cache.set_interface_correlation_evidence(
            9,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                on_link_prefixes: vec![prefix],
                identified_network: Some(IdentifiedNetworkEvidence {
                    network_id: "net-b".to_owned(),
                    observed_at: t_expired,
                    expires_at: t_expired + Duration::from_secs(45),
                }),
                gateway: Some(gw_fresh.clone()),
                conflicting_evidence: false,
            },
        );
        assert!(
            cache
                .snapshot_at(&no_proxy, t_expired)
                .inferred_groups
                .is_empty()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cross_interface_correlation_rejects_mismatched_announcements_wsl_and_missing_support()
    {
        let cache =
            LanDiscoveryCache::with_ttl_bounds(Duration::from_secs(1), Duration::from_secs(120));
        cache.set_correlation_policy(CrossInterfaceCorrelationPolicy::enabled());
        let no_proxy = DirectProxies::given("", "");
        let studio = matched_remote("Studio", 0x32, 1);
        let gen0 = cache.browse_generation();
        let t0 = tokio::time::Instant::now();

        let prefix = IpPrefix::v4("192.168.1.0".parse().unwrap(), 24).unwrap();
        let eth = test_interface(4, "en0", ("192.168.1.0", 24));
        let wifi = test_interface(9, "en1", ("192.168.1.0", 24));
        let id_net = IdentifiedNetworkEvidence {
            network_id: "win-nlm-1".to_owned(),
            observed_at: t0,
            expires_at: t0 + Duration::from_secs(60),
        };

        // 1. Same paired machine, same prefix, same identified network, but DIFFERENT
        //    rotating instance or DIFFERENT UDP port -> must NOT merge.
        cache.set_interface_correlation_evidence(
            4,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                on_link_prefixes: vec![prefix],
                identified_network: Some(id_net.clone()),
                gateway: None,
                conflicting_evidence: false,
            },
        );
        cache.set_interface_correlation_evidence(
            9,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                on_link_prefixes: vec![prefix],
                identified_network: Some(id_net.clone()),
                gateway: None,
                conflicting_evidence: false,
            },
        );
        cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-eth-only".to_owned(),
                tcp_port: 7443,
                udp_port: NonZeroU16::new(7443),
                addresses: vec!["192.168.1.40".parse().unwrap()],
                interface: eth.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t0,
        );
        cache.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-wifi-different".to_owned(),
                tcp_port: 7443,
                udp_port: NonZeroU16::new(7443),
                addresses: vec!["192.168.1.40".parse().unwrap()],
                interface: wifi.clone(),
                ttl: Duration::from_secs(60),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t0,
        );
        assert!(cache.snapshot_at(&no_proxy, t0).inferred_groups.is_empty());

        // 2. WSL interface never merges even with identical announcement and corroboration.
        let cache_wsl =
            LanDiscoveryCache::with_ttl_bounds(Duration::from_secs(1), Duration::from_secs(120));
        cache_wsl.set_correlation_policy(CrossInterfaceCorrelationPolicy::enabled());
        let gen_wsl = cache_wsl.browse_generation();
        cache_wsl.set_interface_correlation_evidence(
            4,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::Wsl,
                on_link_prefixes: vec![prefix],
                identified_network: Some(id_net.clone()),
                gateway: None,
                conflicting_evidence: false,
            },
        );
        cache_wsl.set_interface_correlation_evidence(
            9,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                on_link_prefixes: vec![prefix],
                identified_network: Some(id_net),
                gateway: None,
                conflicting_evidence: false,
            },
        );
        for iface in [&eth, &wifi] {
            cache_wsl.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-same".to_owned(),
                    tcp_port: 7443,
                    udp_port: None,
                    addresses: vec!["192.168.1.40".parse().unwrap()],
                    interface: iface.clone(),
                    ttl: Duration::from_secs(60),
                    browse_generation: gen_wsl,
                },
                std::slice::from_ref(&studio),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                t0,
            );
        }
        let wsl_snap = cache_wsl.snapshot_at(&no_proxy, t0);
        assert_eq!(wsl_snap.groups.len(), 2);
        assert!(wsl_snap.inferred_groups.is_empty());
        assert_eq!(
            wsl_snap.groups[0].interface_kind,
            LocalDiscoveryInterfaceKind::Wsl
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cross_interface_correlation_handles_dual_stack_multi_address_ambiguous_three_way_and_incompatible_prefixes()
     {
        let no_proxy = DirectProxies::given("", "");
        let studio = matched_remote("Studio", 0x33, 1);
        let t0 = tokio::time::Instant::now();
        let v4_prefix = IpPrefix::v4("192.168.10.0".parse().unwrap(), 24).unwrap();
        let v6_prefix = IpPrefix::v6("fd00:1234::".parse().unwrap(), 64).unwrap();
        let gw_ok = GatewayLinkLayerEvidence {
            gateway_ip: "192.168.10.1".parse().unwrap(),
            gateway_mac: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
            observed_at: t0,
            expires_at: t0 + Duration::from_secs(60),
            ambiguous: false,
        };

        // 1. Dual-stack (IPv4 + IPv6) under one rotating instance: matching sets merge cleanly.
        let cache_ds =
            LanDiscoveryCache::with_ttl_bounds(Duration::from_secs(1), Duration::from_secs(120));
        cache_ds.set_correlation_policy(CrossInterfaceCorrelationPolicy::enabled());
        let gen0 = cache_ds.browse_generation();
        let eth_ds = DiscoveryInterface {
            index: 4,
            name: "eth0".to_owned(),
            on_link_prefixes: vec![v4_prefix, v6_prefix],
        };
        let wifi_ds = DiscoveryInterface {
            index: 9,
            name: "wlan0".to_owned(),
            on_link_prefixes: vec![v4_prefix, v6_prefix],
        };
        for (idx, kind) in [
            (4, LocalDiscoveryInterfaceKind::PhysicalEthernet),
            (9, LocalDiscoveryInterfaceKind::PhysicalWifi),
        ] {
            cache_ds.set_interface_correlation_evidence(
                idx,
                InterfaceCorrelationEvidence {
                    kind,
                    on_link_prefixes: vec![v4_prefix, v6_prefix],
                    identified_network: None,
                    gateway: Some(gw_ok.clone()),
                    conflicting_evidence: false,
                },
            );
        }
        let v4_ip: IpAddr = "192.168.10.42".parse().unwrap();
        let v6_ip: IpAddr = "fd00:1234::42".parse().unwrap();
        for iface in [&eth_ds, &wifi_ds] {
            cache_ds.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-dual-stack".to_owned(),
                    tcp_port: 7443,
                    udp_port: NonZeroU16::new(7443),
                    addresses: vec![v4_ip, v6_ip],
                    interface: iface.clone(),
                    ttl: Duration::from_secs(90),
                    browse_generation: gen0,
                },
                std::slice::from_ref(&studio),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                t0,
            );
        }
        let merged_ds = cache_ds.snapshot_at(&no_proxy, t0);
        assert_eq!(merged_ds.inferred_groups.len(), 1);
        assert_eq!(merged_ds.inferred_groups[0].interface_indices, vec![4, 9]);
        assert_eq!(merged_ds.inferred_groups[0].shared_announcement_count, 1);

        // Dual-stack contradiction: conflicting IPv6 address on the same rotating instance splits.
        cache_ds.ingest_matched(
            &ObservedLanService {
                instance_name: "inst-dual-stack".to_owned(),
                tcp_port: 7443,
                udp_port: NonZeroU16::new(7443),
                addresses: vec!["fd00:1234::99".parse().unwrap()],
                interface: wifi_ds.clone(),
                ttl: Duration::from_secs(90),
                browse_generation: gen0,
            },
            std::slice::from_ref(&studio),
            DirectAddressPolicy::STANDARD,
            &no_proxy,
            t0,
        );
        assert!(
            cache_ds
                .snapshot_at(&no_proxy, t0)
                .inferred_groups
                .is_empty(),
            "conflicting address on the same dual-stack instance must not merge"
        );

        // 2. Ambiguous three-interface pairs (1 Ethernet matching 2 Wi-Fi adapters): 1:1
        //    disambiguation refuses to guess or transitively chain.
        let cache_3 =
            LanDiscoveryCache::with_ttl_bounds(Duration::from_secs(1), Duration::from_secs(120));
        cache_3.set_correlation_policy(CrossInterfaceCorrelationPolicy::enabled());
        let gen3 = cache_3.browse_generation();
        let eth = test_interface(4, "eth0", ("192.168.10.0", 24));
        let wifi_a = test_interface(9, "wlan0", ("192.168.10.0", 24));
        let wifi_b = test_interface(10, "wlan1", ("192.168.10.0", 24));
        for (idx, kind) in [
            (4, LocalDiscoveryInterfaceKind::PhysicalEthernet),
            (9, LocalDiscoveryInterfaceKind::PhysicalWifi),
            (10, LocalDiscoveryInterfaceKind::PhysicalWifi),
        ] {
            cache_3.set_interface_correlation_evidence(
                idx,
                InterfaceCorrelationEvidence {
                    kind,
                    on_link_prefixes: vec![v4_prefix],
                    identified_network: None,
                    gateway: Some(gw_ok.clone()),
                    conflicting_evidence: false,
                },
            );
        }
        for iface in [&eth, &wifi_a, &wifi_b] {
            cache_3.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-3way".to_owned(),
                    tcp_port: 7443,
                    udp_port: None,
                    addresses: vec![v4_ip],
                    interface: iface.clone(),
                    ttl: Duration::from_secs(90),
                    browse_generation: gen3,
                },
                std::slice::from_ref(&studio),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                t0,
            );
        }
        let snap_3 = cache_3.snapshot_at(&no_proxy, t0);
        assert_eq!(snap_3.groups.len(), 3);
        assert!(
            snap_3.inferred_groups.is_empty(),
            "ambiguous 3-interface correlation must stay separate"
        );

        // 3. Incompatible prefixes (/24 vs /16 covering the same IP): must stay separate.
        let cache_pfx =
            LanDiscoveryCache::with_ttl_bounds(Duration::from_secs(1), Duration::from_secs(120));
        cache_pfx.set_correlation_policy(CrossInterfaceCorrelationPolicy::enabled());
        let gen_pfx = cache_pfx.browse_generation();
        let wifi_16_prefix = IpPrefix::v4("192.168.0.0".parse().unwrap(), 16).unwrap();
        let wifi_16 = test_interface(9, "wlan0", ("192.168.0.0", 16));
        cache_pfx.set_interface_correlation_evidence(
            4,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalEthernet,
                on_link_prefixes: vec![v4_prefix],
                identified_network: None,
                gateway: Some(gw_ok.clone()),
                conflicting_evidence: false,
            },
        );
        cache_pfx.set_interface_correlation_evidence(
            9,
            InterfaceCorrelationEvidence {
                kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                on_link_prefixes: vec![wifi_16_prefix],
                identified_network: None,
                gateway: Some(gw_ok),
                conflicting_evidence: false,
            },
        );
        for iface in [&eth, &wifi_16] {
            cache_pfx.ingest_matched(
                &ObservedLanService {
                    instance_name: "inst-pfx".to_owned(),
                    tcp_port: 7443,
                    udp_port: None,
                    addresses: vec![v4_ip],
                    interface: iface.clone(),
                    ttl: Duration::from_secs(90),
                    browse_generation: gen_pfx,
                },
                std::slice::from_ref(&studio),
                DirectAddressPolicy::STANDARD,
                &no_proxy,
                t0,
            );
        }
        assert!(
            cache_pfx
                .snapshot_at(&no_proxy, t0)
                .inferred_groups
                .is_empty(),
            "incompatible prefixes (/24 vs /16) must not merge"
        );
    }
}
