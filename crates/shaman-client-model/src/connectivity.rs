//! Shared presentation models for Serving direct ways, all-peer disclosure,
//! LAN discovery state, passive connection details, and bounded Check
//! connectivity across CLI, TUI, desktop, and thin-client surfaces
//! (Spec #1168 Phase 1, ADRs 0119, 0120, 0124, #1176).
//!
//! Invariants:
//! - Opening connection or serving details is strictly passive: it reads local
//!   observations and never initiates network probes.
//! - Actual TCP listener state, LAN discovery state, Peer/Remote access
//!   (including paused access), and offered ways are presented separately.
//! - Phase 1 makes zero UDP / QUIC availability claims.
//! - Discovery secrets, nonces, tags, and credentials never appear in any
//!   summary, details view, or copyable output.
//! - Compatibility guidance names the side to update and never says "version"
//!   or "floor" (ADR-0078).
//! - A wrong server identity pin fails only that attempt and never reports the
//!   pairing as revoked (ADR-0120).

use std::{collections::HashSet, net::SocketAddr, time::Duration};

use shaman_protocol::{
    DirectAddressPolicy, DirectEndpointKey, DirectHostnameEndpoint, DirectIpEndpoint, DirectPorts,
    HostnameProvenance, HostnameSpec, IpProvenance, ListenerState, MAX_DIRECT_ADDRESSES,
    MAX_DIRECT_HOSTNAMES, MAX_TOLD_RELAYS, ManualIpEndpoint, Remote, RemoteStatus, ServingSettings,
    UnreachableReason, Way,
};

use crate::remote_access::{Barred, RemoteAccess};

/// Shared bounded Check connectivity limits (Spec #1168 Phase 1, ADR-0119).
pub const CHECK_MAX_CONCURRENT_DIRECT_ATTEMPTS: usize = 4;

/// Shared bounded Check connectivity overall deadline (Spec #1168 Phase 1).
pub const CHECK_TOTAL_DEADLINE: Duration = Duration::from_secs(10);

/// Disclosure shown before invite issuance and in serving settings whenever the
/// serving listener is open (ADR-0119, #1068, #1176).
pub const ALL_PEER_DISCLOSURE: &str = "While the serving listener is open, live addresses and \
    hostnames are shared with every enrolled peer, including paused and relay-only peers.";

/// Clarification shown beside the automatic-direct-ways omission control
/// (`--no-addresses` / `/serve` toggle).
pub const OMIT_AUTOMATIC_DIRECT_NOTE: &str = "Leaving automatic direct ways out omits them from \
    this invite alone. To keep addresses private from paired peers, turn off the serving listener.";

/// Stale-invite warning shown when listener bind/port or automatic direct ways
/// change after an invite was issued.
pub const STALE_INVITE_WARNING: &str = "Direct addresses or the serving listener changed since \
    this invite was issued. Regenerate to include the current ways.";

/// Wrong-pin attempt feedback: explicitly distinct from authenticated
/// revocation so a wrong identity never claims the pairing was revoked.
pub const WRONG_PIN_ATTEMPT_MESSAGE: &str = "Wrong server identity on this attempt. The saved \
    pairing is still intact.";

/// Paused-access guidance shown separately from connection state.
pub const PAUSED_ACCESS_REMEDY: &str = "Access is paused on that server. Ask its owner to resume \
    access there.";

/// Confirmed local-network permission denial guidance (ADR-0120, #1175).
pub const LOCAL_NETWORK_PERMISSION_REMEDY: &str = "Local network access is turned off. Allow local \
    network access in Settings to find paired servers on this network.";

/// Closed-listener guidance when direct ways are suspended by the serving peer.
pub const LISTENER_CLOSED_REMEDY: &str = "The serving listener is off on that server. Turn on the \
    serving listener there to accept direct connections.";

/// Shared bounded Check connectivity action label (sentence-cased, ADR-0124).
pub const CHECK_CONNECTIVITY_LABEL: &str = "Check connectivity";

/// Snapshot of the Serving listener's actual TCP state (Phase 1 makes no UDP
/// claims).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TcpListenerSummary {
    Off,
    Open {
        address: SocketAddr,
        reachable_by_others: bool,
    },
    Failed {
        reason: String,
    },
}

impl TcpListenerSummary {
    pub fn from_listener(listener: &ListenerState) -> Self {
        match listener {
            ListenerState::Off => Self::Off,
            ListenerState::Open { address } => Self::Open {
                address: *address,
                reachable_by_others: listener.reachable_by_others(),
            },
            ListenerState::Failed { reason } => Self::Failed {
                reason: reason.clone(),
            },
        }
    }

    pub fn is_open_reachable(&self) -> bool {
        matches!(
            self,
            Self::Open {
                reachable_by_others: true,
                ..
            }
        )
    }

    /// Concise passive sentence describing the actual TCP listener without any
    /// UDP claims.
    pub fn words(&self) -> String {
        match self {
            Self::Off => "off".to_owned(),
            Self::Open {
                address,
                reachable_by_others: true,
            } => format!("listening on TCP {address}"),
            Self::Open {
                address,
                reachable_by_others: false,
            } => format!("listening on TCP {address} (this machine only)"),
            Self::Failed { reason } => format!("failed to listen on TCP: {reason}"),
        }
    }
}

/// Passive LAN discovery state on a Serving Server. Never carries any
/// discovery secret, nonce, or tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServingDiscoveryState {
    /// Serving itself is turned off.
    ServingOff,
    /// `serving.discovery` is set to `false`: direct connections stay
    /// available, LAN advertising is off.
    OffBySetting,
    /// `serving.discovery` is enabled, but the serving TCP listener is off or
    /// unreachable from other machines.
    WaitingForListener,
    /// `serving.discovery` is enabled and the listener is open, but no peer is
    /// enrolled yet.
    WaitingForPeers,
    /// `serving.discovery` is enabled, the listener is open, and peers are
    /// enrolled, waiting on coordinated Phase 1 cutover to publish on LAN.
    StagedReady,
    /// Actively advertising on eligible LAN interfaces (post-cutover).
    Advertising,
}

impl ServingDiscoveryState {
    /// Computes the passive discovery state from Serving settings, actual TCP
    /// listener state, peer count, and whether live LAN publication is active.
    pub fn of(
        settings: &ServingSettings,
        listener: &ListenerState,
        peer_count: usize,
        live_publishing_enabled: bool,
    ) -> Self {
        if !settings.enabled {
            return Self::ServingOff;
        }
        if !settings.discovery {
            return Self::OffBySetting;
        }
        if !listener.reachable_by_others() {
            return Self::WaitingForListener;
        }
        if peer_count == 0 {
            return Self::WaitingForPeers;
        }
        if live_publishing_enabled {
            Self::Advertising
        } else {
            Self::StagedReady
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::ServingOff => "off (serving is off)",
            Self::OffBySetting => "off (direct connections stay available)",
            Self::WaitingForListener => "inactive (serving listener is not open on the network)",
            Self::WaitingForPeers => "idle (no paired peers yet)",
            Self::StagedReady => "enabled (ready for local network advertising)",
            Self::Advertising => "advertising for paired peers on the local network",
        }
    }
}

/// Passive local summary of how this machine serves: actual TCP listener,
/// discovery state, configured hostnames, relays, peer count, and all-peer
/// disclosure notice. Strictly local and passive (never dials, never exposes
/// discovery secrets, and makes no UDP claims in Phase 1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PassiveServingSummary {
    pub serving_enabled: bool,
    pub tcp_listener: TcpListenerSummary,
    pub discovery: ServingDiscoveryState,
    pub configured_hostnames: Vec<String>,
    pub serving_relays: Vec<String>,
    pub peer_count: usize,
    pub disclosure: Option<&'static str>,
}

impl PassiveServingSummary {
    pub fn of(
        settings: &ServingSettings,
        listener: &ListenerState,
        serving_relays: Vec<String>,
        peer_count: usize,
        live_publishing_enabled: bool,
    ) -> Self {
        let tcp_listener = TcpListenerSummary::from_listener(listener);
        let discovery =
            ServingDiscoveryState::of(settings, listener, peer_count, live_publishing_enabled);
        let disclosure =
            (settings.enabled && tcp_listener.is_open_reachable()).then_some(ALL_PEER_DISCLOSURE);
        Self {
            serving_enabled: settings.enabled,
            tcp_listener,
            discovery,
            configured_hostnames: settings.hostnames.clone(),
            serving_relays,
            peer_count,
            disclosure,
        }
    }

    /// Formats the passive local Serving summary for `shaman server status`.
    /// Never dials, never prints discovery material, and makes no UDP claims.
    pub fn cli_status_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let state = if self.serving_enabled { "on" } else { "off" };
        lines.push(format!(
            "Serving: {state} ({} paired {})",
            self.peer_count,
            if self.peer_count == 1 {
                "peer"
            } else {
                "peers"
            }
        ));
        lines.push(format!("TCP listener: {}", self.tcp_listener.words()));
        lines.push(format!("LAN discovery: {}", self.discovery.words()));
        let hostnames = if self.configured_hostnames.is_empty() {
            "none".to_owned()
        } else {
            self.configured_hostnames.join(", ")
        };
        lines.push(format!("Configured hostnames: {hostnames}"));
        let relays = if self.serving_relays.is_empty() {
            "none".to_owned()
        } else {
            self.serving_relays.join(", ")
        };
        lines.push(format!("Serving relays: {relays}"));
        if let Some(disclosure) = self.disclosure {
            lines.push(format!("Disclosure: {disclosure}"));
        }
        lines
    }
}

/// Fingerprint of the live direct-way inputs captured when an invite is issued,
/// used to detect when an issued invite has become stale after listener or
/// address changes while keeping the issued invite string itself fixed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectOfferFingerprint {
    pub listener_tcp: Option<SocketAddr>,
    pub automatic_ips: Vec<SocketAddr>,
    pub configured_hostnames: Vec<String>,
}

impl DirectOfferFingerprint {
    pub fn new(
        listener: &ListenerState,
        mut automatic_ips: Vec<SocketAddr>,
        configured_hostnames: Vec<String>,
    ) -> Self {
        automatic_ips.sort_unstable();
        automatic_ips.dedup();
        let listener_tcp = match listener {
            ListenerState::Open { address } if listener.reachable_by_others() => Some(*address),
            _ => None,
        };
        Self {
            listener_tcp,
            automatic_ips,
            configured_hostnames,
        }
    }
}

/// Tracks a single fixed issued invite string across copy, QR, and interactive
/// delivery, detecting staleness when live addresses or listener state change
/// after issuance so the user can explicitly regenerate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixedIssuedInvite {
    invite: String,
    issued_against: DirectOfferFingerprint,
    included_automatic_direct: bool,
}

impl FixedIssuedInvite {
    pub fn new(
        invite: String,
        issued_against: DirectOfferFingerprint,
        included_automatic_direct: bool,
    ) -> Self {
        Self {
            invite,
            issued_against,
            included_automatic_direct,
        }
    }

    /// Exact fixed invite string used for clipboard copy.
    pub fn copy_text(&self) -> &str {
        &self.invite
    }

    /// Exact fixed invite string encoded into the QR code.
    pub fn qr_text(&self) -> &str {
        &self.invite
    }

    /// Exact fixed invite string delivered over interactive pairing.
    pub fn interactive_text(&self) -> &str {
        &self.invite
    }

    /// Whether live addresses or listener state have drifted since issuance.
    /// An invite that omitted automatic direct ways is only stale if the
    /// listener closed or changed port while direct ways depended on it.
    pub fn is_stale(&self, current: &DirectOfferFingerprint) -> bool {
        if self.included_automatic_direct {
            &self.issued_against != current
        } else {
            self.issued_against.listener_tcp != current.listener_tcp
        }
    }

    /// Warning text shown when [`Self::is_stale`] is true.
    pub fn stale_warning(&self, current: &DirectOfferFingerprint) -> Option<&'static str> {
        self.is_stale(current).then_some(STALE_INVITE_WARNING)
    }
}

/// Provenance of one way shown in a staged invite draft or passive remote
/// details view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedWayOrigin {
    AutomaticIp,
    ManualIp,
    ConfiguredHostname,
    InviteOnlyHostname,
    Relay,
    Wsl,
}

impl PresentedWayOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::AutomaticIp => "automatic address",
            Self::ManualIp => "manual address",
            Self::ConfiguredHostname => "configured hostname",
            Self::InviteOnlyHostname => "invite-only hostname",
            Self::Relay => "relay",
            Self::Wsl => "WSL",
        }
    }
}

/// One materialized way in a staged invite offer preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedOfferedWay {
    pub address: String,
    pub origin: PresentedWayOrigin,
}

/// Why a staged invite draft cannot be issued.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InviteOfferProblem {
    NoUsableWays,
    ListenerClosedForDirectExtras,
    TooManyAddresses { count: usize, limit: usize },
    TooManyHostnames { count: usize, limit: usize },
    TooManyRelays { count: usize, limit: usize },
    DuplicateWay { address: String },
}

impl InviteOfferProblem {
    pub fn message(&self) -> String {
        match self {
            Self::NoUsableWays => "This invite has no usable way to reach this server. Turn on \
                the serving listener, add a hostname or manual address, choose a relay, or \
                include WSL."
                .to_owned(),
            Self::ListenerClosedForDirectExtras => "Direct hostnames and manual IP addresses \
                cannot be offered while the serving listener is off. Turn on the serving listener \
                or issue a relay-only or WSL-only invite."
                .to_owned(),
            Self::TooManyAddresses { count, limit } => format!(
                "This invite includes {count} direct addresses, exceeding the limit of {limit}. \
                 Omit automatic direct ways or reduce manual addresses."
            ),
            Self::TooManyHostnames { count, limit } => format!(
                "This invite includes {count} hostnames, exceeding the limit of {limit}. Remove \
                 extra hostnames before issuing."
            ),
            Self::TooManyRelays { count, limit } => format!(
                "This invite includes {count} relays, exceeding the limit of {limit}. Choose fewer \
                 relays before issuing."
            ),
            Self::DuplicateWay { address } => {
                format!("{address} is already listed in this invite.")
            }
        }
    }
}

/// Staged invite offer draft replacing per-IP checkboxes with a single toggle
/// to omit automatic direct ways, while supporting configured names,
/// invite-only names, manual IP endpoints, relays, and WSL opt-in / WSL-only
/// rules (Spec #1168 Phase 1, ADR-0119, #1176).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StagedInviteDraft {
    pub listener: ListenerState,
    pub automatic_ips: Vec<SocketAddr>,
    pub configured_hostnames: Vec<HostnameSpec>,
    /// Equivalent to `--no-addresses`: omits automatic listener IPs and
    /// configured persistent hostnames from this invite alone.
    pub omit_automatic_direct: bool,
    pub invite_only_hostnames: Vec<HostnameSpec>,
    pub manual_ips: Vec<ManualIpEndpoint>,
    pub relays: Vec<String>,
    pub wsl_port: Option<u32>,
    /// `None` follows the opt-in rule (pre-selected only when WSL is the sole
    /// enabled way); `Some(bool)` is an explicit user override.
    pub wsl_choice: Option<bool>,
}

impl StagedInviteDraft {
    /// Whether the WSL way is selected under the opt-in / WSL-only rule.
    pub fn wsl_selected(&self) -> bool {
        if self.wsl_port.is_none() {
            return false;
        }
        let has_other_offerable = self.has_automatic_direct_candidates()
            || !self.invite_only_hostnames.is_empty()
            || !self.manual_ips.is_empty()
            || !self.relays.is_empty();
        self.wsl_choice.unwrap_or(!has_other_offerable)
    }

    /// Whether the open listener currently has eligible automatic IPs or
    /// configured hostnames.
    pub fn has_automatic_direct_candidates(&self) -> bool {
        self.open_listener_ports().is_some()
            && (!self.eligible_automatic_ips().is_empty() || !self.configured_hostnames.is_empty())
    }

    /// Open listener's actual TCP port when listening on a network-reachable
    /// address.
    pub fn open_listener_ports(&self) -> Option<DirectPorts> {
        match &self.listener {
            ListenerState::Open { address } if self.listener.reachable_by_others() => {
                DirectPorts::from_tcp(address.port()).ok()
            }
            _ => None,
        }
    }

    /// Eligible automatic IPs normalized under `DirectAddressPolicy::STANDARD`
    /// and stamped with the open listener's actual TCP port.
    pub fn eligible_automatic_ips(&self) -> Vec<DirectIpEndpoint> {
        let Some(ports) = self.open_listener_ports() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for addr in &self.automatic_ips {
            let mut stamped = *addr;
            stamped.set_port(ports.tcp.get());
            if let Ok(ep) = DirectIpEndpoint::new(
                stamped,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::STANDARD,
            ) && seen.insert(ep.key())
            {
                out.push(ep);
            }
        }
        out.sort_by_key(DirectIpEndpoint::key);
        out
    }

    /// Disclosure notice required before issuance whenever the serving listener
    /// is open on the network.
    pub fn disclosure_notice(&self) -> Option<&'static str> {
        self.open_listener_ports().map(|_| ALL_PEER_DISCLOSURE)
    }

    /// Builds the effective staged offer ways or returns the exact local
    /// validation failure (never truncating).
    pub fn materialize_ways(&self) -> Result<Vec<PresentedOfferedWay>, InviteOfferProblem> {
        let listener_ports = self.open_listener_ports();
        if listener_ports.is_none()
            && (!self.invite_only_hostnames.is_empty() || !self.manual_ips.is_empty())
        {
            return Err(InviteOfferProblem::ListenerClosedForDirectExtras);
        }

        let mut ways = Vec::new();
        let mut ip_count = 0usize;
        let mut hostname_count = 0usize;

        if let Some(ports) = listener_ports {
            if !self.omit_automatic_direct {
                let auto_ips = self.eligible_automatic_ips();
                ip_count += auto_ips.len();
                for ep in auto_ips {
                    ways.push(PresentedOfferedWay {
                        address: ep.to_string(),
                        origin: PresentedWayOrigin::AutomaticIp,
                    });
                }

                let mut seen_persistent = HashSet::new();
                for spec in &self.configured_hostnames {
                    let Some(ep) = spec.materialize(HostnameProvenance::Persistent, Some(ports))
                    else {
                        continue;
                    };
                    if !seen_persistent.insert(ep.key()) {
                        return Err(InviteOfferProblem::DuplicateWay {
                            address: ep.to_string(),
                        });
                    }
                    hostname_count += 1;
                    ways.push(PresentedOfferedWay {
                        address: ep.to_string(),
                        origin: PresentedWayOrigin::ConfiguredHostname,
                    });
                }
            }

            let mut seen_manual_ip = HashSet::new();
            for manual in &self.manual_ips {
                if !seen_manual_ip.insert(manual.key()) {
                    return Err(InviteOfferProblem::DuplicateWay {
                        address: manual.to_string(),
                    });
                }
                ip_count += 1;
                ways.push(PresentedOfferedWay {
                    address: manual.to_string(),
                    origin: PresentedWayOrigin::ManualIp,
                });
            }

            let mut seen_invite_host = HashSet::new();
            for spec in &self.invite_only_hostnames {
                let Some(ep) = spec.materialize(HostnameProvenance::InviteOnly, Some(ports)) else {
                    continue;
                };
                if !seen_invite_host.insert(ep.key()) {
                    return Err(InviteOfferProblem::DuplicateWay {
                        address: ep.to_string(),
                    });
                }
                hostname_count += 1;
                ways.push(PresentedOfferedWay {
                    address: ep.to_string(),
                    origin: PresentedWayOrigin::InviteOnlyHostname,
                });
            }
        }

        if ip_count > MAX_DIRECT_ADDRESSES {
            return Err(InviteOfferProblem::TooManyAddresses {
                count: ip_count,
                limit: MAX_DIRECT_ADDRESSES,
            });
        }
        if hostname_count > MAX_DIRECT_HOSTNAMES {
            return Err(InviteOfferProblem::TooManyHostnames {
                count: hostname_count,
                limit: MAX_DIRECT_HOSTNAMES,
            });
        }

        let mut seen_relays = HashSet::new();
        for relay in &self.relays {
            if !seen_relays.insert(relay.clone()) {
                return Err(InviteOfferProblem::DuplicateWay {
                    address: relay.clone(),
                });
            }
            ways.push(PresentedOfferedWay {
                address: relay.clone(),
                origin: PresentedWayOrigin::Relay,
            });
        }
        if seen_relays.len() > MAX_TOLD_RELAYS {
            return Err(InviteOfferProblem::TooManyRelays {
                count: seen_relays.len(),
                limit: MAX_TOLD_RELAYS,
            });
        }

        if self.wsl_selected()
            && let Some(port) = self.wsl_port
        {
            ways.push(PresentedOfferedWay {
                address: Way::Wsl { port }.to_string(),
                origin: PresentedWayOrigin::Wsl,
            });
        }

        if ways.is_empty() {
            return Err(InviteOfferProblem::NoUsableWays);
        }

        Ok(ways)
    }

    /// Captures the live direct-way fingerprint for stale-invite detection.
    pub fn direct_fingerprint(&self) -> DirectOfferFingerprint {
        let ips = self
            .eligible_automatic_ips()
            .into_iter()
            .map(|ep| ep.tcp_socket_addr())
            .collect();
        let names = self
            .configured_hostnames
            .iter()
            .map(ToString::to_string)
            .collect();
        DirectOfferFingerprint::new(&self.listener, ips, names)
    }
}

/// Passive browsing-side LAN discovery state (never contains discovery secrets
/// or unpaired device lists).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowsingDiscoveryState {
    /// LAN discovery browsing is staged off until cutover.
    StagedOff,
    /// Actively listening for paired servers on the local network.
    Browsing,
    /// Idle (for example no paired servers eligible for LAN discovery).
    Idle,
    /// Device has no network path.
    Offline,
    /// OS confirmed local network permission is denied; offer Settings remedy.
    PermissionDenied,
}

impl BrowsingDiscoveryState {
    pub fn words(self) -> &'static str {
        match self {
            Self::StagedOff => "not active yet",
            Self::Browsing => "looking for paired servers on the local network",
            Self::Idle => "idle",
            Self::Offline => "offline",
            Self::PermissionDenied => "local network access denied",
        }
    }

    pub fn remedy(self) -> Option<&'static str> {
        matches!(self, Self::PermissionDenied).then_some(LOCAL_NETWORK_PERMISSION_REMEDY)
    }
}

/// Passive per-way standing in remote connection details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedWayStanding {
    /// Opening details is passive: not checked since details opened or since
    /// the last network/pairing/way change expired prior check evidence.
    NotChecked,
    /// Explicit bounded Check connectivity is currently running.
    Checking,
    /// Way answered an explicit check or authenticated request.
    Answering,
    /// Way did not answer the check.
    NotAnswering,
    /// A server answered with a different identity pin: attempt failed alone,
    /// saved pairing remains intact (never says "revoked").
    WrongPin,
    /// Relay requires a login on this device before use.
    LoginNeeded,
    /// Relay login on this device belongs to another account.
    OtherAccount,
    /// Relay is offered by the remote but not added on this server.
    NotAddedHere,
    /// Direct ways are suspended because the serving listener is closed.
    SuspendedListenerClosed,
}

impl PresentedWayStanding {
    pub fn words(self) -> &'static str {
        match self {
            Self::NotChecked => "not checked",
            Self::Checking => "checking…",
            Self::Answering => "answering",
            Self::NotAnswering => "not answering",
            Self::WrongPin => "wrong server identity",
            Self::LoginNeeded => "login needed",
            Self::OtherAccount => "under another account",
            Self::NotAddedHere => "not added here",
            Self::SuspendedListenerClosed => "suspended (serving listener off)",
        }
    }
}

/// Actionable remedy surfaced beside passive connection details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectivityRemedy {
    LogInAtRelay { relay: String, message: String },
    AddRelay { relay: String, message: String },
    OpenLocalNetworkSettings { message: String },
    EnableServingListener { message: String },
    ResumePausedAccess { message: String },
    WrongPinAttempt { message: String },
    UpdateRemote { message: String },
    UpdateHere { message: String },
}

impl ConnectivityRemedy {
    pub fn message(&self) -> &str {
        match self {
            Self::LogInAtRelay { message, .. }
            | Self::AddRelay { message, .. }
            | Self::OpenLocalNetworkSettings { message }
            | Self::EnableServingListener { message }
            | Self::ResumePausedAccess { message }
            | Self::WrongPinAttempt { message }
            | Self::UpdateRemote { message }
            | Self::UpdateHere { message } => message,
        }
    }
}

/// One way displayed inside passive remote connection details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedWay {
    pub address: String,
    pub origin: PresentedWayOrigin,
    pub standing: PresentedWayStanding,
    pub remedy: Option<ConnectivityRemedy>,
}

/// Passive connection status of a paired Remote, strictly separated from its
/// access grant and never using the words "version" or "floor".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteConnectionState {
    Connected,
    Unreachable,
    Revoked,
    RemoteNeedsUpdate,
    ThisSideNeedsUpdate,
}

impl RemoteConnectionState {
    pub fn from_status(status: RemoteStatus) -> Self {
        match status {
            RemoteStatus::Available => Self::Connected,
            RemoteStatus::Unavailable => Self::Unreachable,
            RemoteStatus::Revoked => Self::Revoked,
            RemoteStatus::Behind => Self::RemoteNeedsUpdate,
            RemoteStatus::Ahead => Self::ThisSideNeedsUpdate,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Unreachable => "Unreachable",
            Self::Revoked => "Revoked",
            Self::RemoteNeedsUpdate => "Update Shaman there",
            Self::ThisSideNeedsUpdate => "Update Shaman here",
        }
    }
}

/// Access standing of a paired Remote, shown independently of whether the
/// connection is up (so "Connected" and "Access paused" coexist cleanly).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedAccess {
    pub label: String,
    pub paused: bool,
    pub remedy: Option<String>,
}

impl PresentedAccess {
    pub fn of(remote: &Remote) -> Self {
        let access = RemoteAccess::of(remote);
        match access.barred() {
            Some(Barred::Paused) => Self {
                label: "Access paused".to_owned(),
                paused: true,
                remedy: Some(PAUSED_ACCESS_REMEDY.to_owned()),
            },
            _ => Self {
                label: access
                    .summary()
                    .unwrap_or_else(|| "Access unknown".to_owned()),
                paused: false,
                remedy: None,
            },
        }
    }
}

/// Passive details snapshot for one paired Remote across TUI `/connect`,
/// desktop details, and thin-client device screen (ADR-0124, #1176).
///
/// Never exposes discovery secrets, never performs network I/O on construction,
/// and makes zero UDP claims in Phase 1.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PassiveRemoteDetails {
    pub name: String,
    pub connection: RemoteConnectionState,
    pub access: PresentedAccess,
    pub discovery: BrowsingDiscoveryState,
    pub ways: Vec<PresentedWay>,
    pub checking: bool,
    pub remedies: Vec<ConnectivityRemedy>,
}

impl PassiveRemoteDetails {
    /// Builds passive remote details from locally known state alone.
    pub fn from_local(
        remote: &Remote,
        discovery: BrowsingDiscoveryState,
        ways: Vec<PresentedWay>,
        unreachable_reason: Option<&UnreachableReason>,
        checking: bool,
    ) -> Self {
        let connection = RemoteConnectionState::from_status(remote.status);
        let access = PresentedAccess::of(remote);
        let mut remedies = Vec::new();

        if access.paused {
            remedies.push(ConnectivityRemedy::ResumePausedAccess {
                message: PAUSED_ACCESS_REMEDY.to_owned(),
            });
        }
        if let Some(remedy) = discovery.remedy() {
            remedies.push(ConnectivityRemedy::OpenLocalNetworkSettings {
                message: remedy.to_owned(),
            });
        }
        match connection {
            RemoteConnectionState::RemoteNeedsUpdate => {
                remedies.push(ConnectivityRemedy::UpdateRemote {
                    message: format!(
                        "{} runs an older Shaman. Update Shaman there to connect.",
                        remote.name
                    ),
                });
            }
            RemoteConnectionState::ThisSideNeedsUpdate => {
                remedies.push(ConnectivityRemedy::UpdateHere {
                    message: format!(
                        "Update Shaman on this machine to connect to {}.",
                        remote.name
                    ),
                });
            }
            _ => {}
        }
        if let Some(UnreachableReason::RelayLoginNeeded { relay }) = unreachable_reason {
            remedies.push(ConnectivityRemedy::LogInAtRelay {
                relay: relay.clone(),
                message: format!(
                    "Log in at {relay} to reach {} through this relay.",
                    remote.name
                ),
            });
        }
        for way in &ways {
            if let Some(remedy) = &way.remedy
                && !remedies.contains(remedy)
            {
                remedies.push(remedy.clone());
            }
        }

        Self {
            name: remote.name.clone(),
            connection,
            access,
            discovery,
            ways,
            checking,
            remedies,
        }
    }

    /// Formats a compact, passive, secret-free textual summary (zero UDP
    /// claims, zero discovery material).
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Connection: {}", self.connection.label()),
            format!("Access: {}", self.access.label),
            format!("LAN discovery: {}", self.discovery.words()),
        ];
        if self.ways.is_empty() {
            lines.push("Ways: none saved".to_owned());
        } else {
            lines.push("Ways:".to_owned());
            for way in &self.ways {
                lines.push(format!(
                    "  {} ({}) · {}",
                    way.address,
                    way.origin.label(),
                    way.standing.words()
                ));
            }
        }
        for remedy in &self.remedies {
            lines.push(remedy.message().to_owned());
        }
        lines
    }
}

/// Converts a materialized direct endpoint key into a canonical string for
/// deduplication across automatic and manual origins.
pub fn direct_endpoint_label(endpoint: &DirectHostnameEndpoint) -> String {
    endpoint.to_string()
}

/// Canonical deduplication key helper for staged direct endpoints.
pub fn direct_key_of_ip(endpoint: &DirectIpEndpoint) -> DirectEndpointKey {
    endpoint.direct_key()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use shaman_protocol::{PeerGrantPreset, PostureCeiling};

    use super::*;

    fn sample_remote(status: RemoteStatus, paused: bool) -> Remote {
        Remote {
            name: "workstation".to_owned(),
            ways: vec![
                Way::Direct("192.168.1.20:7777".parse().unwrap()),
                Way::Relay("https://relay.example.com".to_owned()),
            ],
            fingerprint: "a".repeat(64),
            status,
            icon: None,
            capabilities: Some(if paused {
                Vec::new()
            } else {
                PeerGrantPreset::Operate.grant().capabilities().to_vec()
            }),
            posture_ceiling: Some(PostureCeiling::Routine),
            identity: None,
        }
    }

    #[test]
    fn staged_invite_draft_omits_automatic_ways_preserves_extras_relays_and_wsl_opt_in() {
        let open = ListenerState::Open {
            address: "[::]:7777".parse().unwrap(),
        };
        let mut draft = StagedInviteDraft {
            listener: open.clone(),
            automatic_ips: vec![
                "192.168.1.20:7777".parse().unwrap(),
                "[fe80::1]:7777".parse().unwrap(), // link-local filtered
                "169.254.1.2:7777".parse().unwrap(), // IPv4 link-local filtered
            ],
            configured_hostnames: vec![HostnameSpec::parse("Box.Example").unwrap()],
            omit_automatic_direct: false,
            invite_only_hostnames: vec![HostnameSpec::parse("Edge.Example:443").unwrap()],
            manual_ips: vec![
                ManualIpEndpoint::parse("198.51.100.10:8443", DirectAddressPolicy::STANDARD)
                    .unwrap(),
            ],
            relays: vec!["https://relay.example.com".to_owned()],
            wsl_port: Some(0x5348_0001),
            wsl_choice: None, // opt-in when other ways exist
        };
        assert!(!draft.wsl_selected());
        assert_eq!(draft.disclosure_notice(), Some(ALL_PEER_DISCLOSURE));

        let ways = draft.materialize_ways().unwrap();
        let labels: Vec<(&str, PresentedWayOrigin)> = ways
            .iter()
            .map(|w| (w.address.as_str(), w.origin))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("192.168.1.20:7777", PresentedWayOrigin::AutomaticIp),
                ("Box.Example:7777", PresentedWayOrigin::ConfiguredHostname),
                ("198.51.100.10:8443", PresentedWayOrigin::ManualIp),
                ("Edge.Example:443", PresentedWayOrigin::InviteOnlyHostname),
                ("https://relay.example.com", PresentedWayOrigin::Relay),
            ]
        );

        // Omitting automatic direct ways drops automatic IPs & configured hostnames
        // while keeping invite-only hostnames, manual IPs, and relays.
        draft.omit_automatic_direct = true;
        let omitted = draft.materialize_ways().unwrap();
        assert_eq!(
            omitted
                .iter()
                .map(|w| (w.address.as_str(), w.origin))
                .collect::<Vec<_>>(),
            vec![
                ("198.51.100.10:8443", PresentedWayOrigin::ManualIp),
                ("Edge.Example:443", PresentedWayOrigin::InviteOnlyHostname),
                ("https://relay.example.com", PresentedWayOrigin::Relay),
            ]
        );

        // Hostname-only invite works when listener is open and automatic IPs are absent/omitted.
        let hostname_only = StagedInviteDraft {
            listener: open,
            omit_automatic_direct: true,
            invite_only_hostnames: vec![HostnameSpec::parse("desk.local").unwrap()],
            ..Default::default()
        };
        assert_eq!(
            hostname_only.materialize_ways().unwrap(),
            vec![PresentedOfferedWay {
                address: "desk.local:7777".to_owned(),
                origin: PresentedWayOrigin::InviteOnlyHostname,
            }]
        );

        // WSL-only invite automatically selects WSL when listener is off and no relays exist.
        let wsl_only = StagedInviteDraft {
            listener: ListenerState::Off,
            wsl_port: Some(0x5348_0001),
            ..Default::default()
        };
        assert!(wsl_only.wsl_selected());
        assert_eq!(wsl_only.disclosure_notice(), None);
        assert_eq!(
            wsl_only.materialize_ways().unwrap(),
            vec![PresentedOfferedWay {
                address: Way::Wsl { port: 0x5348_0001 }.to_string(),
                origin: PresentedWayOrigin::Wsl,
            }]
        );

        // No usable ways fails locally with clear guidance.
        let empty = StagedInviteDraft {
            listener: ListenerState::Off,
            ..Default::default()
        };
        assert_eq!(
            empty.materialize_ways(),
            Err(InviteOfferProblem::NoUsableWays)
        );

        // Listener off rejects explicit manual direct ways.
        let closed_manual = StagedInviteDraft {
            listener: ListenerState::Off,
            invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
            ..Default::default()
        };
        assert_eq!(
            closed_manual.materialize_ways(),
            Err(InviteOfferProblem::ListenerClosedForDirectExtras)
        );
    }

    #[test]
    fn fixed_issued_invite_is_identical_across_delivery_methods_and_detects_staleness() {
        let initial = DirectOfferFingerprint::new(
            &ListenerState::Open {
                address: "[::]:7777".parse().unwrap(),
            },
            vec!["192.168.1.20:7777".parse().unwrap()],
            vec!["box.example".to_owned()],
        );
        let fixed =
            FixedIssuedInvite::new("shaman-v2-FIXEDINVITE".to_owned(), initial.clone(), true);
        assert_eq!(fixed.copy_text(), "shaman-v2-FIXEDINVITE");
        assert_eq!(fixed.qr_text(), "shaman-v2-FIXEDINVITE");
        assert_eq!(fixed.interactive_text(), "shaman-v2-FIXEDINVITE");
        assert!(!fixed.is_stale(&initial));
        assert!(fixed.stale_warning(&initial).is_none());

        // Address change after issuance marks the invite stale without mutating its fixed string.
        let moved = DirectOfferFingerprint::new(
            &ListenerState::Open {
                address: "[::]:7777".parse().unwrap(),
            },
            vec!["10.0.0.8:7777".parse().unwrap()],
            vec!["box.example".to_owned()],
        );
        assert!(fixed.is_stale(&moved));
        assert!(fixed.stale_warning(&moved).is_some());
        assert_eq!(fixed.copy_text(), "shaman-v2-FIXEDINVITE");
        assert_eq!(fixed.qr_text(), "shaman-v2-FIXEDINVITE");
    }

    #[test]
    fn passive_serving_summary_shows_tcp_discovery_disclosure_and_no_udp_or_secrets() {
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 7777,
            bind_address: "::".parse().unwrap(),
            relays: vec!["https://relay.example.com".to_owned()],
            hostnames: vec!["Workstation.Example".to_owned()],
            discovery: true,
        };
        let listener = ListenerState::Open {
            address: "[::]:7777".parse::<SocketAddr>().unwrap(),
        };
        let summary = PassiveServingSummary::of(
            &settings,
            &listener,
            vec!["https://relay.example.com".to_owned()],
            2,
            false,
        );
        let text = summary.cli_status_lines().join("\n");
        assert!(text.contains("listening on TCP [::]:7777"));
        assert!(text.contains("LAN discovery: enabled"));
        assert!(text.contains("Workstation.Example"));
        assert!(text.contains("including paused and relay-only peers"));
        assert!(!text.to_ascii_lowercase().contains("udp"));
        assert!(!text.to_ascii_lowercase().contains("quic"));
        assert!(!text.to_ascii_lowercase().contains("secret"));
    }

    #[test]
    fn passive_remote_details_separates_connected_from_paused_access_and_handles_remedies_and_wrong_pin()
     {
        let paused_connected = sample_remote(RemoteStatus::Available, true);
        let details = PassiveRemoteDetails::from_local(
            &paused_connected,
            BrowsingDiscoveryState::PermissionDenied,
            vec![
                PresentedWay {
                    address: "192.168.1.20:7777".to_owned(),
                    origin: PresentedWayOrigin::AutomaticIp,
                    standing: PresentedWayStanding::WrongPin,
                    remedy: Some(ConnectivityRemedy::WrongPinAttempt {
                        message: WRONG_PIN_ATTEMPT_MESSAGE.to_owned(),
                    }),
                },
                PresentedWay {
                    address: "https://relay.example.com".to_owned(),
                    origin: PresentedWayOrigin::Relay,
                    standing: PresentedWayStanding::LoginNeeded,
                    remedy: Some(ConnectivityRemedy::LogInAtRelay {
                        relay: "https://relay.example.com".to_owned(),
                        message: "Log in at https://relay.example.com".to_owned(),
                    }),
                },
            ],
            None,
            false,
        );
        assert_eq!(details.connection, RemoteConnectionState::Connected);
        assert!(details.access.paused);
        assert_eq!(details.access.label, "Access paused");
        let rendered = details.summary_lines().join("\n");
        assert!(rendered.contains("Connection: Connected"));
        assert!(rendered.contains("Access: Access paused"));
        assert!(rendered.contains("Local network access is turned off"));
        assert!(rendered.contains("Wrong server identity on this attempt"));
        assert!(!rendered.to_ascii_lowercase().contains("revoked"));
        assert!(!rendered.to_ascii_lowercase().contains("udp"));

        // Compatibility remedies never mention "version" or "floor".
        for status in [RemoteStatus::Behind, RemoteStatus::Ahead] {
            let incompatible = sample_remote(status, false);
            let info = PassiveRemoteDetails::from_local(
                &incompatible,
                BrowsingDiscoveryState::Idle,
                Vec::new(),
                None,
                false,
            );
            let out = info.summary_lines().join("\n").to_ascii_lowercase();
            assert!(!out.contains("version"), "must not say version: {out}");
            assert!(!out.contains("floor"), "must not say floor: {out}");
        }
    }
}
