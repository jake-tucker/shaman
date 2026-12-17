//! Shared foreground Bonjour LAN discovery bridge for the iOS thin Client
//! (Spec #1168 Phase 1, ADR-0120, #1175).
//!
//! Architectural boundary:
//! - Rust owns ALL private discovery secrets, constant-time BLAKE3 instance
//!   tag matching, TXT `q=<nonzero u16>` parsing, on-link interface
//!   confinement, proxy exclusion, monotonic `browse_generation` fencing,
//!   memory-only candidate caching, and bounded coalesced upgrade / suspended
//!   listener recovery scheduling.
//! - Swift owns ONLY the single shared foreground `NWBrowser`, interface-pinned
//!   `DNSServiceResolve` + `DNSServiceGetAddrInfo` for Rust-matched instances,
//!   OS interface prefix inspection, and device/window lifecycle & path events.
//! - Secrets never cross UniFFI, and no unpaired-device picker is ever exposed.
//! - Enabled by default after the coordinated Phase 1 cutover (#1177);
//!   `set_staged_enabled(false)` remains available for diagnostics and tests.

use std::{net::IpAddr, sync::Mutex, time::Duration};

use shaman_pairing::{
    DiscoveryInterface, IpPrefix, LanCandidateRejection, LanDiscoveryIngestOutcome,
    ObservedLanService, Redeemer, parse_discovery_txt_quic_port,
};
use tokio::{runtime::Handle, sync::watch};

/// DNS-SD service type browsed by Swift's `NWBrowser` (matches the built
/// `Info.plist` `NSBonjourServices` entry `_shaman._tcp`).
pub const BONJOUR_SERVICE_TYPE: &str = "_shaman._tcp";

/// Local network privacy / Bonjour permission state reported by iOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LanDiscoveryPermission {
    /// Permission has not been confirmed granted or denied yet.
    Unknown,
    /// `NWBrowser` entered `.ready` on the local network.
    Allowed,
    /// iOS confirmed local network access is denied (`kDNSServiceErr_PolicyDenied`).
    Denied,
}

/// Authoritative instruction pushed from Rust to Swift's single shared
/// foreground Bonjour coordinator.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LanDiscoveryDirective {
    /// Whether Swift should keep its single shared `NWBrowser` running now.
    pub should_browse: bool,
    /// Monotonic browse generation from `LanDiscoveryCache`. Every bump
    /// requires Swift to cancel stale browser/resolve tasks and stamp new
    /// callbacks with this generation.
    pub browse_generation: u64,
    /// Bonjour service type (`"_shaman._tcp"`).
    pub service_type: String,
    /// Current local network permission state.
    pub permission: LanDiscoveryPermission,
}

/// Hears changes to [`LanDiscoveryDirective`], at once and on every change.
#[uniffi::export(with_foreign)]
pub trait LanDiscoveryListener: Send + Sync {
    fn changed(&self, directive: LanDiscoveryDirective);
}

/// One IPv4 or IPv6 on-link subnet prefix configured on a local OS interface.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LanInterfacePrefix {
    /// Canonical interface or network IP string (e.g. `"192.168.1.10"` or `"fd00::1"`).
    pub address: String,
    /// Prefix length (`1..=32` for IPv4, `1..=128` for IPv6). `/0` and invalid
    /// values are rejected in Rust.
    pub prefix_len: u8,
}

/// Receiving network interface metadata passed from Swift to Rust for strict
/// on-link route confinement validation.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LanInterface {
    /// Nonzero OS interface index (`0` is rejected as uncertain confinement).
    pub index: u32,
    /// Non-empty OS interface name (e.g. `"en0"`).
    pub name: String,
    /// On-link IPv4/IPv6 prefixes configured on this interface. An empty list
    /// fails closed as uncertain confinement.
    pub on_link_prefixes: Vec<LanInterfacePrefix>,
}

/// One raw DNS-SD TXT key/value attribute extracted from `DNSServiceResolve`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LanTxtEntry {
    pub key: String,
    pub value: Option<Vec<u8>>,
}

/// Typed resolution output produced by interface-pinned `DNSServiceResolve` +
/// `DNSServiceGetAddrInfo` in Swift and validated wholly in Rust.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LanResolvedService {
    /// Unescaped 53-byte DNS-SD instance label `<b32(nonce)>-<b32(tag)>`.
    pub instance_name: String,
    /// Resolved SRV TCP port in host byte order (must be nonzero).
    pub tcp_port: u16,
    /// Raw DNS-SD TXT entries; Rust parses optional `q=<nonzero u16>` and
    /// ignores unknown or malformed hints cleanly.
    pub txt_records: Vec<LanTxtEntry>,
    /// Resolved IPv4/IPv6 address strings from `DNSServiceGetAddrInfo` on
    /// `interface.index`.
    pub addresses: Vec<String>,
    /// Receiving interface metadata and on-link prefixes.
    pub interface: LanInterface,
    /// Candidate TTL in seconds (`0` withdraws existing candidates for this
    /// instance on this interface).
    pub ttl_seconds: u32,
    /// Browse generation captured when the browse/resolve started.
    pub browse_generation: u64,
}

/// Rust decision returned before Swift spends any `DNSServiceResolve` or
/// `DNSServiceGetAddrInfo` query on a discovered Bonjour instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LanMatchDecision {
    /// Instance matched at least one paired Remote in the active browse
    /// generation: Swift may resolve it on that exact interface.
    Match,
    /// Instance did not match any paired Remote (or interface metadata was
    /// invalid): Swift MUST NOT resolve it.
    NoMatch,
    /// Callback carried a superseded `browse_generation` or browsing is
    /// currently inactive/denied: Swift MUST ignore it.
    StaleOrInactive,
}

/// Typed ingest status returned after Rust validates and ingests a resolved
/// Bonjour service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LanIngestStatus {
    Admitted,
    Withdrawn,
    RejectedPolicyDisabled,
    RejectedStaleGeneration,
    RejectedZeroPort,
    RejectedUncertainConfinement,
    RejectedUnmatchedInstance,
    RejectedNoEligibleOnLinkAddresses,
}

/// Summary of ingesting one [`LanResolvedService`] in Rust (never leaks
/// discovery secrets, remote fingerprints, or unpaired device metadata).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LanIngestReport {
    pub status: LanIngestStatus,
    pub admitted_count: u32,
    pub changed_remote_count: u32,
    pub skipped_proxy_count: u32,
    pub skipped_ineligible_or_off_link_count: u32,
}

/// Typed network path snapshot delivered by Swift's `NWPathMonitor`, capturing
/// connectivity, interface, and VPN transitions even while connectivity remains
/// satisfied.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkPathUpdate {
    pub has_path: bool,
    pub interface_signature: String,
    pub has_vpn: bool,
}

struct ControllerState {
    staged_enabled: bool,
    is_foreground: bool,
    has_network_path: bool,
    last_network_path: Option<NetworkPathUpdate>,
    permission: LanDiscoveryPermission,
}

impl ControllerState {
    /// Whether foreground LAN discovery is allowed to run right now (ignoring
    /// per-remote eligibility, checked separately on `Redeemer`).
    fn may_browse(&self, redeemer: &Redeemer) -> bool {
        self.staged_enabled
            && self.is_foreground
            && self.has_network_path
            && self.permission != LanDiscoveryPermission::Denied
            && redeemer.lan_discovery_cache().is_policy_enabled()
    }
}

/// Device-wide coordinator in `ThinClient` bridging Swift's single foreground
/// `NWBrowser` to `shaman-pairing::Redeemer` and `LanDiscoveryCache`.
pub(crate) struct LanDiscoveryController {
    redeemer: Redeemer,
    state: Mutex<ControllerState>,
    directive: watch::Sender<LanDiscoveryDirective>,
}

impl LanDiscoveryController {
    pub fn new(redeemer: Redeemer) -> Self {
        let initial_state = ControllerState {
            staged_enabled: true,
            is_foreground: false,
            has_network_path: true,
            last_network_path: None,
            permission: LanDiscoveryPermission::Unknown,
        };
        let initial_directive = Self::compute_directive(&redeemer, &initial_state);
        Self {
            redeemer,
            state: Mutex::new(initial_state),
            directive: watch::Sender::new(initial_directive),
        }
    }

    pub fn directive(&self) -> LanDiscoveryDirective {
        self.directive.borrow().clone()
    }

    pub fn watch(&self) -> watch::Receiver<LanDiscoveryDirective> {
        self.directive.subscribe()
    }

    pub fn is_foreground(&self) -> bool {
        self.lock().is_foreground
    }

    pub fn has_network_path(&self) -> bool {
        self.lock().has_network_path
    }

    pub fn is_staged_enabled(&self) -> bool {
        self.lock().staged_enabled
    }

    /// Enables or disables LAN discovery (enabled by default after the
    /// coordinated Phase 1 cutover, #1177).
    pub fn set_staged_enabled(&self, enabled: bool) -> LanDiscoveryDirective {
        let mut state = self.lock();
        if state.staged_enabled != enabled {
            state.staged_enabled = enabled;
            if !enabled {
                let _ = self.redeemer.note_lan_discovery_policy_change();
            }
        }
        self.publish_locked(&state)
    }

    /// Handles the app entering the foreground (`came_to_front`).
    ///
    /// - Genuine return from background (or initial foreground entry):
    ///   invalidates transient LAN candidates even at the same IP address,
    ///   bumps `browse_generation`, resets confirmed `Denied` to `Unknown` so
    ///   iOS re-checks Local Network permission after a trip to Settings, and
    ///   restarts browsing if eligible.
    /// - Return from a system overlay alone (`.active -> .inactive -> .active`
    ///   without an intervening `left_front`): leaves active browsing and fresh
    ///   LAN candidates intact.
    pub fn on_entered_front(&self) -> LanDiscoveryDirective {
        let mut state = self.lock();
        if !state.is_foreground {
            state.is_foreground = true;
            let _ = self.redeemer.note_system_wake();
            if state.permission == LanDiscoveryPermission::Denied {
                state.permission = LanDiscoveryPermission::Unknown;
                let _ = self.redeemer.set_lan_discovery_policy_enabled(true);
            }
        }
        self.publish_locked(&state)
    }

    /// Handles the last window leaving the foreground (`left_front`): stops
    /// browsing immediately, evicts transient LAN candidates, clears standing
    /// LAN carriers, and bumps `browse_generation` to fence late callbacks.
    pub fn on_left_front(&self) -> LanDiscoveryDirective {
        let mut state = self.lock();
        if state.is_foreground {
            state.is_foreground = false;
            let _ = self.redeemer.note_lan_discovery_policy_change();
        }
        self.publish_locked(&state)
    }

    /// Handles system wake (including same-address wake while in foreground):
    /// evicts all memory-only LAN candidates, clears ephemeral standing LAN
    /// carriers, bumps `browse_generation`, resets confirmed `Denied` to
    /// `Unknown` for a fresh permission check, and restarts browsing if
    /// eligible.
    pub fn on_system_wake(&self) -> LanDiscoveryDirective {
        let mut state = self.lock();
        let _ = self.redeemer.note_system_wake();
        if state.permission == LanDiscoveryPermission::Denied {
            state.permission = LanDiscoveryPermission::Unknown;
            let _ = self.redeemer.set_lan_discovery_policy_enabled(true);
        }
        self.publish_locked(&state)
    }

    /// Handles a network path or VPN update from `NWPathMonitor`.
    ///
    /// Compares `has_path`, `interface_signature`, and `has_vpn` against the
    /// last seen snapshot:
    /// - An identical consecutive snapshot is a strict no-op (zero cache
    ///   eviction, zero `browse_generation` bump, returns `changed = false`).
    /// - Any change in `has_path`, `interface_signature`, or `has_vpn` (or an
    ///   initial `has_path == false` snapshot) evicts transient LAN candidates,
    ///   clears standing LAN carriers, bumps `browse_generation`, and updates
    ///   the browse directive.
    pub fn on_network_path_updated(
        &self,
        update: NetworkPathUpdate,
    ) -> (bool, LanDiscoveryDirective) {
        let mut state = self.lock();
        if state.last_network_path.as_ref() == Some(&update) {
            return (false, self.publish_locked(&state));
        }
        let had_previous = state.last_network_path.is_some();
        state.has_network_path = update.has_path;
        state.last_network_path = Some(update);
        if had_previous || !state.has_network_path {
            let _ = self.redeemer.note_network_change();
        }
        (true, self.publish_locked(&state))
    }

    /// Handles a local network permission update reported by iOS.
    ///
    /// On confirmed `Denied`: disables LAN discovery policy in `Redeemer`
    /// (evicting memory-only LAN candidates, clearing standing LAN carriers,
    /// bumping `browse_generation`), stops affected browsing without a retry
    /// loop, and leaves Relays and other ways working.
    pub fn on_permission_changed(
        &self,
        permission: LanDiscoveryPermission,
    ) -> LanDiscoveryDirective {
        let mut state = self.lock();
        state.permission = permission;
        match permission {
            LanDiscoveryPermission::Denied => {
                let _ = self.redeemer.set_lan_discovery_policy_enabled(false);
            }
            LanDiscoveryPermission::Allowed | LanDiscoveryPermission::Unknown => {
                let _ = self.redeemer.set_lan_discovery_policy_enabled(true);
            }
        }
        self.publish_locked(&state)
    }

    /// Recomputes and broadcasts the directive after paired-Remote membership
    /// or discovery-secret changes.
    pub fn on_eligibility_changed(&self) -> LanDiscoveryDirective {
        let state = self.lock();
        self.publish_locked(&state)
    }

    /// Matches a discovered Bonjour instance name and interface against paired
    /// Remotes' private discovery secrets in Rust BEFORE Swift invokes
    /// `DNSServiceResolve` or `DNSServiceGetAddrInfo`.
    pub fn match_instance(
        &self,
        instance_name: &str,
        interface_index: u32,
        interface_name: &str,
        browse_generation: u64,
    ) -> LanMatchDecision {
        let state = self.lock();
        if !state.may_browse(&self.redeemer)
            || self.redeemer.lan_discovery_cache().browse_generation() != browse_generation
        {
            return LanMatchDecision::StaleOrInactive;
        }
        drop(state);

        if interface_index == 0 || interface_name.trim().is_empty() {
            return LanMatchDecision::NoMatch;
        }
        if self
            .redeemer
            .match_discovery_instance(instance_name)
            .is_empty()
        {
            LanMatchDecision::NoMatch
        } else {
            LanMatchDecision::Match
        }
    }

    /// Validates, filters, and ingests one typed resolved Bonjour service from
    /// Swift into the memory-only `LanDiscoveryCache` and triggers bounded
    /// coalesced relay-upgrade or suspended-listener recovery where changed.
    pub fn ingest_resolved(
        &self,
        service: LanResolvedService,
        runtime: &Handle,
        on_recovered: Option<std::sync::Arc<dyn Fn(String) + Send + Sync>>,
    ) -> LanIngestReport {
        {
            let state = self.lock();
            if !state.staged_enabled || state.permission == LanDiscoveryPermission::Denied {
                return LanIngestReport {
                    status: LanIngestStatus::RejectedPolicyDisabled,
                    admitted_count: 0,
                    changed_remote_count: 0,
                    skipped_proxy_count: 0,
                    skipped_ineligible_or_off_link_count: 0,
                };
            }
            if !state.may_browse(&self.redeemer) {
                return LanIngestReport {
                    status: LanIngestStatus::RejectedStaleGeneration,
                    admitted_count: 0,
                    changed_remote_count: 0,
                    skipped_proxy_count: 0,
                    skipped_ineligible_or_off_link_count: 0,
                };
            }
        }

        let udp_port = parse_discovery_txt_quic_port(
            service
                .txt_records
                .iter()
                .map(|entry| (entry.key.as_str(), entry.value.as_deref())),
        );
        let interface = parse_interface(service.interface);

        let mut addresses = Vec::with_capacity(service.addresses.len());
        let mut malformed_addresses = 0usize;
        for raw in &service.addresses {
            match raw.trim().parse::<IpAddr>() {
                Ok(ip) => addresses.push(ip),
                Err(_) => malformed_addresses += 1,
            }
        }

        let observed = ObservedLanService {
            instance_name: service.instance_name,
            tcp_port: service.tcp_port,
            udp_port,
            addresses,
            interface,
            ttl: Duration::from_secs(u64::from(service.ttl_seconds)),
            browse_generation: service.browse_generation,
        };

        let outcome = self.redeemer.ingest_lan_discovery(&observed);
        self.schedule_followups(&outcome, runtime, on_recovered);

        let total_skipped_ineligible = outcome
            .skipped_ineligible_or_off_link
            .saturating_add(malformed_addresses);
        let status = match outcome.rejected {
            Some(LanCandidateRejection::PolicyDisabled) => LanIngestStatus::RejectedPolicyDisabled,
            Some(LanCandidateRejection::StaleBrowseGeneration) => {
                LanIngestStatus::RejectedStaleGeneration
            }
            Some(LanCandidateRejection::ZeroPort) => LanIngestStatus::RejectedZeroPort,
            Some(LanCandidateRejection::UncertainConfinement) => {
                LanIngestStatus::RejectedUncertainConfinement
            }
            Some(LanCandidateRejection::UnmatchedInstance) => {
                LanIngestStatus::RejectedUnmatchedInstance
            }
            Some(LanCandidateRejection::NoEligibleOnLinkAddresses) => {
                LanIngestStatus::RejectedNoEligibleOnLinkAddresses
            }
            None if observed.ttl.is_zero() => LanIngestStatus::Withdrawn,
            None => LanIngestStatus::Admitted,
        };

        LanIngestReport {
            status,
            admitted_count: u32::try_from(outcome.admitted).unwrap_or(u32::MAX),
            changed_remote_count: u32::try_from(outcome.changed_remotes.len()).unwrap_or(u32::MAX),
            skipped_proxy_count: u32::try_from(outcome.skipped_proxy).unwrap_or(u32::MAX),
            skipped_ineligible_or_off_link_count: u32::try_from(total_skipped_ineligible)
                .unwrap_or(u32::MAX),
        }
    }

    /// Handles a Bonjour service-removed / goodbye event, fenced by
    /// `browse_generation`.
    pub fn remove_instance(
        &self,
        instance_name: &str,
        interface_index: u32,
        browse_generation: u64,
    ) -> u32 {
        if self.redeemer.lan_discovery_cache().browse_generation() != browse_generation {
            return 0;
        }
        let evicted = self
            .redeemer
            .lan_discovery_cache()
            .remove_instance(instance_name, interface_index);
        u32::try_from(evicted).unwrap_or(u32::MAX)
    }

    fn schedule_followups(
        &self,
        outcome: &LanDiscoveryIngestOutcome,
        runtime: &Handle,
        on_recovered: Option<std::sync::Arc<dyn Fn(String) + Send + Sync>>,
    ) {
        for (remote_name, _, _) in &outcome.changed_remotes {
            if self.redeemer.is_direct_suspended(remote_name) {
                let redeemer = self.redeemer.clone();
                let remote_name = remote_name.clone();
                let on_recovered = on_recovered.clone();
                runtime.spawn(async move {
                    if matches!(
                        redeemer.probe_suspended_remote_via_lan(&remote_name).await,
                        shaman_pairing::LanSuspendedProbeOutcome::Proved { .. }
                    ) && let Some(cb) = on_recovered
                    {
                        cb(remote_name);
                    }
                });
            } else if !self
                .redeemer
                .trigger_lan_upgrade_on_active_relay(remote_name)
                && self.redeemer.is_remote_unavailable(remote_name)
            {
                // Bounded coalesced LAN recovery probe for an unreachable
                // non-suspended remote (e.g. relay-less remote whose LAN IP
                // changed — ADR-0120, #1175). Never probes idle Available
                // remotes.
                let redeemer = self.redeemer.clone();
                let remote_name = remote_name.clone();
                let on_recovered = on_recovered.clone();
                runtime.spawn(async move {
                    if matches!(
                        redeemer
                            .probe_unreachable_remote_via_lan(&remote_name)
                            .await,
                        shaman_pairing::LanSuspendedProbeOutcome::Proved { .. }
                    ) && let Some(cb) = on_recovered
                    {
                        cb(remote_name);
                    }
                });
            }
        }
    }

    fn publish_locked(&self, state: &ControllerState) -> LanDiscoveryDirective {
        let next = Self::compute_directive(&self.redeemer, state);
        self.directive.send_if_modified(|current| {
            let changed = *current != next;
            *current = next.clone();
            changed
        });
        next
    }

    fn compute_directive(redeemer: &Redeemer, state: &ControllerState) -> LanDiscoveryDirective {
        let browse_generation = redeemer.lan_discovery_cache().browse_generation();
        let should_browse = state.may_browse(redeemer) && redeemer.has_discovery_eligible_remotes();
        LanDiscoveryDirective {
            should_browse,
            browse_generation,
            service_type: BONJOUR_SERVICE_TYPE.to_owned(),
            permission: state.permission,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControllerState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

fn parse_interface(interface: LanInterface) -> DiscoveryInterface {
    let mut on_link_prefixes = Vec::with_capacity(interface.on_link_prefixes.len());
    for prefix in interface.on_link_prefixes {
        let Ok(ip) = prefix.address.trim().parse::<IpAddr>() else {
            continue;
        };
        let parsed = match ip.to_canonical() {
            IpAddr::V4(v4) => IpPrefix::v4(v4, prefix.prefix_len),
            IpAddr::V6(v6) => IpPrefix::v6(v6, prefix.prefix_len),
        };
        if let Some(valid) = parsed {
            on_link_prefixes.push(valid);
        }
    }
    DiscoveryInterface {
        index: interface.index,
        name: interface.name.trim().to_owned(),
        on_link_prefixes,
    }
}
