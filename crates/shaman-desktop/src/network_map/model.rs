//! Pure projection and per-window navigation state for the desktop network map (`#1277`).
//!
//! Reads only existing local state (`ClientModel`'s known Remotes, enrolled Peers, active Outlook,
//! and any already-recorded passive connectivity observations) without initiating discovery,
//! prompts, probes, or dials.
//!
//! Invariants held here (from `#1243`, `#1253`, and `#1277`):
//! - Group machines strictly by full identity fingerprint (`Remote::fingerprint` / `Peer::fingerprint`).
//!   A rename keeps the same identity node; a replacement fingerprint starts a separate node.
//! - Keep opposite directions (`This machine -> Machine` outgoing and `Machine -> This machine`
//!   incoming) completely independent, each with its own connectivity and access state.
//! - Show access independently of connectivity: paused access can coexist with an open connection.
//! - Distinguish idle, paused, and unavailable evidence. Never infer a live connection from a
//!   saved/offered way.

use std::collections::{BTreeMap, HashMap};
use std::f32::consts::TAU;

use rune::{TextEdit, Tx};
use rune_kit::{
    EdgeStyle, GraphEdge, GraphNode, GraphNodeId, NodeGraphState, PortEndpoint, PortSide, PortSpec,
    PortTone, ViewportSnapshot,
};
use shaman_client_model::{
    client::ClientModel,
    connectivity::{
        ExplicitCheckStanding, OfferedWayCategory, PresentedHistoryEvent, RedactedAccessCategory,
        RedactedDiagnosticsConnection, RedactedDiagnosticsInput, RedactedDiagnosticsScope,
        connection_timeline, format_redacted_diagnostics,
    },
    network_topology::{
        AttributedConnectionAccount, ReconciledConnection, ReconciledDirectedPairing,
        disclosed_edge_label, disclosed_stale_edge_label, reconcile_directed_pairing,
        reports_differ_summary,
    },
};
use shaman_protocol::{
    BackupEvidence, ConnectionDirection, ConnectionWorkState, DEFAULT_TAILSCALE_SAMPLE_TTL,
    DisclosedConnection, DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection,
    DisclosedHistoryEvent, LiveConnectionRecord, LocalDiscoveryCorroborationKind,
    LocalDiscoveryInterfaceKind, LocalDiscoveryPlatformSupport, LocalDiscoverySnapshot,
    LocalDiscoveryStanding, Outlook, Peer, PeerActivePath, PeerCapability, PeerGrant,
    RedactedHistoryEntry, Remote, RemoteAttemptDetail, RemoteConnectivitySnapshot,
    RemoteDiagnosticReason, RemoteNetworkTopologySnapshot, RemoteStatus, ReporterCoverage,
    ServingPathKind, SessionTimestamp, TailscaleStatusStanding, TrafficRateReading,
    TrafficRateSampler, Way,
};

/// Node ID used in `NodeGraphState` for this machine at the centre of the map.
pub(crate) const THIS_MACHINE_NODE_ID: &str = "this-machine";

/// Node ID used in `NodeGraphState` for the shared Shaman relay waypoint when
/// any visible connection or validated backup uses a relay (`#1279`).
pub(crate) const RELAY_NODE_ID: &str = "shaman-relay";

/// Default width and height of a machine card in the node graph.
pub(crate) const NODE_WIDTH: f32 = 168.0;
pub(crate) const NODE_HEIGHT: f32 = 88.0;

/// Radius of the default ring around this machine.
const RING_RADIUS_X: f32 = 310.0;
const RING_RADIUS_Y: f32 = 210.0;
/// Outer ring radius for machines discovered through another reporting server.
const OUTER_RING_RADIUS_X: f32 = 590.0;
const OUTER_RING_RADIUS_Y: f32 = 370.0;

/// Whether local pairing evidence has arrived from this machine's Server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EvidenceStanding {
    /// Both outgoing Remotes and incoming Peers have been reported by this machine's Server.
    Complete,
    /// Only one direction's listing has been reported so far.
    Partial {
        remotes_heard: bool,
        peers_heard: bool,
    },
    /// Neither listing has been reported yet (e.g. before initial sync or when local evidence is
    /// unavailable). Distinct from having zero pairings.
    Unavailable,
}

impl EvidenceStanding {
    pub(crate) const fn is_unavailable(self) -> bool {
        matches!(self, Self::Unavailable)
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Complete => "This machine's connections",
            Self::Partial {
                remotes_heard: true,
                peers_heard: false,
            } => "Incoming peer evidence unavailable",
            Self::Partial {
                remotes_heard: false,
                peers_heard: true,
            } => "Outgoing remote evidence unavailable",
            Self::Partial { .. } | Self::Unavailable => "Local pairing evidence unavailable",
        }
    }
}

/// Independent access standing for a directed pairing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AccessStanding {
    /// Access is paused; can coexist with an open connection.
    Paused,
    /// Access is granted with a known preset or custom summary and a
    /// capability-derived redacted category (`#1283`).
    Allowed {
        summary: String,
        redacted: RedactedAccessCategory,
    },
    /// No grant statement is available (e.g. older peer/remote or unknown).
    Unknown,
}

impl AccessStanding {
    pub(crate) const fn is_paused(&self) -> bool {
        matches!(self, Self::Paused)
    }

    pub(crate) fn label(&self) -> &str {
        match self {
            Self::Paused => "Access paused",
            Self::Allowed { summary, .. } => summary.as_str(),
            Self::Unknown => "Access unknown",
        }
    }

    pub(crate) const fn redacted_category(&self) -> RedactedAccessCategory {
        match self {
            Self::Paused => RedactedAccessCategory::Paused,
            Self::Allowed { redacted, .. } => *redacted,
            Self::Unknown => RedactedAccessCategory::Unknown,
        }
    }
}

fn is_read_only_capability(cap: PeerCapability) -> bool {
    matches!(
        cap,
        PeerCapability::SessionsRead
            | PeerCapability::FilesystemRead
            | PeerCapability::UsageRead
            | PeerCapability::ForgeRead
            | PeerCapability::NetworkRead
    )
}

fn access_from_grant(grant: Option<PeerGrant>) -> AccessStanding {
    match grant {
        None => AccessStanding::Unknown,
        Some(grant) if grant.capabilities().is_empty() => AccessStanding::Paused,
        Some(grant) => {
            let redacted = if grant
                .capabilities()
                .iter()
                .copied()
                .all(is_read_only_capability)
            {
                RedactedAccessCategory::ReadOnly
            } else {
                RedactedAccessCategory::Allowed
            };
            AccessStanding::Allowed {
                summary: grant.summary(),
                redacted,
            }
        }
    }
}

/// Connectivity standing for an outgoing pairing (`This machine -> Remote`).
///
/// Saved ways (`Remote::ways`) NEVER produce `Connected`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum OutgoingConnectivity {
    /// An already-recorded passive local observation reported a live connection.
    Connected {
        path_summary: String,
        is_relay: bool,
    },
    /// Observed passively via loopback with no open connection currently active.
    Idle,
    /// Paired locally, but no passive connectivity observation has been received yet.
    Unknown,
    /// Last observed as unavailable / not answering.
    Unavailable,
    /// The remote ended or revoked this pairing.
    Revoked,
    /// Shaman on the remote needs updating.
    NeedsRemoteUpdate,
    /// Shaman on this machine needs updating.
    NeedsLocalUpdate,
}

impl OutgoingConnectivity {
    pub(crate) const fn is_active(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    pub(crate) const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub(crate) fn short_label(&self) -> String {
        match self {
            Self::Connected { path_summary, .. } => format!("Connected · {path_summary}"),
            Self::Idle => "Idle".to_owned(),
            Self::Unknown => "Not yet observed".to_owned(),
            Self::Unavailable => "Unavailable".to_owned(),
            Self::Revoked => "Revoked".to_owned(),
            Self::NeedsRemoteUpdate => "Remote needs update".to_owned(),
            Self::NeedsLocalUpdate => "This machine needs update".to_owned(),
        }
    }

    pub(crate) fn detail_label(&self, alias: &str) -> String {
        match self {
            Self::Connected { path_summary, .. } => format!("Connected · {path_summary}"),
            Self::Idle => {
                "Idle · no open connection observed (saved ways do not prove a live connection)"
                    .to_owned()
            }
            Self::Unknown => {
                "Not yet observed · waiting for local connectivity snapshot (saved ways do not prove a live connection)"
                    .to_owned()
            }
            Self::Unavailable => "Unavailable · last observed not answering".to_owned(),
            Self::Revoked => "Revoked · pairing ended on the remote".to_owned(),
            Self::NeedsRemoteUpdate => format!("Shaman on {alias} needs updating"),
            Self::NeedsLocalUpdate => "Shaman on this machine needs updating".to_owned(),
        }
    }

    pub(crate) fn tone(&self) -> PortTone {
        match self {
            Self::Connected { .. } => PortTone::Success,
            Self::Idle | Self::Unknown => PortTone::Neutral,
            Self::Unavailable
            | Self::Revoked
            | Self::NeedsRemoteUpdate
            | Self::NeedsLocalUpdate => PortTone::Warning,
        }
    }
}

/// Connectivity standing for an incoming pairing (`Peer -> This machine`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum IncomingConnectivity {
    /// The peer holds an authenticated connection to this machine's Server.
    Connected { active_paths: Vec<String> },
    /// Paired, currently not connected.
    Idle {
        last_seen_at: Option<SessionTimestamp>,
    },
    /// The peer needs updating before this machine will serve it.
    NeedsPeerUpdate,
}

impl IncomingConnectivity {
    pub(crate) const fn is_active(&self) -> bool {
        matches!(self, Self::Connected { .. })
    }

    pub(crate) const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle { .. })
    }

    pub(crate) fn short_label(&self) -> String {
        match self {
            Self::Connected { active_paths } if active_paths.is_empty() => {
                "Connected · path unknown".to_owned()
            }
            Self::Connected { active_paths } => format!("Connected · {}", active_paths.join(", ")),
            Self::Idle { .. } => "Idle".to_owned(),
            Self::NeedsPeerUpdate => "Peer needs update".to_owned(),
        }
    }

    pub(crate) fn detail_label(&self, name: &str) -> String {
        match self {
            Self::Connected { active_paths } if active_paths.is_empty() => {
                "Connected · path unknown".to_owned()
            }
            Self::Connected { active_paths } => format!("Connected · {}", active_paths.join(", ")),
            Self::Idle { .. } => "Idle · not connected".to_owned(),
            Self::NeedsPeerUpdate => format!("Shaman on {name} needs updating"),
        }
    }

    pub(crate) fn tone(&self) -> PortTone {
        match self {
            Self::Connected { .. } => PortTone::Success,
            Self::Idle { .. } => PortTone::Neutral,
            Self::NeedsPeerUpdate => PortTone::Warning,
        }
    }
}

/// A saved/offered way on an outgoing pairing. Displayed only as a saved way, never as a live path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SavedWay {
    pub(crate) category: OfferedWayCategory,
    pub(crate) kind: &'static str,
    pub(crate) address: String,
}

impl SavedWay {
    fn from_way(way: &Way) -> Self {
        let category = OfferedWayCategory::from_way(way);
        Self {
            category,
            kind: category.label(),
            address: way.to_string(),
        }
    }
}

/// An outgoing pairing (`This machine -> Remote`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OutgoingPairing {
    pub(crate) alias: String,
    pub(crate) fingerprint: String,
    pub(crate) connectivity: OutgoingConnectivity,
    pub(crate) access: AccessStanding,
    pub(crate) saved_ways: Vec<SavedWay>,
    pub(crate) way_categories: Vec<OfferedWayCategory>,
    pub(crate) connections: Vec<LiveConnectionRecord>,
    /// Attempts currently in progress, strictly separate from offered ways and
    /// live paths (`#1283`).
    pub(crate) attempts: Vec<RemoteAttemptDetail>,
    /// Explicit bounded `Check connectivity` standing, strictly separate from
    /// live paths (`#1283`).
    pub(crate) check_standing: ExplicitCheckStanding,
    /// Whether per-network/per-destination UDP suppression is active (`#1283`).
    pub(crate) udp_suppressed: bool,
    /// Typed diagnostic reason explaining fallback/recovery (`#1283`).
    pub(crate) diagnostic_reason: Option<RemoteDiagnosticReason>,
    /// Safe typed diagnostic/recovery note (`#1283`).
    pub(crate) diagnostic_note: Option<String>,
    /// Aggregate-only validated backup reported at the pairing level when
    /// per-connection backup ownership is unknown across concurrent connections
    /// (`#1279`). Shown once at the pairing and never guessed onto individual
    /// connections.
    pub(crate) aggregate_backup: Option<ServingPathKind>,
    /// Bounded redacted history for this outgoing pairing (`#1281`).
    pub(crate) history: Vec<RedactedHistoryEntry>,
    pub(crate) is_selected_remote: bool,
}

impl OutgoingPairing {
    pub(crate) fn edge_id(&self) -> String {
        format!("out:{}:{}", self.fingerprint, self.alias)
    }

    pub(crate) fn edge_label(&self) -> String {
        let state = self.connectivity.short_label();
        if self.access.is_paused() {
            format!("→ {state} · Paused")
        } else {
            format!("→ {state}")
        }
    }
}

/// An incoming pairing (`Peer -> This machine`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IncomingPairing {
    pub(crate) peer_id: String,
    pub(crate) name: String,
    pub(crate) fingerprint: String,
    pub(crate) connectivity: IncomingConnectivity,
    pub(crate) access: AccessStanding,
    pub(crate) connections: Vec<LiveConnectionRecord>,
    /// Bounded redacted history for this incoming pairing (`#1281`).
    pub(crate) history: Vec<RedactedHistoryEntry>,
    pub(crate) paired_at: Option<SessionTimestamp>,
    pub(crate) last_seen_at: Option<SessionTimestamp>,
}

impl IncomingPairing {
    pub(crate) fn edge_id(&self) -> String {
        format!("in:{}:{}", self.fingerprint, self.peer_id)
    }

    pub(crate) fn edge_label(&self) -> String {
        let state = self.connectivity.short_label();
        if self.access.is_paused() {
            format!("← {state} · Paused")
        } else {
            format!("← {state}")
        }
    }
}

/// A local alias or peer name recorded under one machine identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MachineAlias {
    pub(crate) name: String,
    pub(crate) is_outgoing: bool,
    pub(crate) is_selected_remote: bool,
}

/// How a local discovery group's display label was chosen (`#1286`, `#1247`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiscoveryLabelSource {
    /// Custom label entered locally by the user for this group's continuity.
    LocalLabel,
    /// Already available Wi-Fi network name (never prompted for permission).
    WifiName,
    /// Receiving interface description or OS interface name.
    InterfaceDescription,
    /// Safe generic fallback (`Local network 1`, `Local network 2`, ...).
    Fallback,
}

impl DiscoveryLabelSource {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::LocalLabel => "Local label",
            Self::WifiName => "Wi-Fi name",
            Self::InterfaceDescription => "Interface description",
            Self::Fallback => "Fallback label",
        }
    }
}

/// One paired machine observed in a per-interface local discovery group.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiscoveryGroupMember {
    pub(crate) fingerprint: String,
    pub(crate) primary_name: String,
    pub(crate) age_ms: u64,
    pub(crate) expires_in_ms: u64,
    /// Current active outgoing path summary if connected (e.g. `Relay · QUIC`),
    /// shown beside local discovery so relay carriage is never hidden.
    pub(crate) active_outgoing_path: Option<String>,
    pub(crate) uses_relay: bool,
}

/// One constituent receiving interface inside a `DiscoveryGroupNode` (`#1287`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiscoveryGroupInterface {
    pub(crate) interface_index: u32,
    pub(crate) interface_name: String,
    pub(crate) interface_kind: LocalDiscoveryInterfaceKind,
    pub(crate) interface_description: Option<String>,
    pub(crate) wifi_name: Option<String>,
}

/// Explanation metadata for a reversible pairwise inferred group combining
/// Ethernet and Wi-Fi observations (`#1287`, `#1273`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InferredGroupEvidence {
    pub(crate) corroboration: LocalDiscoveryCorroborationKind,
    pub(crate) corroboration_age_ms: u64,
    pub(crate) corroboration_expires_in_ms: u64,
    pub(crate) shared_announcement_count: u32,
    pub(crate) interfaces: Vec<DiscoveryGroupInterface>,
}

/// One local discovery group on this observer — either an independent
/// per-interface group (`#1286`) or a reversible pairwise inferred Ethernet +
/// Wi-Fi group (`#1287`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiscoveryGroupNode {
    /// Continuity-scoped ID (`lan:<continuity>:<interface_index>` or
    /// `lan-inferred:<continuity>:<iface_a>:<iface_b>`).
    pub(crate) id: String,
    pub(crate) interface_index: u32,
    pub(crate) interface_name: String,
    pub(crate) interface_kind: LocalDiscoveryInterfaceKind,
    pub(crate) interface_description: Option<String>,
    pub(crate) wifi_name: Option<String>,
    pub(crate) browse_generation: u64,
    /// Resolved label before duplicate-name disambiguation.
    pub(crate) base_label: String,
    /// Display label shown in graph, list, and inspector.
    pub(crate) display_label: String,
    pub(crate) label_source: DiscoveryLabelSource,
    pub(crate) has_duplicate_label: bool,
    pub(crate) freshest_age_ms: u64,
    pub(crate) members: Vec<DiscoveryGroupMember>,
    /// Present only when this group is a reversible pairwise inferred Ethernet
    /// + Wi-Fi group backed by all three `#1273` tests.
    pub(crate) inference: Option<InferredGroupEvidence>,
}

impl DiscoveryGroupNode {
    pub(crate) fn is_inferred(&self) -> bool {
        self.inference.is_some()
    }

    pub(crate) fn interface_indices(&self) -> Vec<u32> {
        if let Some(inf) = &self.inference {
            inf.interfaces.iter().map(|i| i.interface_index).collect()
        } else {
            vec![self.interface_index]
        }
    }

    pub(crate) fn interface_summary(&self) -> String {
        if let Some(inf) = &self.inference {
            inf.interfaces
                .iter()
                .map(|i| {
                    if i.interface_name.trim().is_empty() {
                        format!("#{}", i.interface_index)
                    } else {
                        i.interface_name.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" + ")
        } else {
            self.interface_name.clone()
        }
    }

    /// Safe non-identifying interface summary using transport/adapter kinds
    /// only (never raw OS interface names like `en0` or interface indexes;
    /// `#1283`).
    pub(crate) fn redacted_interface_summary(&self) -> String {
        if let Some(inf) = &self.inference {
            let mut parts: Vec<&str> = Vec::new();
            for iface in &inf.interfaces {
                let kind = iface.interface_kind.label();
                if !parts.contains(&kind) {
                    parts.push(kind);
                }
            }
            if parts.is_empty() {
                "Local interfaces".to_owned()
            } else {
                parts.join(" + ")
            }
        } else if self.interface_kind != LocalDiscoveryInterfaceKind::Unknown {
            self.interface_kind.label().to_owned()
        } else {
            "Local interface".to_owned()
        }
    }

    pub(crate) fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        if self.display_label.to_ascii_lowercase().contains(&q)
            || self.base_label.to_ascii_lowercase().contains(&q)
            || self.interface_name.to_ascii_lowercase().contains(&q)
            || (self.is_inferred() && "inferred".contains(&q))
        {
            return true;
        }
        if let Some(inf) = &self.inference
            && inf.interfaces.iter().any(|iface| {
                iface.interface_name.to_ascii_lowercase().contains(&q)
                    || iface
                        .interface_description
                        .as_deref()
                        .is_some_and(|d| d.to_ascii_lowercase().contains(&q))
                    || iface
                        .wifi_name
                        .as_deref()
                        .is_some_and(|w| w.to_ascii_lowercase().contains(&q))
            })
        {
            return true;
        }
        self.members.iter().any(|m| {
            m.primary_name.to_ascii_lowercase().contains(&q)
                || m.fingerprint.to_ascii_lowercase().contains(&q)
        })
    }

    pub(crate) fn has_relay_member(&self) -> bool {
        self.members.iter().any(|m| m.uses_relay)
    }

    pub(crate) fn member_count_label(&self) -> String {
        match self.members.len() {
            1 => "1 machine".to_owned(),
            n => format!("{n} machines"),
        }
    }
}

/// One local discovery group association carried on a `MachineNode`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MachineDiscoveryAssociation {
    pub(crate) group_id: String,
    pub(crate) group_label: String,
    pub(crate) interface_name: String,
    pub(crate) interface_index: u32,
    pub(crate) age_ms: u64,
    pub(crate) is_inferred: bool,
}

/// One machine identity on the map, grouped strictly by full fingerprint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MachineNode {
    pub(crate) fingerprint: String,
    pub(crate) primary_name: String,
    pub(crate) aliases: Vec<MachineAlias>,
    pub(crate) is_selected_remote: bool,
    pub(crate) outgoing: Vec<OutgoingPairing>,
    pub(crate) incoming: Vec<IncomingPairing>,
    pub(crate) discovery_associations: Vec<MachineDiscoveryAssociation>,
}

impl MachineNode {
    pub(crate) fn has_active(&self) -> bool {
        self.outgoing.iter().any(|p| p.connectivity.is_active())
            || self.incoming.iter().any(|p| p.connectivity.is_active())
    }

    pub(crate) fn has_idle(&self) -> bool {
        self.outgoing.iter().any(|p| p.connectivity.is_idle())
            || self.incoming.iter().any(|p| p.connectivity.is_idle())
    }

    pub(crate) fn has_paused(&self) -> bool {
        self.outgoing.iter().any(|p| p.access.is_paused())
            || self.incoming.iter().any(|p| p.access.is_paused())
    }

    pub(crate) fn has_unavailable(&self) -> bool {
        self.outgoing.iter().any(|p| {
            matches!(
                p.connectivity,
                OutgoingConnectivity::Unavailable
                    | OutgoingConnectivity::Revoked
                    | OutgoingConnectivity::NeedsRemoteUpdate
                    | OutgoingConnectivity::NeedsLocalUpdate
            )
        }) || self
            .incoming
            .iter()
            .any(|p| matches!(p.connectivity, IncomingConnectivity::NeedsPeerUpdate))
    }

    pub(crate) fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        if self.primary_name.to_ascii_lowercase().contains(&q)
            || self.fingerprint.to_ascii_lowercase().contains(&q)
        {
            return true;
        }
        self.aliases
            .iter()
            .any(|a| a.name.to_ascii_lowercase().contains(&q))
            || self.discovery_associations.iter().any(|a| {
                a.group_label.to_ascii_lowercase().contains(&q)
                    || a.interface_name.to_ascii_lowercase().contains(&q)
            })
    }

    pub(crate) fn freshest_discovery_age_ms(&self) -> Option<u64> {
        self.discovery_associations.iter().map(|a| a.age_ms).min()
    }

    pub(crate) fn matches_filter(&self, filter: MapFilter) -> bool {
        match filter {
            MapFilter::All => true,
            MapFilter::Active => self.has_active(),
            MapFilter::Idle => self.has_idle(),
            MapFilter::Paused => self.has_paused(),
        }
    }

    /// Concise non-colour summary shown on the node card and list header.
    pub(crate) fn subtitle(&self) -> String {
        let mut parts = Vec::new();
        if self.has_active() {
            parts.push("Connected");
        } else if self.has_unavailable() {
            parts.push("Unavailable");
        } else if self.has_idle() {
            parts.push("Idle");
        }
        if self.has_paused() {
            parts.push("Paused");
        }
        if !self.outgoing.is_empty() && !self.incoming.is_empty() {
            parts.push("Both ways");
        } else if !self.outgoing.is_empty() {
            parts.push("Outgoing");
        } else if !self.incoming.is_empty() {
            parts.push("Incoming");
        }
        if parts.is_empty() {
            "Paired".to_owned()
        } else {
            parts.join(" · ")
        }
    }

    pub(crate) fn tone(&self) -> PortTone {
        if self.has_active() {
            PortTone::Success
        } else if self.has_paused() || self.has_unavailable() {
            PortTone::Warning
        } else {
            PortTone::Neutral
        }
    }
}

/// One attributed directed relationship disclosed by an authorised reporting
/// server (`#1295`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AttributedRelationship {
    pub(crate) reporter_fingerprint: String,
    pub(crate) reporter_name: String,
    pub(crate) direction: DisclosedDirection,
    pub(crate) peer_fingerprint: String,
    pub(crate) peer_name: String,
    pub(crate) connectivity: DisclosedConnectivity,
    pub(crate) connections: Vec<DisclosedConnection>,
    pub(crate) stale: bool,
    pub(crate) delayed: bool,
    pub(crate) last_progress_age_ms: Option<u64>,
    pub(crate) peer_is_discovered: bool,
    pub(crate) recent_changes: Vec<DisclosedHistoryEvent>,
    pub(crate) history_gap: bool,
}

impl AttributedRelationship {
    pub(crate) fn direction_tag(direction: DisclosedDirection) -> &'static str {
        match direction {
            DisclosedDirection::Outgoing => "out",
            DisclosedDirection::Incoming => "in",
            DisclosedDirection::Unknown => "unknown",
        }
    }

    pub(crate) fn parse_direction_tag(tag: &str) -> Option<DisclosedDirection> {
        match tag {
            "out" => Some(DisclosedDirection::Outgoing),
            "in" => Some(DisclosedDirection::Incoming),
            "unknown" => Some(DisclosedDirection::Unknown),
            _ => None,
        }
    }

    pub(crate) fn edge_id(&self) -> String {
        format!(
            "remote:{}:{}:{}",
            self.reporter_fingerprint,
            Self::direction_tag(self.direction),
            self.peer_fingerprint
        )
    }

    pub(crate) fn connection_edge_id(&self, connection_id: &str) -> String {
        format!(
            "remote-conn:{}:{}:{}:{}",
            self.reporter_fingerprint,
            Self::direction_tag(self.direction),
            self.peer_fingerprint,
            connection_id
        )
    }

    pub(crate) fn connection(&self, connection_id: &str) -> Option<&DisclosedConnection> {
        self.connections
            .iter()
            .find(|c| c.connection_id == connection_id)
    }

    pub(crate) fn connection_history(&self, connection_id: &str) -> Vec<&DisclosedHistoryEvent> {
        self.recent_changes
            .iter()
            .filter(|ev| {
                ev.connection_id.as_deref() == Some(connection_id) || ev.connection_id.is_none()
            })
            .collect()
    }

    pub(crate) fn tone(&self) -> PortTone {
        if self.stale {
            return PortTone::Warning;
        }
        match self.connectivity {
            DisclosedConnectivity::Connected => PortTone::Success,
            DisclosedConnectivity::Idle | DisclosedConnectivity::Unknown => PortTone::Neutral,
            DisclosedConnectivity::Unavailable => PortTone::Warning,
        }
    }

    pub(crate) fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        self.reporter_name.to_ascii_lowercase().contains(&q)
            || self.reporter_fingerprint.to_ascii_lowercase().contains(&q)
            || self.peer_name.to_ascii_lowercase().contains(&q)
            || self.peer_fingerprint.to_ascii_lowercase().contains(&q)
            || (self.peer_is_discovered && "discovered".contains(&q))
    }

    pub(crate) fn matches_filter(&self, filter: MapFilter) -> bool {
        match filter {
            MapFilter::All => true,
            MapFilter::Active => self.connectivity == DisclosedConnectivity::Connected,
            MapFilter::Idle => self.connectivity == DisclosedConnectivity::Idle,
            MapFilter::Paused => false,
        }
    }
}

/// A machine identity discovered ONLY through one or more authorised reporting
/// servers (never paired directly with this machine; `#1295`).
///
/// Offers no administration or session access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiscoveredMachineNode {
    pub(crate) fingerprint: String,
    pub(crate) primary_name: String,
    /// `(reporter_name, name_reported_by_that_reporter)` pairs.
    pub(crate) attributed_names: Vec<(String, String)>,
    /// Distinct sorted reporter names currently disclosing this identity.
    pub(crate) reporters: Vec<String>,
    /// Disclosed relationships involving this discovered identity.
    pub(crate) relationships: Vec<AttributedRelationship>,
}

impl DiscoveredMachineNode {
    pub(crate) fn has_active(&self) -> bool {
        self.relationships
            .iter()
            .any(|r| r.connectivity == DisclosedConnectivity::Connected)
    }

    pub(crate) fn has_idle(&self) -> bool {
        self.relationships
            .iter()
            .any(|r| r.connectivity == DisclosedConnectivity::Idle)
    }

    pub(crate) fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        if "discovered".contains(&q)
            || self.primary_name.to_ascii_lowercase().contains(&q)
            || self.fingerprint.to_ascii_lowercase().contains(&q)
        {
            return true;
        }
        self.reporters
            .iter()
            .any(|r| r.to_ascii_lowercase().contains(&q))
            || self
                .attributed_names
                .iter()
                .any(|(_, name)| name.to_ascii_lowercase().contains(&q))
    }

    pub(crate) fn matches_filter(&self, filter: MapFilter) -> bool {
        match filter {
            MapFilter::All => true,
            MapFilter::Active => self.has_active(),
            MapFilter::Idle => self.has_idle(),
            MapFilter::Paused => false,
        }
    }

    pub(crate) fn subtitle(&self) -> String {
        match self.reporters.as_slice() {
            [only] => format!("Discovered · via {only}"),
            many if !many.is_empty() => format!("Discovered · {} sources", many.len()),
            _ => "Discovered".to_owned(),
        }
    }
}

/// Information about this machine at the centre of the map.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalMachineNode {
    pub(crate) fingerprint: Option<String>,
    pub(crate) selected_remote: Option<String>,
}

/// Bundled passive local evidence passed into [`NetworkMapSnapshot::from_parts`].
pub(crate) struct LocalNetworkEvidence<'a> {
    pub(crate) passive_connectivity: &'a HashMap<String, RemoteConnectivitySnapshot>,
    pub(crate) incoming_history: &'a HashMap<String, Vec<RedactedHistoryEntry>>,
    pub(crate) live_connections: &'a [LiveConnectionRecord],
    pub(crate) passive_loaded: bool,
    pub(crate) standing: EvidenceStanding,
    pub(crate) connectivity_elapsed_ms: u64,
    pub(crate) connectivity_stream_stale: bool,
    pub(crate) local_discovery: &'a LocalDiscoverySnapshot,
    pub(crate) discovery_elapsed_ms: u64,
    pub(crate) local_group_labels: &'a HashMap<String, String>,
    pub(crate) remote_topology: &'a RemoteNetworkTopologySnapshot,
    pub(crate) traffic_sampler: &'a TrafficRateSampler,
    pub(crate) check_standings: &'a HashMap<String, ExplicitCheckStanding>,
    pub(crate) tailscale_enabled: bool,
    pub(crate) tailscale_status: TailscaleStatusStanding,
    pub(crate) tailscale_sample_age_ms: Option<u64>,
    pub(crate) tailscale_sample_ttl_ms: Option<u64>,
}

/// Coherent local snapshot of this machine's pairings, read passively from existing state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NetworkMapSnapshot {
    pub(crate) this_machine: LocalMachineNode,
    pub(crate) machines: Vec<MachineNode>,
    pub(crate) evidence: EvidenceStanding,
    pub(crate) connectivity_stream_stale: bool,
    pub(crate) connection_traffic: HashMap<String, TrafficRateReading>,
    /// Passive standing of local Tailscale status collection (`#1288`).
    pub(crate) tailscale_status: TailscaleStatusStanding,
    /// Elapsed age in milliseconds of the last accepted Tailscale status sample (`#1288`).
    pub(crate) tailscale_sample_age_ms: Option<u64>,
    pub(crate) discovery_standing: LocalDiscoveryStanding,
    pub(crate) discovery_browse_generation: u64,
    pub(crate) discovery_correlation_support: LocalDiscoveryPlatformSupport,
    pub(crate) discovery_groups: Vec<DiscoveryGroupNode>,
    /// Source coverage across distinct outgoing paired servers (`#1295`).
    pub(crate) coverage: Vec<ReporterCoverage>,
    /// Machines discovered only through authorised reporting servers (`#1295`).
    pub(crate) discovered_machines: Vec<DiscoveredMachineNode>,
    /// All attributed directed relationships disclosed by authorised reporters (`#1295`).
    pub(crate) reported_relationships: Vec<AttributedRelationship>,
    /// Reconciled per-directed-pairing connection accounts across local and
    /// authorised remote observations (`#1250`, `#1297`).
    pub(crate) reconciled_pairings: Vec<ReconciledDirectedPairing>,
}

impl NetworkMapSnapshot {
    /// Builds a snapshot purely from existing local model state without issuing any network work.
    pub(crate) fn from_local(model: &ClientModel, mut evidence: LocalNetworkEvidence<'_>) -> Self {
        let remotes_heard = model.remotes().heard();
        let peers_heard = model.peers_heard();
        evidence.standing = match (remotes_heard, peers_heard) {
            (true, true) => EvidenceStanding::Complete,
            (false, false) => EvidenceStanding::Unavailable,
            _ => EvidenceStanding::Partial {
                remotes_heard,
                peers_heard,
            },
        };
        let selected_remote = match model.outlook() {
            Outlook::Local => None,
            Outlook::Remote(name) => Some(name.clone()),
        };
        Self::from_parts(
            model.remotes().own_fingerprint().map(str::to_owned),
            selected_remote,
            model.remotes().listed(),
            model.peers(),
            evidence,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        own_fingerprint: Option<String>,
        selected_remote: Option<String>,
        remotes: &[Remote],
        peers: &[Peer],
        evidence: LocalNetworkEvidence<'_>,
    ) -> Self {
        let passive_connectivity = evidence.passive_connectivity;
        let live_connections = evidence.live_connections;
        let passive_loaded = evidence.passive_loaded;
        let connectivity_elapsed_ms = evidence.connectivity_elapsed_ms;
        let connectivity_stream_stale = evidence.connectivity_stream_stale;
        let tailscale_ttl_ms = evidence
            .tailscale_sample_ttl_ms
            .unwrap_or(DEFAULT_TAILSCALE_SAMPLE_TTL.as_millis() as u64);
        let tailscale_sample_age_ms = evidence
            .tailscale_sample_age_ms
            .map(|ms| ms.saturating_add(connectivity_elapsed_ms));
        let tailscale_sample_expired =
            tailscale_sample_age_ms.is_some_and(|ms| ms > tailscale_ttl_ms);
        let effective_tailscale_status = if !evidence.tailscale_enabled {
            TailscaleStatusStanding::Disabled
        } else if connectivity_stream_stale
            || (evidence.tailscale_status == TailscaleStatusStanding::Available
                && tailscale_sample_expired)
        {
            TailscaleStatusStanding::Stale
        } else {
            evidence.tailscale_status
        };
        let allow_tailscale_match =
            effective_tailscale_status == TailscaleStatusStanding::Available;
        let mut by_fp: BTreeMap<String, (Vec<&Remote>, Vec<&Peer>)> = BTreeMap::new();
        for remote in remotes {
            by_fp
                .entry(remote.fingerprint.clone())
                .or_default()
                .0
                .push(remote);
        }
        for peer in peers {
            by_fp
                .entry(peer.fingerprint.clone())
                .or_default()
                .1
                .push(peer);
        }

        let mut machines = Vec::with_capacity(by_fp.len());
        for (fingerprint, (mut group_remotes, mut group_peers)) in by_fp {
            group_remotes.sort_by(|a, b| a.name.cmp(&b.name));
            group_peers.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));

            let mut outgoing = Vec::with_capacity(group_remotes.len());
            let mut aliases = Vec::new();
            let mut is_selected_remote = false;

            for remote in &group_remotes {
                let remote_selected = selected_remote.as_deref() == Some(remote.name.as_str());
                is_selected_remote |= remote_selected;
                aliases.push(MachineAlias {
                    name: remote.name.clone(),
                    is_outgoing: true,
                    is_selected_remote: remote_selected,
                });
                let connections: Vec<LiveConnectionRecord> = live_connections
                    .iter()
                    .filter(|c| {
                        c.direction == ConnectionDirection::Outgoing
                            && c.peer_fingerprint == fingerprint
                            && c.remote_alias.as_deref() == Some(remote.name.as_str())
                    })
                    .cloned()
                    .map(|c| {
                        advance_connection_ages(
                            c,
                            connectivity_elapsed_ms,
                            allow_tailscale_match,
                            tailscale_ttl_ms,
                        )
                    })
                    .collect();
                let passive = passive_connectivity.get(&remote.name);
                let connectivity =
                    outgoing_connectivity(remote, passive, &connections, passive_loaded);
                let aggregate_backup = passive.and_then(|obs| obs.validated_backup).filter(|_| {
                    let any_per_connection_backup =
                        connections.iter().any(|c| !c.backups.is_empty());
                    let all_complete = !connections.is_empty()
                        && connections
                            .iter()
                            .all(|c| c.backup_evidence == BackupEvidence::Complete);
                    !any_per_connection_backup && !all_complete
                });
                let access = access_from_grant(remote.grant());
                let saved_ways: Vec<SavedWay> =
                    remote.ways.iter().map(SavedWay::from_way).collect();
                let way_categories: Vec<OfferedWayCategory> =
                    saved_ways.iter().map(|w| w.category).collect();
                let attempts = passive.map(|p| p.attempts.clone()).unwrap_or_default();
                let check_standing = evidence
                    .check_standings
                    .get(&remote.name)
                    .copied()
                    .or_else(|| {
                        passive.and_then(|p| p.last_check_age_ms).map(|ms| {
                            ExplicitCheckStanding::completed(
                                shaman_client_model::connectivity::ExplicitCheckOutcome::Recorded,
                                ms.saturating_add(connectivity_elapsed_ms),
                            )
                        })
                    })
                    .unwrap_or(ExplicitCheckStanding::NotRun);
                let udp_suppressed = passive.is_some_and(|p| p.udp_suppressed);
                let diagnostic_reason = passive.and_then(|p| p.diagnostic_reason);
                let diagnostic_note = passive.and_then(RemoteConnectivitySnapshot::diagnostic_note);
                let history = passive.map(|p| p.history.clone()).unwrap_or_default();
                outgoing.push(OutgoingPairing {
                    alias: remote.name.clone(),
                    fingerprint: fingerprint.clone(),
                    connectivity,
                    access,
                    saved_ways,
                    way_categories,
                    connections,
                    attempts,
                    check_standing,
                    udp_suppressed,
                    diagnostic_reason,
                    diagnostic_note,
                    aggregate_backup,
                    history,
                    is_selected_remote: remote_selected,
                });
            }

            let mut incoming = Vec::with_capacity(group_peers.len());
            for peer in &group_peers {
                if !aliases.iter().any(|a| a.name == peer.name) {
                    aliases.push(MachineAlias {
                        name: peer.name.clone(),
                        is_outgoing: false,
                        is_selected_remote: false,
                    });
                }
                let connections: Vec<LiveConnectionRecord> = live_connections
                    .iter()
                    .filter(|c| {
                        c.direction == ConnectionDirection::Incoming
                            && c.peer_fingerprint == fingerprint
                            && c.peer_id.as_deref() == Some(peer.id.as_str())
                    })
                    .cloned()
                    .map(|c| {
                        advance_connection_ages(
                            c,
                            connectivity_elapsed_ms,
                            allow_tailscale_match,
                            tailscale_ttl_ms,
                        )
                    })
                    .collect();
                let connectivity = incoming_connectivity(peer, &connections);
                let access = access_from_grant(peer.grant.grant());
                let history = evidence
                    .incoming_history
                    .get(&peer.id)
                    .cloned()
                    .unwrap_or_default();
                incoming.push(IncomingPairing {
                    peer_id: peer.id.clone(),
                    name: peer.name.clone(),
                    fingerprint: fingerprint.clone(),
                    connectivity,
                    access,
                    connections,
                    history,
                    paired_at: peer.paired_at,
                    last_seen_at: peer.last_seen_at,
                });
            }

            let primary_name = outgoing
                .iter()
                .find(|p| p.is_selected_remote)
                .map(|p| p.alias.clone())
                .or_else(|| outgoing.first().map(|p| p.alias.clone()))
                .or_else(|| incoming.first().map(|p| p.name.clone()))
                .unwrap_or_else(|| short_fingerprint(&fingerprint));

            machines.push(MachineNode {
                fingerprint,
                primary_name,
                aliases,
                is_selected_remote,
                outgoing,
                incoming,
                discovery_associations: Vec::new(),
            });
        }

        // Deterministic user-friendly order: selected remote first, then alphabetical by primary
        // name, then fingerprint tie-breaker.
        machines.sort_by(|a, b| {
            b.is_selected_remote
                .cmp(&a.is_selected_remote)
                .then_with(|| {
                    a.primary_name
                        .to_ascii_lowercase()
                        .cmp(&b.primary_name.to_ascii_lowercase())
                })
                .then_with(|| a.fingerprint.cmp(&b.fingerprint))
        });

        let discovery_groups = build_discovery_groups(
            &mut machines,
            evidence.local_discovery,
            evidence.discovery_elapsed_ms,
            evidence.local_group_labels,
        );

        let (coverage, discovered_machines, reported_relationships) = build_remote_topology(
            own_fingerprint.as_deref(),
            &machines,
            evidence.remote_topology,
        );
        let reconciled_pairings = build_reconciled_pairings(
            own_fingerprint.as_deref(),
            &machines,
            &reported_relationships,
        );
        let mut connection_traffic = HashMap::new();
        if !connectivity_stream_stale {
            for conn in live_connections {
                connection_traffic.insert(
                    conn.connection_id.clone(),
                    evidence.traffic_sampler.reading_for(&conn.connection_id),
                );
            }
        }

        Self {
            this_machine: LocalMachineNode {
                fingerprint: own_fingerprint,
                selected_remote,
            },
            machines,
            evidence: evidence.standing,
            connectivity_stream_stale,
            connection_traffic,
            tailscale_status: effective_tailscale_status,
            tailscale_sample_age_ms: if allow_tailscale_match {
                tailscale_sample_age_ms
            } else {
                None
            },
            discovery_standing: evidence.local_discovery.standing,
            discovery_browse_generation: evidence.local_discovery.browse_generation,
            discovery_correlation_support: evidence.local_discovery.correlation_support,
            discovery_groups,
            coverage,
            discovered_machines,
            reported_relationships,
            reconciled_pairings,
        }
    }

    pub(crate) fn discovered_machine(&self, fingerprint: &str) -> Option<&DiscoveredMachineNode> {
        self.discovered_machines
            .iter()
            .find(|m| m.fingerprint == fingerprint)
    }

    pub(crate) fn reported_relationship(
        &self,
        reporter_fingerprint: &str,
        direction: DisclosedDirection,
        peer_fingerprint: &str,
    ) -> Option<&AttributedRelationship> {
        self.reported_relationships.iter().find(|r| {
            r.reporter_fingerprint == reporter_fingerprint
                && r.direction == direction
                && r.peer_fingerprint == peer_fingerprint
        })
    }

    pub(crate) fn traffic_rate(&self, connection_id: &str) -> TrafficRateReading {
        self.connection_traffic
            .get(connection_id)
            .copied()
            .unwrap_or(TrafficRateReading::Unavailable)
    }

    pub(crate) fn reported_connection(
        &self,
        reporter_fingerprint: &str,
        direction: DisclosedDirection,
        peer_fingerprint: &str,
        connection_id: &str,
    ) -> Option<(&AttributedRelationship, &DisclosedConnection)> {
        let rel = self.reported_relationship(reporter_fingerprint, direction, peer_fingerprint)?;
        let conn = rel.connection(connection_id)?;
        Some((rel, conn))
    }

    pub(crate) fn canonical_directed_endpoints<'a>(
        reporter_fingerprint: &'a str,
        direction: DisclosedDirection,
        peer_fingerprint: &'a str,
    ) -> Option<(&'a str, &'a str)> {
        match direction {
            DisclosedDirection::Outgoing => Some((reporter_fingerprint, peer_fingerprint)),
            DisclosedDirection::Incoming => Some((peer_fingerprint, reporter_fingerprint)),
            DisclosedDirection::Unknown => None,
        }
    }

    pub(crate) fn reconciled_pairing(
        &self,
        source_fingerprint: &str,
        target_fingerprint: &str,
    ) -> Option<&ReconciledDirectedPairing> {
        self.reconciled_pairings.iter().find(|p| {
            p.source_fingerprint == source_fingerprint && p.target_fingerprint == target_fingerprint
        })
    }

    pub(crate) fn reconciled_match_for_local_connection(
        &self,
        direction: ConnectionDirection,
        peer_fingerprint: &str,
        local_connection_id: &str,
    ) -> Option<&ReconciledConnection> {
        let own_fp = self.this_machine.fingerprint.as_deref()?;
        let (src_fp, dst_fp) = match direction {
            ConnectionDirection::Outgoing => (own_fp, peer_fingerprint),
            ConnectionDirection::Incoming => (peer_fingerprint, own_fp),
        };
        let pairing = self.reconciled_pairing(src_fp, dst_fp)?;
        pairing.connections.iter().find(|conn| {
            matches!(
                conn,
                ReconciledConnection::Matched {
                    primary_account,
                    ..
                } if primary_account.is_local && primary_account.connection_id == local_connection_id
            )
        })
    }

    pub(crate) fn reconciled_match_for_reported_connection(
        &self,
        reporter_fingerprint: &str,
        direction: DisclosedDirection,
        peer_fingerprint: &str,
        connection_id: &str,
    ) -> Option<&ReconciledConnection> {
        let (src_fp, dst_fp) =
            Self::canonical_directed_endpoints(reporter_fingerprint, direction, peer_fingerprint)?;
        let pairing = self.reconciled_pairing(src_fp, dst_fp)?;
        pairing.connections.iter().find(|conn| match conn {
            ReconciledConnection::Matched {
                primary_account,
                secondary_account,
                ..
            } => {
                (!primary_account.is_local
                    && primary_account.source_fingerprint == reporter_fingerprint
                    && primary_account.connection_id == connection_id)
                    || (!secondary_account.is_local
                        && secondary_account.source_fingerprint == reporter_fingerprint
                        && secondary_account.connection_id == connection_id)
            }
            ReconciledConnection::Unmatched(_) => false,
        })
    }

    /// Returns `true` when a reported connection positively matched another
    /// account (either local evidence on this machine or the canonical source
    /// endpoint of a remote-to-remote match) so the graph/list counts and
    /// draws that connection once instead of duplicating it (`#1297`).
    pub(crate) fn is_reported_connection_absorbed(
        &self,
        reporter_fingerprint: &str,
        direction: DisclosedDirection,
        peer_fingerprint: &str,
        connection_id: &str,
    ) -> bool {
        let Some(ReconciledConnection::Matched {
            primary_account, ..
        }) = self.reconciled_match_for_reported_connection(
            reporter_fingerprint,
            direction,
            peer_fingerprint,
            connection_id,
        )
        else {
            return false;
        };
        primary_account.is_local
            || primary_account.source_fingerprint != reporter_fingerprint
            || primary_account.connection_id != connection_id
    }

    pub(crate) fn discovery_group(&self, group_id: &str) -> Option<&DiscoveryGroupNode> {
        self.discovery_groups.iter().find(|g| g.id == group_id)
    }

    pub(crate) fn machine(&self, fingerprint: &str) -> Option<&MachineNode> {
        self.machines.iter().find(|m| m.fingerprint == fingerprint)
    }

    pub(crate) fn outgoing(&self, fingerprint: &str, alias: &str) -> Option<&OutgoingPairing> {
        self.machine(fingerprint)?
            .outgoing
            .iter()
            .find(|p| p.alias == alias)
    }

    pub(crate) fn incoming(&self, fingerprint: &str, peer_id: &str) -> Option<&IncomingPairing> {
        self.machine(fingerprint)?
            .incoming
            .iter()
            .find(|p| p.peer_id == peer_id)
    }

    pub(crate) fn connection(
        &self,
        fingerprint: &str,
        direction: ConnectionDirection,
        pairing_key: &str,
        connection_id: &str,
    ) -> Option<&LiveConnectionRecord> {
        match direction {
            ConnectionDirection::Outgoing => self
                .outgoing(fingerprint, pairing_key)?
                .connections
                .iter()
                .find(|c| c.connection_id == connection_id),
            ConnectionDirection::Incoming => self
                .incoming(fingerprint, pairing_key)?
                .connections
                .iter()
                .find(|c| c.connection_id == connection_id),
        }
    }

    /// Chronological bounded timeline for one inspected connection (live or
    /// ended), including pairing-level local events while strictly excluding
    /// other independent connections (`#1281`).
    pub(crate) fn connection_history(
        &self,
        fingerprint: &str,
        direction: ConnectionDirection,
        pairing_key: &str,
        connection_id: &str,
    ) -> Vec<PresentedHistoryEvent> {
        let raw = match direction {
            ConnectionDirection::Outgoing => self
                .outgoing(fingerprint, pairing_key)
                .map(|p| p.history.as_slice())
                .unwrap_or(&[]),
            ConnectionDirection::Incoming => self
                .incoming(fingerprint, pairing_key)
                .map(|p| p.history.as_slice())
                .unwrap_or(&[]),
        };
        connection_timeline(raw, connection_id)
    }

    pub(crate) fn live_connection_count(&self) -> usize {
        self.machines
            .iter()
            .map(|m| {
                m.outgoing
                    .iter()
                    .map(|p| p.connections.len())
                    .sum::<usize>()
                    + m.incoming
                        .iter()
                        .map(|p| p.connections.len())
                        .sum::<usize>()
            })
            .sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.machines.is_empty() && self.discovered_machines.is_empty()
    }

    /// Explains missing, unsupported, and permission-limited evidence for a
    /// local pairing or connection without exposing raw identifiers or errors
    /// (`#1283`).
    pub(crate) fn evidence_limitations_for(
        &self,
        selection: &MapSelection,
        ended: Option<&EndedConnectionRecord>,
    ) -> Vec<String> {
        let mut notes = Vec::new();
        if self.connectivity_stream_stale {
            notes.push(
                "Live local connectivity evidence is temporarily stale; awaiting a fresh snapshot."
                    .to_owned(),
            );
        }
        match self.evidence {
            EvidenceStanding::Complete => {}
            EvidenceStanding::Partial {
                remotes_heard: true,
                peers_heard: false,
            } => notes.push("Incoming peer evidence is currently unavailable.".to_owned()),
            EvidenceStanding::Partial {
                remotes_heard: false,
                peers_heard: true,
            } => notes.push("Outgoing remote evidence is currently unavailable.".to_owned()),
            EvidenceStanding::Partial { .. } | EvidenceStanding::Unavailable => {
                notes.push("Local pairing evidence is currently unavailable.".to_owned())
            }
        }
        match self.discovery_standing {
            LocalDiscoveryStanding::Active => {}
            LocalDiscoveryStanding::DeniedOrDisabled => notes.push(
                "Local network discovery is turned off or permission-limited on this machine."
                    .to_owned(),
            ),
            LocalDiscoveryStanding::Unavailable => {
                notes.push("Local discovery evidence is currently unavailable.".to_owned())
            }
        }
        match selection {
            MapSelection::Outgoing { fingerprint, alias } => {
                if let Some(out) = self.outgoing(fingerprint, alias) {
                    if out.access.is_paused() {
                        notes.push(
                            "Access is paused on this pairing (permission-limited; tracked separately from connectivity)."
                                .to_owned(),
                        );
                    }
                    if out.aggregate_backup.is_some() {
                        notes.push(
                            "Backup ownership across concurrent connections is unknown.".to_owned(),
                        );
                    }
                }
            }
            MapSelection::Incoming {
                fingerprint,
                peer_id,
            } => {
                notes.push(
                    "Explicit connectivity checks and offered ways are only available for this machine's outgoing pairings."
                        .to_owned(),
                );
                if let Some(inc) = self.incoming(fingerprint, peer_id)
                    && inc.access.is_paused()
                {
                    notes.push(
                        "Access is paused on this incoming pairing (permission-limited; tracked separately from connectivity)."
                            .to_owned(),
                    );
                }
            }
            MapSelection::Connection {
                fingerprint,
                direction,
                pairing_key,
                connection_id,
            } => {
                if *direction == ConnectionDirection::Incoming {
                    notes.push(
                        "Explicit connectivity checks and offered ways are only available for this machine's outgoing pairings."
                            .to_owned(),
                    );
                }
                let access_paused = match direction {
                    ConnectionDirection::Outgoing => self
                        .outgoing(fingerprint, pairing_key)
                        .is_some_and(|o| o.access.is_paused()),
                    ConnectionDirection::Incoming => self
                        .incoming(fingerprint, pairing_key)
                        .is_some_and(|i| i.access.is_paused()),
                };
                if access_paused {
                    notes.push(
                        "Access is paused on this pairing (permission-limited; tracked separately from connectivity)."
                            .to_owned(),
                    );
                }
                let conn = self
                    .connection(fingerprint, *direction, pairing_key, connection_id)
                    .or_else(|| {
                        ended
                            .filter(|e| e.record.connection_id == *connection_id)
                            .map(|e| &e.record)
                    });
                if let Some(conn) = conn {
                    if conn.backups.is_empty() && conn.backup_evidence != BackupEvidence::Complete {
                        notes.push("Backup evidence is incomplete on this connection.".to_owned());
                    }
                    if let Some(primary) = &conn.primary {
                        let is_quic = matches!(
                            primary.kind,
                            ServingPathKind::DirectQuic | ServingPathKind::RelayQuic
                        );
                        if matches!(
                            primary.latency,
                            shaman_protocol::PathLatencyReading::Unavailable
                        ) {
                            notes.push(if is_quic {
                                "Round-trip latency is currently unavailable on this QUIC path."
                                    .to_owned()
                            } else {
                                "End-to-end round-trip latency is unsupported on this transport."
                                    .to_owned()
                            });
                        }
                        if matches!(primary.loss, shaman_protocol::PathLossReading::Unavailable) {
                            notes.push(if is_quic {
                                "Estimated packet loss is currently unavailable on this QUIC path."
                                    .to_owned()
                            } else {
                                "Estimated packet loss is unsupported on this transport.".to_owned()
                            });
                        }
                    }
                    for missing in &conn.missing_evidence {
                        notes.push(missing.label().to_owned());
                    }
                }
            }
            _ => {}
        }
        notes
    }

    /// Formats a user-initiated redacted diagnostic summary for `selection`
    /// using the strict `#1252` / `#1283` allowlist. Always produces the exact
    /// same redacted output regardless of whether technical details are
    /// currently revealed in the inspector.
    pub(crate) fn redacted_diagnostics_for(
        &self,
        selection: &MapSelection,
        ended: Option<&EndedConnectionRecord>,
        revealed_remote: Option<&shaman_protocol::DisclosedConnectionDetail>,
    ) -> Option<String> {
        let evidence_limitations = self.evidence_limitations_for(selection, ended);
        let evidence_stale = self.connectivity_stream_stale || self.evidence.is_unavailable();
        match selection {
            MapSelection::Outgoing { fingerprint, alias } => {
                let out = self.outgoing(fingerprint, alias)?;
                let connections = out
                    .connections
                    .iter()
                    .enumerate()
                    .map(|(idx, record)| RedactedDiagnosticsConnection {
                        anonymous_ref: anonymous_connection_ref(
                            &record.connection_id,
                            &out.history,
                            idx,
                        ),
                        record,
                        ended: false,
                    })
                    .collect();
                Some(format_redacted_diagnostics(&RedactedDiagnosticsInput {
                    scope: RedactedDiagnosticsScope::OutgoingPairing,
                    access: out.access.redacted_category(),
                    evidence_stale,
                    connections,
                    aggregate_backup: out.aggregate_backup,
                    offered_ways: &out.way_categories,
                    attempts: &out.attempts,
                    check_standing: out.check_standing,
                    recovery_note: out.diagnostic_note.as_deref(),
                    discovery_standing: self.discovery_standing,
                    evidence_limitations,
                    history: &out.history,
                }))
            }
            MapSelection::Incoming {
                fingerprint,
                peer_id,
            } => {
                let inc = self.incoming(fingerprint, peer_id)?;
                let connections = inc
                    .connections
                    .iter()
                    .enumerate()
                    .map(|(idx, record)| RedactedDiagnosticsConnection {
                        anonymous_ref: anonymous_connection_ref(
                            &record.connection_id,
                            &inc.history,
                            idx,
                        ),
                        record,
                        ended: false,
                    })
                    .collect();
                Some(format_redacted_diagnostics(&RedactedDiagnosticsInput {
                    scope: RedactedDiagnosticsScope::IncomingPairing,
                    access: inc.access.redacted_category(),
                    evidence_stale,
                    connections,
                    aggregate_backup: None,
                    offered_ways: &[],
                    attempts: &[],
                    check_standing: ExplicitCheckStanding::NotRun,
                    recovery_note: None,
                    discovery_standing: self.discovery_standing,
                    evidence_limitations,
                    history: &inc.history,
                }))
            }
            MapSelection::Connection {
                fingerprint,
                direction,
                pairing_key,
                connection_id,
            } => {
                let live_conn =
                    self.connection(fingerprint, *direction, pairing_key, connection_id);
                let ended_conn = ended
                    .filter(|e| e.record.connection_id == *connection_id)
                    .map(|e| &e.record);
                let (record, is_ended) = match (live_conn, ended_conn) {
                    (Some(c), _) => (c, false),
                    (None, Some(c)) => (c, true),
                    (None, None) => return None,
                };
                match direction {
                    ConnectionDirection::Outgoing => {
                        let out = self.outgoing(fingerprint, pairing_key);
                        let fallback_idx = out
                            .and_then(|o| {
                                o.connections
                                    .iter()
                                    .position(|c| c.connection_id == *connection_id)
                            })
                            .unwrap_or(0);
                        let history_slice = out.map(|o| o.history.as_slice()).unwrap_or(&[]);
                        let conn_entry = RedactedDiagnosticsConnection {
                            anonymous_ref: anonymous_connection_ref(
                                &record.connection_id,
                                history_slice,
                                fallback_idx,
                            ),
                            record,
                            ended: is_ended,
                        };
                        let raw_history: Vec<RedactedHistoryEntry> = out
                            .map(|o| {
                                o.history
                                    .iter()
                                    .filter(|e| {
                                        e.connection_id.as_deref() == Some(connection_id.as_str())
                                            || e.connection_id.is_none()
                                    })
                                    .cloned()
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(format_redacted_diagnostics(&RedactedDiagnosticsInput {
                            scope: RedactedDiagnosticsScope::OutgoingConnection,
                            access: out
                                .map(|o| o.access.redacted_category())
                                .unwrap_or(RedactedAccessCategory::Unknown),
                            evidence_stale,
                            connections: vec![conn_entry],
                            aggregate_backup: out.and_then(|o| o.aggregate_backup),
                            offered_ways: out.map(|o| o.way_categories.as_slice()).unwrap_or(&[]),
                            attempts: out.map(|o| o.attempts.as_slice()).unwrap_or(&[]),
                            check_standing: out
                                .map(|o| o.check_standing)
                                .unwrap_or(ExplicitCheckStanding::NotRun),
                            recovery_note: out.and_then(|o| o.diagnostic_note.as_deref()),
                            discovery_standing: self.discovery_standing,
                            evidence_limitations,
                            history: &raw_history,
                        }))
                    }
                    ConnectionDirection::Incoming => {
                        let inc = self.incoming(fingerprint, pairing_key);
                        let fallback_idx = inc
                            .and_then(|i| {
                                i.connections
                                    .iter()
                                    .position(|c| c.connection_id == *connection_id)
                            })
                            .unwrap_or(0);
                        let history_slice = inc.map(|i| i.history.as_slice()).unwrap_or(&[]);
                        let conn_entry = RedactedDiagnosticsConnection {
                            anonymous_ref: anonymous_connection_ref(
                                &record.connection_id,
                                history_slice,
                                fallback_idx,
                            ),
                            record,
                            ended: is_ended,
                        };
                        let raw_history: Vec<RedactedHistoryEntry> = inc
                            .map(|i| {
                                i.history
                                    .iter()
                                    .filter(|e| {
                                        e.connection_id.as_deref() == Some(connection_id.as_str())
                                            || e.connection_id.is_none()
                                    })
                                    .cloned()
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(format_redacted_diagnostics(&RedactedDiagnosticsInput {
                            scope: RedactedDiagnosticsScope::IncomingConnection,
                            access: inc
                                .map(|i| i.access.redacted_category())
                                .unwrap_or(RedactedAccessCategory::Unknown),
                            evidence_stale,
                            connections: vec![conn_entry],
                            aggregate_backup: None,
                            offered_ways: &[],
                            attempts: &[],
                            check_standing: ExplicitCheckStanding::NotRun,
                            recovery_note: None,
                            discovery_standing: self.discovery_standing,
                            evidence_limitations,
                            history: &raw_history,
                        }))
                    }
                }
            }
            MapSelection::ReportedRelationship {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
            } => {
                let rel =
                    self.reported_relationship(reporter_fingerprint, *direction, peer_fingerprint)?;
                let conns: Vec<&DisclosedConnection> = rel.connections.iter().collect();
                Some(
                    shaman_client_model::network_topology::format_remote_redacted_diagnostics(
                        false,
                        rel.stale,
                        rel.history_gap,
                        &conns,
                        &rel.recent_changes,
                    ),
                )
            }
            MapSelection::ReportedConnection {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
                connection_id,
            } => {
                let (rel, conn) = self.reported_connection(
                    reporter_fingerprint,
                    *direction,
                    peer_fingerprint,
                    connection_id,
                )?;
                let matching_detail = revealed_remote.filter(|d| {
                    d.reporter_fingerprint == *reporter_fingerprint
                        && d.direction == *direction
                        && d.peer_fingerprint == *peer_fingerprint
                        && d.connection_id == *connection_id
                        && revealed_detail_matches_connection(d, conn)
                });
                if let Some(detail) = matching_detail {
                    Some(
                        shaman_client_model::network_topology::format_redacted_remote_connection_diagnostics(
                            rel.direction,
                            conn,
                            rel.stale,
                            rel.delayed,
                            rel.last_progress_age_ms,
                            Some(detail),
                        ),
                    )
                } else {
                    let history: Vec<DisclosedHistoryEvent> = rel
                        .connection_history(connection_id)
                        .into_iter()
                        .cloned()
                        .collect();
                    Some(
                        shaman_client_model::network_topology::format_remote_redacted_diagnostics(
                            true,
                            rel.stale,
                            rel.history_gap,
                            &[conn],
                            &history,
                        ),
                    )
                }
            }
            _ => None,
        }
    }
}

fn build_remote_topology(
    own_fingerprint: Option<&str>,
    local_machines: &[MachineNode],
    remote_topology: &RemoteNetworkTopologySnapshot,
) -> (
    Vec<ReporterCoverage>,
    Vec<DiscoveredMachineNode>,
    Vec<AttributedRelationship>,
) {
    let mut coverage = remote_topology.coverage.clone();
    coverage.sort_by(|a, b| {
        a.reporter_name
            .to_ascii_lowercase()
            .cmp(&b.reporter_name.to_ascii_lowercase())
            .then_with(|| a.reporter_fingerprint.cmp(&b.reporter_fingerprint))
    });

    let local_fps: std::collections::HashSet<&str> = local_machines
        .iter()
        .map(|m| m.fingerprint.as_str())
        .collect();

    #[derive(Default)]
    struct DiscoveredAcc {
        attributed_names: Vec<(String, String)>,
        reporters: Vec<String>,
        relationships: Vec<AttributedRelationship>,
    }

    let mut reported_relationships = Vec::new();
    let mut discovered_by_fp: BTreeMap<String, DiscoveredAcc> = BTreeMap::new();

    for report in &remote_topology.reports {
        for rel in &report.relationships {
            let is_self = own_fingerprint.is_some_and(|fp| fp == rel.peer_fingerprint);
            let is_local = local_fps.contains(rel.peer_fingerprint.as_str());
            let peer_is_discovered = !is_self && !is_local;

            let attributed = AttributedRelationship {
                reporter_fingerprint: report.reporter_fingerprint.clone(),
                reporter_name: report.reporter_name.clone(),
                direction: rel.direction,
                peer_fingerprint: rel.peer_fingerprint.clone(),
                peer_name: rel.peer_name.clone(),
                connectivity: rel.connectivity,
                connections: if report.stale {
                    Vec::new()
                } else {
                    rel.connections.clone()
                },
                stale: report.stale,
                delayed: report.delayed,
                last_progress_age_ms: report.last_progress_age_ms,
                peer_is_discovered,
                recent_changes: rel.recent_changes.clone(),
                history_gap: report.history_gap || rel.history_truncated,
            };

            if peer_is_discovered {
                let entry = discovered_by_fp
                    .entry(rel.peer_fingerprint.clone())
                    .or_default();
                let name_pair = (report.reporter_name.clone(), rel.peer_name.clone());
                if !entry.attributed_names.contains(&name_pair) {
                    entry.attributed_names.push(name_pair);
                }
                if !entry.reporters.contains(&report.reporter_name) {
                    entry.reporters.push(report.reporter_name.clone());
                }
                entry.relationships.push(attributed.clone());
            }

            reported_relationships.push(attributed);
        }
    }

    reported_relationships.sort_by(|a, b| {
        a.reporter_name
            .to_ascii_lowercase()
            .cmp(&b.reporter_name.to_ascii_lowercase())
            .then_with(|| {
                a.peer_name
                    .to_ascii_lowercase()
                    .cmp(&b.peer_name.to_ascii_lowercase())
            })
            .then_with(|| a.direction.cmp(&b.direction))
            .then_with(|| a.peer_fingerprint.cmp(&b.peer_fingerprint))
    });

    let mut discovered_machines = Vec::with_capacity(discovered_by_fp.len());
    for (
        fingerprint,
        DiscoveredAcc {
            mut attributed_names,
            mut reporters,
            mut relationships,
        },
    ) in discovered_by_fp
    {
        attributed_names.sort_by(|a, b| {
            a.0.to_ascii_lowercase()
                .cmp(&b.0.to_ascii_lowercase())
                .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
        });
        reporters.sort_by_key(|a| a.to_ascii_lowercase());
        relationships.sort_by(|a, b| {
            a.reporter_name
                .to_ascii_lowercase()
                .cmp(&b.reporter_name.to_ascii_lowercase())
                .then_with(|| a.direction.cmp(&b.direction))
        });
        let primary_name = attributed_names
            .first()
            .map(|(_, name)| name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| short_fingerprint(&fingerprint));
        discovered_machines.push(DiscoveredMachineNode {
            fingerprint,
            primary_name,
            attributed_names,
            reporters,
            relationships,
        });
    }

    discovered_machines.sort_by(|a, b| {
        a.primary_name
            .to_ascii_lowercase()
            .cmp(&b.primary_name.to_ascii_lowercase())
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });

    (coverage, discovered_machines, reported_relationships)
}

fn build_reconciled_pairings(
    own_fingerprint: Option<&str>,
    local_machines: &[MachineNode],
    reported_relationships: &[AttributedRelationship],
) -> Vec<ReconciledDirectedPairing> {
    #[derive(Default)]
    struct PairingAccounts {
        source_accounts: Vec<AttributedConnectionAccount>,
        target_accounts: Vec<AttributedConnectionAccount>,
    }

    let mut by_directed: BTreeMap<(String, String), PairingAccounts> = BTreeMap::new();

    if let Some(own_fp) = own_fingerprint {
        for machine in local_machines {
            for out in &machine.outgoing {
                for conn in &out.connections {
                    let entry = by_directed
                        .entry((own_fp.to_owned(), out.fingerprint.clone()))
                        .or_default();
                    entry
                        .source_accounts
                        .push(AttributedConnectionAccount::from_local(
                            conn,
                            own_fp,
                            "This machine",
                            Some(0),
                        ));
                }
            }
            for inc in &machine.incoming {
                for conn in &inc.connections {
                    let entry = by_directed
                        .entry((inc.fingerprint.clone(), own_fp.to_owned()))
                        .or_default();
                    entry
                        .target_accounts
                        .push(AttributedConnectionAccount::from_local(
                            conn,
                            own_fp,
                            "This machine",
                            Some(0),
                        ));
                }
            }
        }
    }

    for rel in reported_relationships {
        if rel.stale {
            continue;
        }
        let Some((src_fp, dst_fp)) = NetworkMapSnapshot::canonical_directed_endpoints(
            &rel.reporter_fingerprint,
            rel.direction,
            &rel.peer_fingerprint,
        ) else {
            continue;
        };
        for conn in &rel.connections {
            let Some(account) = AttributedConnectionAccount::from_disclosed(
                conn,
                &rel.reporter_fingerprint,
                &rel.reporter_name,
                rel.direction,
                rel.last_progress_age_ms,
            ) else {
                continue;
            };
            let entry = by_directed
                .entry((src_fp.to_owned(), dst_fp.to_owned()))
                .or_default();
            match rel.direction {
                DisclosedDirection::Outgoing => entry.source_accounts.push(account),
                DisclosedDirection::Incoming => entry.target_accounts.push(account),
                DisclosedDirection::Unknown => {}
            }
        }
    }

    by_directed
        .into_iter()
        .map(|((src_fp, dst_fp), accounts)| {
            reconcile_directed_pairing(
                src_fp,
                dst_fp,
                accounts.source_accounts,
                accounts.target_accounts,
            )
        })
        .collect()
}

fn outgoing_connectivity(
    remote: &Remote,
    passive: Option<&RemoteConnectivitySnapshot>,
    live_connections: &[LiveConnectionRecord],
    passive_loaded: bool,
) -> OutgoingConnectivity {
    match remote.status {
        RemoteStatus::Revoked => return OutgoingConnectivity::Revoked,
        RemoteStatus::Behind => return OutgoingConnectivity::NeedsRemoteUpdate,
        RemoteStatus::Ahead => return OutgoingConnectivity::NeedsLocalUpdate,
        RemoteStatus::Unavailable => return OutgoingConnectivity::Unavailable,
        RemoteStatus::Available => {}
    }
    if !live_connections.is_empty() {
        let path_summary = if live_connections.len() == 1 {
            live_connections[0].primary_label()
        } else {
            format!("{} live connections", live_connections.len())
        };
        let is_relay = live_connections
            .iter()
            .any(|c| c.primary.as_ref().is_some_and(|p| p.kind.is_relay()));
        return OutgoingConnectivity::Connected {
            path_summary,
            is_relay,
        };
    }
    // Never infer a live connection from `remote.ways`. Only an explicit existing passive
    // connectivity observation with a reported active connection establishes a connected state,
    // and only a loaded passive loopback observation establishes Idle (otherwise Unknown).
    if let Some(obs) = passive {
        if let Some(path) = obs.selected_work_path {
            return OutgoingConnectivity::Connected {
                path_summary: path.label().to_owned(),
                is_relay: path.is_relay(),
            };
        }
        if !obs.connections.is_empty() {
            let path_summary = if obs.connections.len() == 1 {
                obs.connections[0].path.label().to_owned()
            } else {
                format!(
                    "{} connections",
                    obs.connections.iter().map(|c| c.connections).sum::<u32>()
                )
            };
            let is_relay = obs.connections.iter().any(|c| c.path.is_relay());
            return OutgoingConnectivity::Connected {
                path_summary,
                is_relay,
            };
        }
        return OutgoingConnectivity::Idle;
    }
    if passive_loaded {
        OutgoingConnectivity::Idle
    } else {
        OutgoingConnectivity::Unknown
    }
}

fn incoming_connectivity(
    peer: &Peer,
    live_connections: &[LiveConnectionRecord],
) -> IncomingConnectivity {
    if peer.behind {
        return IncomingConnectivity::NeedsPeerUpdate;
    }
    if !live_connections.is_empty() {
        let active_paths = live_connections
            .iter()
            .map(LiveConnectionRecord::primary_label)
            .collect();
        return IncomingConnectivity::Connected { active_paths };
    }
    if peer.connected {
        let active_paths = peer
            .active_paths
            .iter()
            .map(format_peer_active_path)
            .collect();
        return IncomingConnectivity::Connected { active_paths };
    }
    IncomingConnectivity::Idle {
        last_seen_at: peer.last_seen_at,
    }
}

fn format_peer_active_path(path: &PeerActivePath) -> String {
    path.label()
}

/// Builds local discovery groups from `local_discovery` for paired identities
/// present in `machines`, advancing ages by `elapsed_ms`, pruning expired
/// associations (`elapsed_ms >= expires_in_ms`), combining reversible pairwise
/// inferred Ethernet + Wi-Fi groups only when `correlation_support == Enabled`
/// and corroboration is still fresh (`elapsed_ms < corroboration_expires_in_ms`),
/// and attaching all supported associations onto each single `MachineNode`
/// (`#1286`, `#1287`).
fn build_discovery_groups(
    machines: &mut [MachineNode],
    local_discovery: &LocalDiscoverySnapshot,
    elapsed_ms: u64,
    local_group_labels: &HashMap<String, String>,
) -> Vec<DiscoveryGroupNode> {
    if local_discovery.standing != LocalDiscoveryStanding::Active {
        return Vec::new();
    }

    let machine_lookup: HashMap<String, (String, Option<String>, bool)> = machines
        .iter()
        .map(|m| {
            let active_out = m.outgoing.iter().find_map(|o| match &o.connectivity {
                OutgoingConnectivity::Connected {
                    path_summary,
                    is_relay,
                } => Some((path_summary.clone(), *is_relay)),
                _ => None,
            });
            let (path_summary, uses_relay) = match active_out {
                Some((summary, is_relay)) => (Some(summary), is_relay),
                None => (None, false),
            };
            (
                m.fingerprint.clone(),
                (m.primary_name.clone(), path_summary, uses_relay),
            )
        })
        .collect();

    struct LiveInterfaceGroup<'a> {
        raw: &'a shaman_protocol::LocalDiscoveryInterfaceGroup,
        members: Vec<DiscoveryGroupMember>,
        freshest_age_ms: u64,
    }

    let mut live_by_idx: BTreeMap<u32, LiveInterfaceGroup<'_>> = BTreeMap::new();
    for raw in &local_discovery.groups {
        let mut members = Vec::new();
        for assoc in &raw.associations {
            if elapsed_ms >= assoc.expires_in_ms {
                continue;
            }
            let Some((primary_name, active_outgoing_path, uses_relay)) =
                machine_lookup.get(&assoc.fingerprint)
            else {
                // Only show accepted announcements for paired identities present on the map.
                continue;
            };
            members.push(DiscoveryGroupMember {
                fingerprint: assoc.fingerprint.clone(),
                primary_name: primary_name.clone(),
                age_ms: assoc.age_ms.saturating_add(elapsed_ms),
                expires_in_ms: assoc.expires_in_ms.saturating_sub(elapsed_ms),
                active_outgoing_path: active_outgoing_path.clone(),
                uses_relay: *uses_relay,
            });
        }
        if members.is_empty() {
            continue;
        }
        members.sort_by(|a, b| {
            a.primary_name
                .to_ascii_lowercase()
                .cmp(&b.primary_name.to_ascii_lowercase())
                .then_with(|| a.fingerprint.cmp(&b.fingerprint))
        });
        let freshest_age_ms = members
            .iter()
            .map(|m| m.age_ms)
            .min()
            .unwrap_or(raw.freshest_age_ms);
        live_by_idx.insert(
            raw.interface_index,
            LiveInterfaceGroup {
                raw,
                members,
                freshest_age_ms,
            },
        );
    }

    let mut raw_groups: Vec<DiscoveryGroupNode> = Vec::new();
    let mut fallback_ordinal = 1usize;

    // Combine pairwise inferred Ethernet + Wi-Fi groups only when platform
    // correlation is enabled and corroboration is still fresh; otherwise keep
    // every per-interface group separate and immediately usable.
    if local_discovery.correlation_support == LocalDiscoveryPlatformSupport::Enabled {
        for inf in &local_discovery.inferred_groups {
            if elapsed_ms >= inf.corroboration_expires_in_ms || inf.interface_indices.len() != 2 {
                continue;
            }
            let mut indices = inf.interface_indices.clone();
            indices.sort_unstable();
            indices.dedup();
            if indices.len() != 2 {
                continue;
            }
            let (idx_a, idx_b) = (indices[0], indices[1]);
            if !live_by_idx.contains_key(&idx_a) || !live_by_idx.contains_key(&idx_b) {
                continue;
            }
            let (Some(group_a), Some(group_b)) =
                (live_by_idx.remove(&idx_a), live_by_idx.remove(&idx_b))
            else {
                continue;
            };

            // Deduplicate paired members across both interfaces by full fingerprint.
            let mut merged_members: HashMap<String, DiscoveryGroupMember> = HashMap::new();
            for member in group_a.members.into_iter().chain(group_b.members) {
                merged_members
                    .entry(member.fingerprint.clone())
                    .and_modify(|existing| {
                        if member.age_ms < existing.age_ms {
                            existing.age_ms = member.age_ms;
                        }
                        if member.expires_in_ms > existing.expires_in_ms {
                            existing.expires_in_ms = member.expires_in_ms;
                        }
                    })
                    .or_insert(member);
            }
            let mut members: Vec<DiscoveryGroupMember> = merged_members.into_values().collect();
            members.sort_by(|a, b| {
                a.primary_name
                    .to_ascii_lowercase()
                    .cmp(&b.primary_name.to_ascii_lowercase())
                    .then_with(|| a.fingerprint.cmp(&b.fingerprint))
            });
            let freshest_age_ms = members
                .iter()
                .map(|m| m.age_ms)
                .min()
                .unwrap_or_else(|| group_a.freshest_age_ms.min(group_b.freshest_age_ms));

            let continuity = if inf.continuity_generation != 0 {
                inf.continuity_generation
            } else {
                local_discovery.browse_generation
            };
            let id = format!("lan-inferred:{continuity}:{idx_a}:{idx_b}");
            let interfaces = vec![
                DiscoveryGroupInterface {
                    interface_index: group_a.raw.interface_index,
                    interface_name: group_a.raw.interface_name.clone(),
                    interface_kind: group_a.raw.interface_kind,
                    interface_description: group_a.raw.interface_description.clone(),
                    wifi_name: group_a.raw.wifi_name.clone(),
                },
                DiscoveryGroupInterface {
                    interface_index: group_b.raw.interface_index,
                    interface_name: group_b.raw.interface_name.clone(),
                    interface_kind: group_b.raw.interface_kind,
                    interface_description: group_b.raw.interface_description.clone(),
                    wifi_name: group_b.raw.wifi_name.clone(),
                },
            ];

            let wifi_name = match (
                group_a
                    .raw
                    .wifi_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                group_b
                    .raw
                    .wifi_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(w), None) | (None, Some(w)) => Some(w.to_owned()),
                (Some(wa), Some(wb)) if wa.eq_ignore_ascii_case(wb) => Some(wa.to_owned()),
                _ => None,
            };
            let combined_desc = combined_interface_description(&interfaces);
            let combined_iface_names = interfaces
                .iter()
                .map(|i| i.interface_name.as_str())
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" + ");

            let (base_label, label_source) = resolve_group_label(
                local_group_labels.get(&id).map(String::as_str),
                wifi_name.as_deref(),
                combined_desc.as_deref(),
                &combined_iface_names,
                &mut fallback_ordinal,
            );

            raw_groups.push(DiscoveryGroupNode {
                id,
                interface_index: idx_a,
                interface_name: combined_iface_names,
                interface_kind: group_a.raw.interface_kind,
                interface_description: combined_desc,
                wifi_name,
                browse_generation: group_a.raw.browse_generation,
                display_label: base_label.clone(),
                base_label,
                label_source,
                has_duplicate_label: false,
                freshest_age_ms,
                members,
                inference: Some(InferredGroupEvidence {
                    corroboration: inf.corroboration,
                    corroboration_age_ms: inf.corroboration_age_ms.saturating_add(elapsed_ms),
                    corroboration_expires_in_ms: inf
                        .corroboration_expires_in_ms
                        .saturating_sub(elapsed_ms),
                    shared_announcement_count: inf.shared_announcement_count,
                    interfaces,
                }),
            });
        }
    }

    // Emit every remaining unmerged receiving interface as its own group.
    for (_, live) in live_by_idx {
        let raw = live.raw;
        let continuity = if raw.continuity_generation != 0 {
            raw.continuity_generation
        } else {
            raw.browse_generation
        };
        let id = format!("lan:{continuity}:{}", raw.interface_index);
        let (base_label, label_source) = resolve_group_label(
            local_group_labels.get(&id).map(String::as_str),
            raw.wifi_name.as_deref(),
            raw.interface_description.as_deref(),
            &raw.interface_name,
            &mut fallback_ordinal,
        );

        raw_groups.push(DiscoveryGroupNode {
            id,
            interface_index: raw.interface_index,
            interface_name: raw.interface_name.clone(),
            interface_kind: raw.interface_kind,
            interface_description: raw.interface_description.clone(),
            wifi_name: raw.wifi_name.clone(),
            browse_generation: raw.browse_generation,
            display_label: base_label.clone(),
            base_label,
            label_source,
            has_duplicate_label: false,
            freshest_age_ms: live.freshest_age_ms,
            members: live.members,
            inference: None,
        });
    }

    // Detect duplicate base labels across distinct groups and disambiguate
    // them without ever merging separate groups by name.
    let mut label_counts: HashMap<String, usize> = HashMap::new();
    for group in &raw_groups {
        *label_counts
            .entry(group.base_label.to_ascii_lowercase())
            .or_insert(0) += 1;
    }
    let mut duplicate_ordinals: HashMap<String, usize> = HashMap::new();
    for group in &mut raw_groups {
        let key = group.base_label.to_ascii_lowercase();
        let count = label_counts.get(&key).copied().unwrap_or(0);
        if count > 1 {
            group.has_duplicate_label = true;
            let ordinal = duplicate_ordinals.entry(key).or_insert(0);
            *ordinal += 1;
            let summary = group.redacted_interface_summary();
            group.display_label = format!("{} ({summary} · #{ordinal})", group.base_label);
        }
    }

    raw_groups.sort_by(|a, b| {
        a.display_label
            .to_ascii_lowercase()
            .cmp(&b.display_label.to_ascii_lowercase())
            .then_with(|| a.interface_index.cmp(&b.interface_index))
    });

    // Attach all supported group associations to each single `MachineNode`.
    for group in &raw_groups {
        let iface_summary = group.interface_summary();
        let is_inferred = group.is_inferred();
        for member in &group.members {
            if let Some(machine) = machines
                .iter_mut()
                .find(|m| m.fingerprint == member.fingerprint)
            {
                machine
                    .discovery_associations
                    .push(MachineDiscoveryAssociation {
                        group_id: group.id.clone(),
                        group_label: group.display_label.clone(),
                        interface_name: iface_summary.clone(),
                        interface_index: group.interface_index,
                        age_ms: member.age_ms,
                        is_inferred,
                    });
            }
        }
    }
    for machine in machines {
        machine.discovery_associations.sort_by(|a, b| {
            a.group_label
                .to_ascii_lowercase()
                .cmp(&b.group_label.to_ascii_lowercase())
                .then_with(|| a.interface_index.cmp(&b.interface_index))
        });
    }

    raw_groups
}

fn combined_interface_description(interfaces: &[DiscoveryGroupInterface]) -> Option<String> {
    let mut parts = Vec::new();
    for iface in interfaces {
        let label = iface
            .interface_description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if iface.interface_kind != LocalDiscoveryInterfaceKind::Unknown {
                    Some(iface.interface_kind.label())
                } else {
                    None
                }
            });
        if let Some(label) = label
            && !parts
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(label))
        {
            parts.push(label.to_owned());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" + "))
    }
}

/// Label precedence (`#1286`, `#1247`, `#1283`):
/// 1. Local user label
/// 2. Already available Wi-Fi name
/// 3. Human-readable interface description (never raw OS interface names like `en0`)
/// 4. Safe fallback (`Local network 1`, `Local network 2`, ...)
fn resolve_group_label(
    local_label: Option<&str>,
    wifi_name: Option<&str>,
    interface_description: Option<&str>,
    _interface_name: &str,
    fallback_ordinal: &mut usize,
) -> (String, DiscoveryLabelSource) {
    if let Some(label) = local_label.map(str::trim).filter(|s| !s.is_empty()) {
        return (label.to_owned(), DiscoveryLabelSource::LocalLabel);
    }
    if let Some(wifi) = wifi_name.map(str::trim).filter(|s| !s.is_empty()) {
        return (wifi.to_owned(), DiscoveryLabelSource::WifiName);
    }
    if let Some(desc) = interface_description
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return (desc.to_owned(), DiscoveryLabelSource::InterfaceDescription);
    }
    let ordinal = *fallback_ordinal;
    *fallback_ordinal += 1;
    (
        format!("Local network {ordinal}"),
        DiscoveryLabelSource::Fallback,
    )
}

/// Resolves an anonymous connection reference (`conn-{slot}`) aligned with
/// `RedactedHistoryEntry::connection_slot` when available, falling back to
/// `unnumbered-{n}` so an unnumbered connection can never collide with a
/// process-wide history slot in the same diagnostic copy (`#1283`).
fn anonymous_connection_ref(
    connection_id: &str,
    history: &[RedactedHistoryEntry],
    fallback_index: usize,
) -> String {
    if let Some(slot) = history
        .iter()
        .find(|e| e.connection_id.as_deref() == Some(connection_id))
        .and_then(|e| e.connection_slot)
    {
        format!("conn-{slot}")
    } else {
        format!("unnumbered-{}", fallback_index + 1)
    }
}

/// Short readable form of a fingerprint for compact badges.
pub(crate) fn short_fingerprint(fp: &str) -> String {
    let trimmed = fp.trim();
    if trimmed.len() <= 16 {
        trimmed.to_owned()
    } else {
        format!("{}…{}", &trimmed[..8], &trimmed[trimmed.len() - 4..])
    }
}

/// Which presentation a network map window is currently showing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MapPresentation {
    #[default]
    Graph,
    List,
}

/// Quick filter over pairings in a network map window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MapFilter {
    #[default]
    All,
    Active,
    Idle,
    Paused,
}

impl MapFilter {
    pub(crate) const ALL: [Self; 4] = [Self::All, Self::Active, Self::Idle, Self::Paused];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Connected",
            Self::Idle => "Idle",
            Self::Paused => "Paused",
        }
    }

    pub(crate) const fn key_suffix(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Idle => "idle",
            Self::Paused => "paused",
        }
    }
}

/// What is selected in a network map window, preserved across graph and list views.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum MapSelection {
    #[default]
    ThisMachine,
    Machine {
        fingerprint: String,
        alias: Option<String>,
    },
    Outgoing {
        fingerprint: String,
        alias: String,
    },
    Incoming {
        fingerprint: String,
        peer_id: String,
    },
    DiscoveryGroup {
        group_id: String,
    },
    Connection {
        fingerprint: String,
        direction: ConnectionDirection,
        pairing_key: String,
        connection_id: String,
    },
    DiscoveredMachine {
        fingerprint: String,
    },
    ReportedRelationship {
        reporter_fingerprint: String,
        direction: DisclosedDirection,
        peer_fingerprint: String,
    },
    ReportedConnection {
        reporter_fingerprint: String,
        direction: DisclosedDirection,
        peer_fingerprint: String,
        connection_id: String,
    },
}

impl MapSelection {
    pub(crate) fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::ThisMachine | Self::DiscoveryGroup { .. } => None,
            Self::Machine { fingerprint, .. }
            | Self::Outgoing { fingerprint, .. }
            | Self::Incoming { fingerprint, .. }
            | Self::Connection { fingerprint, .. }
            | Self::DiscoveredMachine { fingerprint } => Some(fingerprint.as_str()),
            Self::ReportedRelationship {
                peer_fingerprint, ..
            }
            | Self::ReportedConnection {
                peer_fingerprint, ..
            } => Some(peer_fingerprint.as_str()),
        }
    }

    pub(crate) fn group_id(&self) -> Option<&str> {
        match self {
            Self::DiscoveryGroup { group_id } => Some(group_id.as_str()),
            _ => None,
        }
    }
}

/// Inline rename draft for one local discovery group in a network map window.
pub(crate) struct GroupRenameDraft {
    pub(crate) group_id: String,
    pub(crate) input: TextEdit,
}

/// One entry in a window's independent Back/Forward navigation history.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NavEntry {
    pub(crate) selection: MapSelection,
    pub(crate) presentation: MapPresentation,
    pub(crate) viewport: Option<ViewportSnapshot>,
}

/// Preserved snapshot of a selected connection after it ends, kept only while
/// the reader keeps that ended connection selected (`#1279`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EndedConnectionRecord {
    pub(crate) fingerprint: String,
    pub(crate) direction: ConnectionDirection,
    pub(crate) pairing_key: String,
    pub(crate) record: LiveConnectionRecord,
}

/// One permitted receiving interface revealed on demand for an inspected local
/// pairing, connection, or discovery group (`#1283`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RevealedInterfaceDetail {
    pub(crate) group_label: String,
    pub(crate) interface_name: String,
    pub(crate) interface_index: Option<u32>,
    pub(crate) detail: Option<String>,
}

/// Ephemeral permitted technical details (addresses, technical hostnames,
/// relay URLs, and receiving interfaces) materialized ONLY on explicit
/// **Show network details** and immediately dropped/released when leaving
/// inspection (selection change, inspector close, map close, or window switch;
/// `#1253`, `#1283`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RevealedNetworkDetails {
    pub(crate) selection: MapSelection,
    pub(crate) ways: Vec<SavedWay>,
    pub(crate) interfaces: Vec<RevealedInterfaceDetail>,
}

/// Returns `true` when a revealed [`shaman_protocol::DisclosedConnectionDetail`]
/// still matches the live [`shaman_protocol::DisclosedConnection`]'s state,
/// primary path, and backup paths (`#1298`). Any path handoff or backup change
/// invalidates the revealed detail so stale measurements are never paired with
/// a new path.
pub(crate) fn revealed_detail_matches_connection(
    detail: &shaman_protocol::DisclosedConnectionDetail,
    conn: &shaman_protocol::DisclosedConnection,
) -> bool {
    if detail.state != conn.state {
        return false;
    }
    let primary_matches = match (&detail.primary, &conn.primary) {
        (Some(dp), Some(cp)) => {
            dp.path_id == cp.path_id
                && dp.kind == cp.kind
                && dp.reporter_leg_carrier == cp.reporter_leg_carrier
                && dp.peer_leg_carrier == cp.peer_leg_carrier
        }
        (None, None) => true,
        _ => false,
    };
    if !primary_matches || detail.backups.len() != conn.backups.len() {
        return false;
    }
    conn.backups.iter().all(|cb| {
        detail.backups.iter().any(|db| {
            db.path_id == cb.path_id
                && db.kind == cb.kind
                && db.state == cb.state
                && db.reporter_leg_carrier == cb.reporter_leg_carrier
                && db.peer_leg_carrier == cb.peer_leg_carrier
        })
    })
}

/// Ephemeral on-demand reveal state for one inspected reported remote
/// connection (`#1298`). Never stored in navigation history; dropped
/// immediately on leaving inspection, Back/Forward, replacement, withdrawal,
/// staleness, stream loss, or last-window cleanup.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum RemoteConnectionDetailState {
    #[default]
    Hidden,
    Loading {
        request_id: u64,
        selection: MapSelection,
    },
    Revealed {
        selection: MapSelection,
        detail: Box<shaman_protocol::DisclosedConnectionDetail>,
    },
    Unavailable {
        selection: MapSelection,
        status: shaman_protocol::RemoteConnectionDetailStatus,
    },
}

impl RevealedNetworkDetails {
    pub(crate) fn for_selection(
        selection: &MapSelection,
        snapshot: &NetworkMapSnapshot,
    ) -> Option<Self> {
        match selection {
            MapSelection::Outgoing { fingerprint, alias } => {
                let out = snapshot.outgoing(fingerprint, alias)?;
                let interfaces = snapshot
                    .machine(fingerprint)
                    .map(|m| {
                        m.discovery_associations
                            .iter()
                            .map(|a| RevealedInterfaceDetail {
                                group_label: a.group_label.clone(),
                                interface_name: a.interface_name.clone(),
                                interface_index: Some(a.interface_index),
                                detail: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(Self {
                    selection: selection.clone(),
                    ways: out.saved_ways.clone(),
                    interfaces,
                })
            }
            MapSelection::Incoming { fingerprint, .. } => {
                let interfaces = snapshot
                    .machine(fingerprint)
                    .map(|m| {
                        m.discovery_associations
                            .iter()
                            .map(|a| RevealedInterfaceDetail {
                                group_label: a.group_label.clone(),
                                interface_name: a.interface_name.clone(),
                                interface_index: Some(a.interface_index),
                                detail: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(Self {
                    selection: selection.clone(),
                    ways: Vec::new(),
                    interfaces,
                })
            }
            MapSelection::Connection {
                fingerprint,
                direction,
                pairing_key,
                ..
            } => {
                let ways = match direction {
                    ConnectionDirection::Outgoing => snapshot
                        .outgoing(fingerprint, pairing_key)
                        .map(|o| o.saved_ways.clone())
                        .unwrap_or_default(),
                    ConnectionDirection::Incoming => Vec::new(),
                };
                let interfaces = snapshot
                    .machine(fingerprint)
                    .map(|m| {
                        m.discovery_associations
                            .iter()
                            .map(|a| RevealedInterfaceDetail {
                                group_label: a.group_label.clone(),
                                interface_name: a.interface_name.clone(),
                                interface_index: Some(a.interface_index),
                                detail: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(Self {
                    selection: selection.clone(),
                    ways,
                    interfaces,
                })
            }
            MapSelection::DiscoveryGroup { group_id } => {
                let group = snapshot.discovery_group(group_id)?;
                let interfaces = if let Some(inf) = &group.inference {
                    inf.interfaces
                        .iter()
                        .map(|iface| {
                            let mut extra = vec![iface.interface_kind.label().to_owned()];
                            if let Some(desc) = &iface.interface_description
                                && !desc.eq_ignore_ascii_case(&iface.interface_name)
                                && !desc.eq_ignore_ascii_case(iface.interface_kind.label())
                            {
                                extra.push(desc.clone());
                            }
                            if let Some(wifi) = &iface.wifi_name {
                                extra.push(format!("Wi-Fi: {wifi}"));
                            }
                            RevealedInterfaceDetail {
                                group_label: group.display_label.clone(),
                                interface_name: if iface.interface_name.is_empty() {
                                    "unknown".to_owned()
                                } else {
                                    iface.interface_name.clone()
                                },
                                interface_index: Some(iface.interface_index),
                                detail: Some(extra.join(" · ")),
                            }
                        })
                        .collect()
                } else {
                    let mut extra = Vec::new();
                    if group.interface_kind != LocalDiscoveryInterfaceKind::Unknown {
                        extra.push(group.interface_kind.label().to_owned());
                    }
                    if let Some(desc) = &group.interface_description
                        && !desc.eq_ignore_ascii_case(&group.interface_name)
                        && !desc.eq_ignore_ascii_case(group.interface_kind.label())
                    {
                        extra.push(desc.clone());
                    }
                    if let Some(wifi) = &group.wifi_name {
                        extra.push(format!("Wi-Fi: {wifi}"));
                    }
                    vec![RevealedInterfaceDetail {
                        group_label: group.display_label.clone(),
                        interface_name: if group.interface_name.is_empty() {
                            "unknown".to_owned()
                        } else {
                            group.interface_name.clone()
                        },
                        interface_index: Some(group.interface_index),
                        detail: (!extra.is_empty()).then(|| extra.join(" · ")),
                    }]
                };
                Some(Self {
                    selection: selection.clone(),
                    ways: Vec::new(),
                    interfaces,
                })
            }
            _ => None,
        }
    }
}

/// Independent per-window state for a network map (in-place or detached window).
pub(crate) struct NetworkMapWindow {
    pub(crate) presentation: MapPresentation,
    pub(crate) selection: MapSelection,
    pub(crate) search: TextEdit,
    pub(crate) filter: MapFilter,
    pub(crate) inspector_open: bool,
    pub(crate) history: Vec<NavEntry>,
    pub(crate) history_index: usize,
    pub(crate) graph: NodeGraphState,
    pub(crate) manual_positions: HashMap<String, [f32; 2]>,
    pub(crate) viewport: [f32; 2],
    pub(crate) notice: Option<String>,
    pub(crate) group_rename: Option<GroupRenameDraft>,
    /// Receiving interface indices of the currently selected discovery group,
    /// used to follow selection cleanly across merge and split (`#1287`).
    pub(crate) selected_group_interfaces: Vec<u32>,
    /// Whether the currently selected discovery group was an inferred group
    /// (`#1287`), tracked as typed state instead of parsing group ID prefixes.
    pub(crate) selected_group_was_inferred: bool,
    /// Last live record observed for the currently selected connection so that
    /// if it closes while selected, we can show `Connection ended` with its
    /// preserved facts and link any replacement separately (`#1279`).
    pub(crate) last_selected_connection: Option<Box<LiveConnectionRecord>>,
    /// Retained ended-connection details while the reader keeps an ended
    /// connection selected (`#1279`).
    pub(crate) ended_connection: Option<Box<EndedConnectionRecord>>,
    /// Whether the "Recent changes" timeline section is expanded in the
    /// connection inspector (`#1253`, `#1281`).
    pub(crate) recent_changes_expanded: bool,
    /// Selected event sequence inside "Recent changes" to explain in detail
    /// while the graph stays live (`#1253`, `#1281`).
    pub(crate) selected_history_sequence: Option<u64>,
    /// Selected remote history event ID inside "Recent changes" for a reported
    /// relationship or connection (`#1299`).
    pub(crate) selected_remote_history_event_id: Option<String>,
    /// Whether expanded local performance details (traffic rates and estimated
    /// QUIC packet loss) are expanded in this window's connection inspector
    /// (`#1252`, `#1282`).
    pub(crate) performance_details_open: bool,
    /// Permitted addresses, technical hostnames, and interfaces materialized
    /// strictly on demand via **Show network details**, and immediately dropped
    /// on selection change, inspector close, map close, or window switch
    /// (`#1253`, `#1283`).
    pub(crate) revealed_details: Option<RevealedNetworkDetails>,
    /// Ephemeral on-demand reveal state for one inspected reported remote
    /// connection (`#1298`), dropped immediately on leaving inspection,
    /// replacement, withdrawal, staleness, or stream loss.
    pub(crate) remote_detail_state: Option<Box<RemoteConnectionDetailState>>,
    /// Transient UI confirmation after **Copy diagnostics** for the current
    /// inspection (`#1283`).
    pub(crate) copied_diagnostics: bool,
    /// Whether this window is currently visible (not hidden/minimised/occluded;
    /// updated via Rune's `on_visibility` for detached windows, `#1282`).
    pub(crate) visible: bool,
}

impl Default for NetworkMapWindow {
    fn default() -> Self {
        let initial = NavEntry {
            selection: MapSelection::ThisMachine,
            presentation: MapPresentation::Graph,
            viewport: None,
        };
        Self {
            presentation: MapPresentation::Graph,
            selection: MapSelection::ThisMachine,
            search: TextEdit::new(""),
            filter: MapFilter::All,
            inspector_open: true,
            history: vec![initial],
            history_index: 0,
            graph: NodeGraphState::new().with_allow_cycles(true),
            manual_positions: HashMap::new(),
            viewport: [880.0, 560.0],
            notice: None,
            group_rename: None,
            selected_group_interfaces: Vec::new(),
            selected_group_was_inferred: false,
            last_selected_connection: None,
            ended_connection: None,
            recent_changes_expanded: false,
            selected_history_sequence: None,
            selected_remote_history_event_id: None,
            performance_details_open: false,
            revealed_details: None,
            remote_detail_state: None,
            copied_diagnostics: false,
            visible: true,
        }
    }
}

impl NetworkMapWindow {
    pub(crate) fn new(snapshot: &NetworkMapSnapshot, initial_selection: MapSelection) -> Self {
        let mut view = Self {
            selection: initial_selection.clone(),
            history: vec![NavEntry {
                selection: initial_selection,
                presentation: MapPresentation::Graph,
                viewport: None,
            }],
            history_index: 0,
            ..Self::default()
        };
        view.reconcile(snapshot);
        view
    }

    pub(crate) fn clone_for_new_window(&self, snapshot: &NetworkMapSnapshot) -> Self {
        let mut view = Self::new(snapshot, self.selection.clone());
        view.presentation = self.presentation;
        view.history = vec![NavEntry {
            selection: view.selection.clone(),
            presentation: view.presentation,
            viewport: Some(self.graph.viewport_snapshot()),
        }];
        view.history_index = 0;
        view
    }

    pub(crate) fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    pub(crate) fn has_active_filters(&self) -> bool {
        self.filter != MapFilter::All || !self.search.text.trim().is_empty()
    }

    fn snapshot_current_viewport(&mut self) {
        if let Some(current) = self.history.get_mut(self.history_index) {
            current.viewport = Some(self.graph.viewport_snapshot());
        }
    }

    fn push_history(&mut self) {
        self.snapshot_current_viewport();
        let entry = NavEntry {
            selection: self.selection.clone(),
            presentation: self.presentation,
            viewport: Some(self.graph.viewport_snapshot()),
        };
        if self.history.get(self.history_index).is_some_and(|cur| {
            cur.selection == entry.selection && cur.presentation == entry.presentation
        }) {
            return;
        }
        self.history.truncate(self.history_index + 1);
        self.history.push(entry);
        self.history_index = self.history.len() - 1;
    }

    pub(crate) fn select(&mut self, selection: MapSelection, snapshot: &NetworkMapSnapshot) {
        if self.selection != selection {
            (
                self.selected_group_interfaces,
                self.selected_group_was_inferred,
            ) = match &selection {
                MapSelection::DiscoveryGroup { group_id } => snapshot
                    .discovery_group(group_id)
                    .map(|g| (g.interface_indices(), g.is_inferred()))
                    .unwrap_or_default(),
                _ => (Vec::new(), false),
            };
            self.ended_connection = None;
            self.recent_changes_expanded = false;
            self.selected_history_sequence = None;
            self.selected_remote_history_event_id = None;
            self.hide_and_release_network_details();
            self.copied_diagnostics = false;
            self.last_selected_connection = match &selection {
                MapSelection::Connection {
                    fingerprint,
                    direction,
                    pairing_key,
                    connection_id,
                } => snapshot
                    .connection(fingerprint, *direction, pairing_key, connection_id)
                    .cloned()
                    .map(Box::new),
                _ => None,
            };
            self.selection = selection;
            self.notice = None;
            if self
                .group_rename
                .as_ref()
                .is_some_and(|draft| self.selection.group_id() != Some(draft.group_id.as_str()))
            {
                self.group_rename = None;
            }
            self.push_history();
            self.rebuild_graph(snapshot);
        }
    }

    pub(crate) fn begin_group_rename(&mut self, group: &DiscoveryGroupNode) {
        self.group_rename = Some(GroupRenameDraft {
            group_id: group.id.clone(),
            input: TextEdit::new(&group.base_label),
        });
    }

    pub(crate) fn cancel_group_rename(&mut self) {
        self.group_rename = None;
    }

    pub(crate) fn toggle_recent_changes(&mut self) {
        self.recent_changes_expanded = !self.recent_changes_expanded;
        if !self.recent_changes_expanded {
            self.selected_history_sequence = None;
            self.selected_remote_history_event_id = None;
        }
    }

    /// Selects or toggles one event in the inspected connection's "Recent
    /// changes" timeline without altering map selection or pausing the live
    /// graph (`#1253`, `#1281`).
    pub(crate) fn select_history_event(&mut self, sequence: u64) {
        self.recent_changes_expanded = true;
        self.selected_remote_history_event_id = None;
        if self.selected_history_sequence == Some(sequence) {
            self.selected_history_sequence = None;
        } else {
            self.selected_history_sequence = Some(sequence);
        }
    }

    /// Selects or toggles one remote history event inside a reported
    /// relationship or connection's "Recent changes" timeline (`#1299`).
    pub(crate) fn select_remote_history_event(&mut self, event_id: String) {
        self.recent_changes_expanded = true;
        self.selected_history_sequence = None;
        if self.selected_remote_history_event_id.as_deref() == Some(event_id.as_str()) {
            self.selected_remote_history_event_id = None;
        } else {
            self.selected_remote_history_event_id = Some(event_id);
        }
    }

    pub(crate) fn network_details_revealed(&self) -> bool {
        self.revealed_details.is_some()
            || matches!(
                self.remote_detail_state.as_deref(),
                Some(
                    RemoteConnectionDetailState::Loading { .. }
                        | RemoteConnectionDetailState::Revealed { .. }
                )
            )
    }

    pub(crate) fn revealed_remote_detail(
        &self,
    ) -> Option<&shaman_protocol::DisclosedConnectionDetail> {
        match self.remote_detail_state.as_deref() {
            Some(RemoteConnectionDetailState::Revealed { selection, detail })
                if *selection == self.selection =>
            {
                Some(detail.as_ref())
            }
            _ => None,
        }
    }

    pub(crate) fn reveal_network_details(&mut self, snapshot: &NetworkMapSnapshot) {
        self.revealed_details = RevealedNetworkDetails::for_selection(&self.selection, snapshot);
    }

    pub(crate) fn hide_and_release_network_details(&mut self) {
        self.revealed_details = None;
        self.remote_detail_state = None;
    }

    pub(crate) fn toggle_network_details(&mut self, snapshot: &NetworkMapSnapshot) {
        if self.revealed_details.is_some() {
            self.hide_and_release_network_details();
        } else {
            self.reveal_network_details(snapshot);
        }
    }

    pub(crate) fn set_inspector_open(&mut self, open: bool) {
        self.inspector_open = open;
        if !open {
            self.hide_and_release_network_details();
            self.copied_diagnostics = false;
        }
    }

    pub(crate) fn set_presentation(
        &mut self,
        presentation: MapPresentation,
        snapshot: &NetworkMapSnapshot,
    ) {
        if self.presentation != presentation {
            self.presentation = presentation;
            self.push_history();
            self.rebuild_graph(snapshot);
        }
    }

    pub(crate) fn go_back(&mut self, snapshot: &NetworkMapSnapshot, tx: &mut Tx) -> bool {
        if !self.can_go_back() {
            return false;
        }
        self.snapshot_current_viewport();
        self.history_index -= 1;
        let entry = self.history[self.history_index].clone();
        self.selection = entry.selection;
        self.presentation = entry.presentation;
        self.notice = None;
        self.hide_and_release_network_details();
        self.copied_diagnostics = false;
        self.reconcile(snapshot);
        if let Some(vp) = entry.viewport {
            self.graph.measure_viewport(self.viewport, 28.0, 0.25, 3.0);
            self.graph.restore_viewport(vp, tx);
        }
        true
    }

    pub(crate) fn go_forward(&mut self, snapshot: &NetworkMapSnapshot, tx: &mut Tx) -> bool {
        if !self.can_go_forward() {
            return false;
        }
        self.snapshot_current_viewport();
        self.history_index += 1;
        let entry = self.history[self.history_index].clone();
        self.selection = entry.selection;
        self.presentation = entry.presentation;
        self.notice = None;
        self.hide_and_release_network_details();
        self.copied_diagnostics = false;
        self.reconcile(snapshot);
        if let Some(vp) = entry.viewport {
            self.graph.measure_viewport(self.viewport, 28.0, 0.25, 3.0);
            self.graph.restore_viewport(vp, tx);
        }
        true
    }

    pub(crate) fn set_filter(&mut self, filter: MapFilter, snapshot: &NetworkMapSnapshot) {
        if self.filter != filter {
            self.filter = filter;
            self.rebuild_graph(snapshot);
        }
    }

    pub(crate) fn clear_filters(&mut self, snapshot: &NetworkMapSnapshot) {
        self.filter = MapFilter::All;
        self.search = TextEdit::new("");
        self.rebuild_graph(snapshot);
    }

    pub(crate) fn record_node_position(&mut self, node_id: &str, pos: [f32; 2]) {
        if node_id != THIS_MACHINE_NODE_ID {
            self.manual_positions.insert(node_id.to_owned(), pos);
        }
    }

    pub(crate) fn reset_layout(&mut self, snapshot: &NetworkMapSnapshot, tx: &mut Tx) {
        self.manual_positions.clear();
        self.rebuild_graph(snapshot);
        self.fit_all(tx);
    }

    pub(crate) fn fit_all(&mut self, tx: &mut Tx) {
        self.graph.measure_viewport(self.viewport, 28.0, 0.25, 3.0);
        self.graph.fit_graph(tx);
    }

    pub(crate) fn centre_on_this_machine(&mut self, snapshot: &NetworkMapSnapshot, tx: &mut Tx) {
        self.select(MapSelection::ThisMachine, snapshot);
        self.focus_selection(snapshot, tx);
    }

    pub(crate) fn focus_selection(&mut self, snapshot: &NetworkMapSnapshot, tx: &mut Tx) {
        self.graph.measure_viewport(self.viewport, 28.0, 0.25, 3.0);
        if let Some(bounds) = self.selection_world_bounds(snapshot) {
            self.graph.camera_mut().fit_rect(bounds, tx);
        } else {
            self.graph.fit_graph(tx);
        }
        self.snapshot_current_viewport();
    }

    fn selection_world_bounds(&self, snapshot: &NetworkMapSnapshot) -> Option<[f32; 4]> {
        let pad = 64.0;
        let node_rect = |id: &str| -> Option<[f32; 4]> {
            let pos = self.graph.world_position(&GraphNodeId::from(id))?;
            Some([
                pos[0] - pad,
                pos[1] - pad,
                NODE_WIDTH + pad * 2.0,
                NODE_HEIGHT + pad * 2.0,
            ])
        };
        match &self.selection {
            MapSelection::ThisMachine => node_rect(THIS_MACHINE_NODE_ID),
            MapSelection::Machine { fingerprint, .. }
            | MapSelection::DiscoveredMachine { fingerprint } => node_rect(fingerprint),
            MapSelection::ReportedRelationship {
                reporter_fingerprint,
                peer_fingerprint,
                ..
            }
            | MapSelection::ReportedConnection {
                reporter_fingerprint,
                peer_fingerprint,
                ..
            } => {
                let peer_node = if snapshot.this_machine.fingerprint.as_deref()
                    == Some(peer_fingerprint.as_str())
                {
                    THIS_MACHINE_NODE_ID
                } else {
                    peer_fingerprint.as_str()
                };
                match (node_rect(reporter_fingerprint), node_rect(peer_node)) {
                    (Some(a), Some(b)) => {
                        let min_x = a[0].min(b[0]);
                        let min_y = a[1].min(b[1]);
                        let max_x = (a[0] + a[2]).max(b[0] + b[2]);
                        let max_y = (a[1] + a[3]).max(b[1] + b[3]);
                        Some([min_x, min_y, max_x - min_x, max_y - min_y])
                    }
                    (Some(r), None) | (None, Some(r)) => Some(r),
                    (None, None) => None,
                }
            }
            MapSelection::Outgoing { fingerprint, .. }
            | MapSelection::Incoming { fingerprint, .. }
            | MapSelection::Connection { fingerprint, .. } => {
                let a = node_rect(THIS_MACHINE_NODE_ID)?;
                let b = node_rect(fingerprint)?;
                let min_x = a[0].min(b[0]);
                let min_y = a[1].min(b[1]);
                let max_x = (a[0] + a[2]).max(b[0] + b[2]);
                let max_y = (a[1] + a[3]).max(b[1] + b[3]);
                Some([min_x, min_y, max_x - min_x, max_y - min_y])
            }
            MapSelection::DiscoveryGroup { group_id } => {
                let group = snapshot.discovery_group(group_id)?;
                let mut bounds = node_rect(THIS_MACHINE_NODE_ID)?;
                for member in &group.members {
                    if let Some(r) = node_rect(&member.fingerprint) {
                        let min_x = bounds[0].min(r[0]);
                        let min_y = bounds[1].min(r[1]);
                        let max_x = (bounds[0] + bounds[2]).max(r[0] + r[2]);
                        let max_y = (bounds[1] + bounds[3]).max(r[1] + r[3]);
                        bounds = [min_x, min_y, max_x - min_x, max_y - min_y];
                    }
                }
                Some(bounds)
            }
        }
    }

    /// Reconciles selection, aliases, removals, and node graph geometry against `snapshot`.
    pub(crate) fn reconcile(&mut self, snapshot: &NetworkMapSnapshot) {
        // Drop manual positions for identities that no longer exist (keep relay waypoint if placed).
        self.manual_positions.retain(|id, _| {
            id == RELAY_NODE_ID
                || snapshot.machine(id).is_some()
                || snapshot.discovered_machine(id).is_some()
        });

        // Immediately purge withdrawn/unavailable remote observations from
        // Back/Forward navigation history so removed remote identities or
        // relationships can never be revisited (`#1295`).
        self.prune_withdrawn_remote_history(snapshot);

        match self.selection.clone() {
            MapSelection::ThisMachine => {}
            MapSelection::Machine { fingerprint, alias } => {
                if let Some(machine) = snapshot.machine(&fingerprint) {
                    if let Some(selected_alias) = alias
                        && !machine.aliases.iter().any(|a| a.name == selected_alias)
                    {
                        // The alias was renamed under the same full fingerprint: follow the
                        // surviving identity and update the selected alias.
                        let next_alias = machine
                            .outgoing
                            .first()
                            .map(|p| p.alias.clone())
                            .or_else(|| Some(machine.primary_name.clone()));
                        self.selection = MapSelection::Machine {
                            fingerprint,
                            alias: next_alias,
                        };
                    }
                } else {
                    self.selection = MapSelection::ThisMachine;
                    self.notice = Some("Selected machine was removed from pairings.".to_owned());
                }
            }
            MapSelection::Outgoing { fingerprint, alias } => {
                if let Some(machine) = snapshot.machine(&fingerprint) {
                    if !machine.outgoing.iter().any(|p| p.alias == alias) {
                        if machine.outgoing.len() == 1 {
                            // Same full fingerprint, single outgoing pairing renamed in place.
                            self.selection = MapSelection::Outgoing {
                                fingerprint,
                                alias: machine.outgoing[0].alias.clone(),
                            };
                        } else {
                            // Outgoing pairing removed while the identity still has incoming
                            // pairing(s) or multiple remaining aliases.
                            self.selection = MapSelection::Machine {
                                fingerprint,
                                alias: None,
                            };
                            self.notice = Some(format!("Outgoing pairing '{alias}' was removed."));
                        }
                    }
                } else {
                    self.selection = MapSelection::ThisMachine;
                    self.notice = Some(format!("Pairing '{alias}' was removed."));
                }
            }
            MapSelection::Incoming {
                fingerprint,
                peer_id,
            } => {
                if let Some(machine) = snapshot.machine(&fingerprint) {
                    if !machine.incoming.iter().any(|p| p.peer_id == peer_id) {
                        self.selection = MapSelection::Machine {
                            fingerprint,
                            alias: None,
                        };
                        self.notice = Some("Incoming pairing was removed.".to_owned());
                    }
                } else {
                    self.selection = MapSelection::ThisMachine;
                    self.notice = Some("Incoming pairing was removed.".to_owned());
                }
            }
            MapSelection::DiscoveryGroup { group_id } => {
                if let Some(current) = snapshot.discovery_group(&group_id) {
                    self.selected_group_interfaces = current.interface_indices();
                    self.selected_group_was_inferred = current.is_inferred();
                } else {
                    let was_inferred = self.selected_group_was_inferred;
                    let overlapping: Vec<&DiscoveryGroupNode> = snapshot
                        .discovery_groups
                        .iter()
                        .filter(|g| {
                            g.interface_indices()
                                .iter()
                                .any(|idx| self.selected_group_interfaces.contains(idx))
                        })
                        .collect();

                    if was_inferred && !overlapping.is_empty() {
                        let survivor = overlapping[0];
                        self.selection = MapSelection::DiscoveryGroup {
                            group_id: survivor.id.clone(),
                        };
                        self.selected_group_interfaces = survivor.interface_indices();
                        self.selected_group_was_inferred = survivor.is_inferred();
                        self.group_rename = None;
                        self.notice = Some(if overlapping.len() > 1 {
                            "Inferred group split into separate per-interface groups because corroborating evidence changed or expired.".to_owned()
                        } else {
                            "Inferred group split after an interface changed; showing surviving interface group.".to_owned()
                        });
                    } else if !was_inferred
                        && let Some(merged) = overlapping.iter().find(|g| g.is_inferred())
                    {
                        self.selection = MapSelection::DiscoveryGroup {
                            group_id: merged.id.clone(),
                        };
                        self.selected_group_interfaces = merged.interface_indices();
                        self.selected_group_was_inferred = merged.is_inferred();
                        self.group_rename = None;
                        self.notice = Some(
                            "Interfaces were combined into an inferred local discovery group."
                                .to_owned(),
                        );
                    } else {
                        self.selection = MapSelection::ThisMachine;
                        self.selected_group_interfaces.clear();
                        self.selected_group_was_inferred = false;
                        self.group_rename = None;
                        self.notice = Some(
                            if snapshot.discovery_standing
                                == LocalDiscoveryStanding::DeniedOrDisabled
                            {
                                "Local discovery was turned off or permission was denied."
                                    .to_owned()
                            } else {
                                "Selected local discovery group is no longer current.".to_owned()
                            },
                        );
                    }
                }
            }
            MapSelection::Connection {
                fingerprint,
                direction,
                pairing_key,
                connection_id,
            } => {
                if let Some(live) =
                    snapshot.connection(&fingerprint, direction, &pairing_key, &connection_id)
                {
                    self.last_selected_connection = Some(Box::new(live.clone()));
                    self.ended_connection = None;
                } else {
                    let pairing_exists = match direction {
                        ConnectionDirection::Outgoing => {
                            snapshot.outgoing(&fingerprint, &pairing_key).is_some()
                        }
                        ConnectionDirection::Incoming => {
                            snapshot.incoming(&fingerprint, &pairing_key).is_some()
                        }
                    };
                    if pairing_exists {
                        let already_ended = self
                            .ended_connection
                            .as_ref()
                            .is_some_and(|e| e.record.connection_id == connection_id);
                        if !already_ended
                            && let Some(prev) = self
                                .last_selected_connection
                                .as_deref()
                                .filter(|r| r.connection_id == connection_id)
                                .cloned()
                        {
                            self.ended_connection = Some(Box::new(EndedConnectionRecord {
                                fingerprint: fingerprint.clone(),
                                direction,
                                pairing_key: pairing_key.clone(),
                                record: prev,
                            }));
                            // Expand recent changes automatically on confirmed closure when
                            // permitted history exists so the reader sees why it ended (#1253).
                            if !snapshot
                                .connection_history(
                                    &fingerprint,
                                    direction,
                                    &pairing_key,
                                    &connection_id,
                                )
                                .is_empty()
                            {
                                self.recent_changes_expanded = true;
                            }
                            self.notice = Some("Connection ended.".to_owned());
                        }
                        if self
                            .ended_connection
                            .as_ref()
                            .is_some_and(|e| e.record.connection_id == connection_id)
                        {
                            // Keep the ended connection selected so the reader can see
                            // `Connection ended` and any separate replacement link.
                        } else {
                            self.selection = match direction {
                                ConnectionDirection::Outgoing => MapSelection::Outgoing {
                                    fingerprint,
                                    alias: pairing_key,
                                },
                                ConnectionDirection::Incoming => MapSelection::Incoming {
                                    fingerprint,
                                    peer_id: pairing_key,
                                },
                            };
                            self.last_selected_connection = None;
                            self.notice = Some("Connection ended.".to_owned());
                        }
                    } else {
                        self.ended_connection = None;
                        self.last_selected_connection = None;
                        if snapshot.machine(&fingerprint).is_some() {
                            self.selection = MapSelection::Machine {
                                fingerprint,
                                alias: None,
                            };
                        } else {
                            self.selection = MapSelection::ThisMachine;
                        }
                        self.notice = Some("Connection ended.".to_owned());
                    }
                }
            }
            MapSelection::DiscoveredMachine { fingerprint } => {
                if snapshot.discovered_machine(&fingerprint).is_none() {
                    if let Some(local) = snapshot.machine(&fingerprint) {
                        self.selection = MapSelection::Machine {
                            fingerprint,
                            alias: Some(local.primary_name.clone()),
                        };
                    } else {
                        self.selection = MapSelection::ThisMachine;
                        self.notice =
                            Some("Selected discovered machine is no longer available.".to_owned());
                    }
                }
            }
            MapSelection::ReportedRelationship {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
            } => {
                if snapshot
                    .reported_relationship(&reporter_fingerprint, direction, &peer_fingerprint)
                    .is_none()
                {
                    self.selection = MapSelection::ThisMachine;
                    self.notice =
                        Some("Selected remote relationship is no longer available.".to_owned());
                }
            }
            MapSelection::ReportedConnection {
                reporter_fingerprint,
                direction,
                peer_fingerprint,
                connection_id,
            } => {
                if snapshot
                    .reported_connection(
                        &reporter_fingerprint,
                        direction,
                        &peer_fingerprint,
                        &connection_id,
                    )
                    .is_none()
                {
                    if let Some(rel) = snapshot.reported_relationship(
                        &reporter_fingerprint,
                        direction,
                        &peer_fingerprint,
                    ) {
                        self.selection = MapSelection::ReportedRelationship {
                            reporter_fingerprint,
                            direction,
                            peer_fingerprint,
                        };
                        self.notice = Some(if rel.stale {
                            "Live connection claim withdrawn while report is stale.".to_owned()
                        } else {
                            "Selected remote connection ended; showing the reported relationship."
                                .to_owned()
                        });
                    } else {
                        self.selection = MapSelection::ThisMachine;
                        self.notice =
                            Some("Selected remote connection is no longer available.".to_owned());
                    }
                }
            }
        }

        if let Some(selected_seq) = self.selected_history_sequence {
            let still_present = match &self.selection {
                MapSelection::Connection {
                    fingerprint,
                    direction,
                    pairing_key,
                    connection_id,
                } => snapshot
                    .connection_history(fingerprint, *direction, pairing_key, connection_id)
                    .iter()
                    .any(|e| e.sequence == selected_seq),
                _ => false,
            };
            if !still_present {
                self.selected_history_sequence = None;
            }
        }

        if let Some(selected_event_id) = self.selected_remote_history_event_id.as_deref() {
            let still_present = match &self.selection {
                MapSelection::ReportedRelationship {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                } => snapshot
                    .reported_relationship(reporter_fingerprint, *direction, peer_fingerprint)
                    .is_some_and(|rel| {
                        rel.recent_changes
                            .iter()
                            .any(|e| e.event_id == selected_event_id)
                    }),
                MapSelection::ReportedConnection {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                    connection_id,
                } => snapshot
                    .reported_relationship(reporter_fingerprint, *direction, peer_fingerprint)
                    .is_some_and(|rel| {
                        rel.connection_history(connection_id)
                            .iter()
                            .any(|e| e.event_id == selected_event_id)
                    }),
                _ => false,
            };
            if !still_present {
                self.selected_remote_history_event_id = None;
            }
        }

        if let Some(draft) = &self.group_rename
            && snapshot.discovery_group(&draft.group_id).is_none()
        {
            self.group_rename = None;
        }

        if let Some(details) = &self.revealed_details {
            if !self.inspector_open || details.selection != self.selection {
                self.revealed_details = None;
            } else {
                self.revealed_details =
                    RevealedNetworkDetails::for_selection(&self.selection, snapshot);
            }
        }

        let remote_still_valid = match self.remote_detail_state.as_deref() {
            None | Some(RemoteConnectionDetailState::Hidden) => true,
            Some(RemoteConnectionDetailState::Revealed { selection, detail }) => {
                if !self.inspector_open || *selection != self.selection {
                    false
                } else if let MapSelection::ReportedConnection {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                    connection_id,
                } = selection
                {
                    snapshot
                        .reported_connection(
                            reporter_fingerprint,
                            *direction,
                            peer_fingerprint,
                            connection_id,
                        )
                        .is_some_and(|(rel, conn)| {
                            !rel.stale && revealed_detail_matches_connection(detail, conn)
                        })
                } else {
                    false
                }
            }
            Some(
                RemoteConnectionDetailState::Loading { selection, .. }
                | RemoteConnectionDetailState::Unavailable { selection, .. },
            ) => {
                if !self.inspector_open || *selection != self.selection {
                    false
                } else if let MapSelection::ReportedConnection {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                    connection_id,
                } = selection
                {
                    snapshot
                        .reported_connection(
                            reporter_fingerprint,
                            *direction,
                            peer_fingerprint,
                            connection_id,
                        )
                        .is_some_and(|(rel, _)| !rel.stale)
                } else {
                    false
                }
            }
        };
        if !remote_still_valid {
            self.remote_detail_state = None;
        }

        self.rebuild_graph(snapshot);
    }

    fn prune_withdrawn_remote_history(&mut self, snapshot: &NetworkMapSnapshot) {
        let mut new_history = Vec::with_capacity(self.history.len());
        let mut new_index = 0usize;
        for (idx, entry) in self.history.iter().enumerate() {
            let keep = match &entry.selection {
                MapSelection::DiscoveredMachine { fingerprint } => {
                    snapshot.discovered_machine(fingerprint).is_some()
                }
                MapSelection::ReportedRelationship {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                } => snapshot
                    .reported_relationship(reporter_fingerprint, *direction, peer_fingerprint)
                    .is_some(),
                MapSelection::ReportedConnection {
                    reporter_fingerprint,
                    direction,
                    peer_fingerprint,
                    connection_id,
                } => snapshot
                    .reported_connection(
                        reporter_fingerprint,
                        *direction,
                        peer_fingerprint,
                        connection_id,
                    )
                    .is_some(),
                _ => true,
            };
            if keep {
                if idx <= self.history_index {
                    new_index = new_history.len();
                }
                new_history.push(entry.clone());
            }
        }
        if new_history.is_empty() {
            new_history.push(NavEntry {
                selection: MapSelection::ThisMachine,
                presentation: self.presentation,
                viewport: None,
            });
            new_index = 0;
        }
        self.history = new_history;
        self.history_index = new_index.min(self.history.len().saturating_sub(1));
    }

    /// Rebuilds the Rune Kit `NodeGraphState` from `snapshot`, preserving camera and manual node
    /// placement.
    pub(crate) fn rebuild_graph(&mut self, snapshot: &NetworkMapSnapshot) {
        let mut graph = NodeGraphState::new().with_allow_cycles(true);

        let centre_subtitle = match snapshot.evidence {
            EvidenceStanding::Complete => {
                if snapshot.machines.is_empty() {
                    "No pairings".to_owned()
                } else if snapshot.machines.len() == 1 {
                    "1 paired identity".to_owned()
                } else {
                    format!("{} paired identities", snapshot.machines.len())
                }
            }
            EvidenceStanding::Partial { .. } | EvidenceStanding::Unavailable => {
                "Evidence unavailable".to_owned()
            }
        };

        let mut centre_node = GraphNode::new(
            THIS_MACHINE_NODE_ID,
            "This machine",
            [-NODE_WIDTH / 2.0, -NODE_HEIGHT / 2.0],
        )
        .size(NODE_WIDTH, NODE_HEIGHT)
        .subtitle(centre_subtitle);

        let visible: Vec<&MachineNode> = snapshot
            .machines
            .iter()
            .filter(|m| m.matches_query(&self.search.text) && m.matches_filter(self.filter))
            .collect();

        let count = visible.len().max(1);
        let mut machine_nodes = Vec::with_capacity(visible.len());

        let any_relay_edge = visible.iter().any(|m| {
            m.outgoing.iter().any(|o| {
                o.connections.iter().any(|c| {
                    c.primary.as_ref().is_some_and(|p| p.kind.is_relay())
                        || c.backups.iter().any(|b| b.kind.is_relay())
                })
            }) || m.incoming.iter().any(|i| {
                i.connections.iter().any(|c| {
                    c.primary.as_ref().is_some_and(|p| p.kind.is_relay())
                        || c.backups.iter().any(|b| b.kind.is_relay())
                })
            })
        });

        let mut relay_node = any_relay_edge.then(|| {
            let default_relay_pos = [-NODE_WIDTH / 2.0, -RING_RADIUS_Y * 0.65 - NODE_HEIGHT / 2.0];
            let relay_pos = self
                .manual_positions
                .get(RELAY_NODE_ID)
                .copied()
                .unwrap_or(default_relay_pos);
            GraphNode::new(RELAY_NODE_ID, "Shaman relay", relay_pos)
                .size(NODE_WIDTH, NODE_HEIGHT)
                .subtitle("Relay · legs labelled by connection")
        });
        let mut relay_lane = 0usize;

        for (index, machine) in visible.iter().enumerate() {
            let angle = (index as f32 / count as f32) * TAU - std::f32::consts::FRAC_PI_2;
            let default_pos = [
                angle.cos() * RING_RADIUS_X - NODE_WIDTH / 2.0,
                angle.sin() * RING_RADIUS_Y - NODE_HEIGHT / 2.0,
            ];
            let pos = self
                .manual_positions
                .get(&machine.fingerprint)
                .copied()
                .unwrap_or(default_pos);

            let mut node = GraphNode::new(machine.fingerprint.clone(), &machine.primary_name, pos)
                .size(NODE_WIDTH, NODE_HEIGHT)
                .subtitle(machine.subtitle());

            let (centre_side, peer_side) = sides_for_vector(pos[0], pos[1]);
            let total_edges: usize = machine
                .outgoing
                .iter()
                .map(|o| {
                    if o.connections.is_empty() {
                        1
                    } else {
                        o.connections
                            .iter()
                            .map(|c| 1 + c.backups.len())
                            .sum::<usize>()
                    }
                })
                .sum::<usize>()
                + machine
                    .incoming
                    .iter()
                    .map(|i| {
                        if i.connections.is_empty() {
                            1
                        } else {
                            i.connections
                                .iter()
                                .map(|c| 1 + c.backups.len())
                                .sum::<usize>()
                        }
                    })
                    .sum::<usize>();
            let mut lane = 0usize;

            for out in &machine.outgoing {
                if out.connections.is_empty() {
                    let offset = lane_offset(lane, total_edges);
                    lane += 1;
                    let tone = if out.access.is_paused() && !out.connectivity.is_active() {
                        PortTone::Warning
                    } else {
                        out.connectivity.tone()
                    };
                    let mut label = out.edge_label();
                    if let Some(backup_kind) = out.aggregate_backup {
                        label.push_str(&format!(
                            " · Backup: {} (ownership unknown)",
                            backup_kind.label()
                        ));
                    }
                    add_graph_edge(
                        &mut graph,
                        &mut centre_node,
                        &mut node,
                        out.edge_id(),
                        (centre_side, offset),
                        (peer_side, offset),
                        tone,
                        EdgeStyle::Straight,
                        label,
                    );
                } else {
                    for conn in &out.connections {
                        let offset = lane_offset(lane, total_edges);
                        lane += 1;
                        let tone = connection_tone(conn, out.access.is_paused());
                        if let Some(primary) = &conn.primary
                            && primary.kind.is_relay()
                            && let Some(relay) = relay_node.as_mut()
                        {
                            let r_off = lane_offset(relay_lane, (relay_lane + 2).max(2));
                            relay_lane += 1;
                            let (local_lbl, far_lbl) = relay_edge_leg_labels(
                                conn,
                                primary.kind,
                                primary.relay_leg_labels(&conn.connection_id),
                                false,
                                out.access.is_paused(),
                            );
                            add_graph_edge(
                                &mut graph,
                                &mut centre_node,
                                relay,
                                format!(
                                    "conn-leg:local:out:{}:{}:{}",
                                    out.fingerprint, out.alias, conn.connection_id
                                ),
                                (centre_side, offset),
                                (PortSide::Bottom, r_off),
                                tone,
                                EdgeStyle::Straight,
                                local_lbl,
                            );
                            add_graph_edge(
                                &mut graph,
                                relay,
                                &mut node,
                                format!(
                                    "conn-leg:far:out:{}:{}:{}",
                                    out.fingerprint, out.alias, conn.connection_id
                                ),
                                (PortSide::Right, r_off),
                                (peer_side, offset),
                                tone,
                                EdgeStyle::Straight,
                                far_lbl,
                            );
                        } else {
                            let mut label = connection_edge_label(conn, out.access.is_paused());
                            let mut edge_tone = tone;
                            if let Some(ReconciledConnection::Matched {
                                primary_account,
                                secondary_account,
                                ..
                            }) = snapshot.reconciled_match_for_local_connection(
                                ConnectionDirection::Outgoing,
                                &out.fingerprint,
                                &conn.connection_id,
                            ) && snapshot
                                .reconciled_match_for_local_connection(
                                    ConnectionDirection::Outgoing,
                                    &out.fingerprint,
                                    &conn.connection_id,
                                )
                                .is_some_and(ReconciledConnection::reports_differ)
                            {
                                label.push_str(&format!(
                                    " · {}",
                                    reports_differ_summary(primary_account, secondary_account)
                                ));
                                edge_tone = PortTone::Warning;
                            }
                            add_graph_edge(
                                &mut graph,
                                &mut centre_node,
                                &mut node,
                                format!(
                                    "conn:out:{}:{}:{}",
                                    out.fingerprint, out.alias, conn.connection_id
                                ),
                                (centre_side, offset),
                                (peer_side, offset),
                                edge_tone,
                                EdgeStyle::Straight,
                                label,
                            );
                        }

                        for backup in conn.ready_backups() {
                            let b_offset = lane_offset(lane, total_edges);
                            lane += 1;
                            let b_tone = PortTone::Info;
                            if backup.kind.is_relay()
                                && let Some(relay) = relay_node.as_mut()
                            {
                                let r_off = lane_offset(relay_lane, (relay_lane + 2).max(2));
                                relay_lane += 1;
                                let (local_lbl, far_lbl) = relay_edge_leg_labels(
                                    conn,
                                    backup.kind,
                                    backup.relay_leg_labels(&conn.connection_id),
                                    true,
                                    false,
                                );
                                add_graph_edge(
                                    &mut graph,
                                    &mut centre_node,
                                    relay,
                                    format!(
                                        "backup-leg:local:out:{}:{}:{}:{}",
                                        out.fingerprint,
                                        out.alias,
                                        conn.connection_id,
                                        backup.path_id
                                    ),
                                    (centre_side, b_offset),
                                    (PortSide::Bottom, r_off),
                                    b_tone,
                                    EdgeStyle::Bezier,
                                    local_lbl,
                                );
                                add_graph_edge(
                                    &mut graph,
                                    relay,
                                    &mut node,
                                    format!(
                                        "backup-leg:far:out:{}:{}:{}:{}",
                                        out.fingerprint,
                                        out.alias,
                                        conn.connection_id,
                                        backup.path_id
                                    ),
                                    (PortSide::Right, r_off),
                                    (peer_side, b_offset),
                                    b_tone,
                                    EdgeStyle::Bezier,
                                    far_lbl,
                                );
                            } else {
                                add_graph_edge(
                                    &mut graph,
                                    &mut centre_node,
                                    &mut node,
                                    format!(
                                        "backup:out:{}:{}:{}:{}",
                                        out.fingerprint,
                                        out.alias,
                                        conn.connection_id,
                                        backup.path_id
                                    ),
                                    (centre_side, b_offset),
                                    (peer_side, b_offset),
                                    b_tone,
                                    EdgeStyle::Bezier,
                                    format!(
                                        "{} Backup ready · {} · {}",
                                        conn.direction.arrow(),
                                        backup.label(),
                                        conn.connection_id
                                    ),
                                );
                            }
                        }
                    }
                }
            }

            for inc in &machine.incoming {
                if inc.connections.is_empty() {
                    let offset = lane_offset(lane, total_edges);
                    lane += 1;
                    let tone = if inc.access.is_paused() && !inc.connectivity.is_active() {
                        PortTone::Warning
                    } else {
                        inc.connectivity.tone()
                    };
                    add_graph_edge(
                        &mut graph,
                        &mut node,
                        &mut centre_node,
                        inc.edge_id(),
                        (peer_side, offset),
                        (centre_side, offset),
                        tone,
                        EdgeStyle::Straight,
                        inc.edge_label(),
                    );
                } else {
                    for conn in &inc.connections {
                        let offset = lane_offset(lane, total_edges);
                        lane += 1;
                        let tone = connection_tone(conn, inc.access.is_paused());
                        if let Some(primary) = &conn.primary
                            && primary.kind.is_relay()
                            && let Some(relay) = relay_node.as_mut()
                        {
                            let r_off = lane_offset(relay_lane, (relay_lane + 2).max(2));
                            relay_lane += 1;
                            let (local_lbl, far_lbl) = relay_edge_leg_labels(
                                conn,
                                primary.kind,
                                primary.relay_leg_labels(&conn.connection_id),
                                false,
                                inc.access.is_paused(),
                            );
                            add_graph_edge(
                                &mut graph,
                                &mut node,
                                relay,
                                format!(
                                    "conn-leg:far:in:{}:{}:{}",
                                    inc.fingerprint, inc.peer_id, conn.connection_id
                                ),
                                (peer_side, offset),
                                (PortSide::Right, r_off),
                                tone,
                                EdgeStyle::Straight,
                                far_lbl,
                            );
                            add_graph_edge(
                                &mut graph,
                                relay,
                                &mut centre_node,
                                format!(
                                    "conn-leg:local:in:{}:{}:{}",
                                    inc.fingerprint, inc.peer_id, conn.connection_id
                                ),
                                (PortSide::Bottom, r_off),
                                (centre_side, offset),
                                tone,
                                EdgeStyle::Straight,
                                local_lbl,
                            );
                        } else {
                            let mut inc_label = connection_edge_label(conn, inc.access.is_paused());
                            let mut inc_tone = tone;
                            if let Some(matched) = snapshot.reconciled_match_for_local_connection(
                                ConnectionDirection::Incoming,
                                &inc.fingerprint,
                                &conn.connection_id,
                            ) && matched.reports_differ()
                                && let Some(secondary) = matched.secondary_account()
                            {
                                inc_label.push_str(&format!(
                                    " · {}",
                                    reports_differ_summary(matched.primary_account(), secondary)
                                ));
                                inc_tone = PortTone::Warning;
                            }
                            add_graph_edge(
                                &mut graph,
                                &mut node,
                                &mut centre_node,
                                format!(
                                    "conn:in:{}:{}:{}",
                                    inc.fingerprint, inc.peer_id, conn.connection_id
                                ),
                                (peer_side, offset),
                                (centre_side, offset),
                                inc_tone,
                                EdgeStyle::Straight,
                                inc_label,
                            );
                        }

                        for backup in conn.ready_backups() {
                            let b_offset = lane_offset(lane, total_edges);
                            lane += 1;
                            let b_tone = PortTone::Info;
                            if backup.kind.is_relay()
                                && let Some(relay) = relay_node.as_mut()
                            {
                                let r_off = lane_offset(relay_lane, (relay_lane + 2).max(2));
                                relay_lane += 1;
                                let (local_lbl, far_lbl) = relay_edge_leg_labels(
                                    conn,
                                    backup.kind,
                                    backup.relay_leg_labels(&conn.connection_id),
                                    true,
                                    false,
                                );
                                add_graph_edge(
                                    &mut graph,
                                    &mut node,
                                    relay,
                                    format!(
                                        "backup-leg:far:in:{}:{}:{}:{}",
                                        inc.fingerprint,
                                        inc.peer_id,
                                        conn.connection_id,
                                        backup.path_id
                                    ),
                                    (peer_side, b_offset),
                                    (PortSide::Right, r_off),
                                    b_tone,
                                    EdgeStyle::Bezier,
                                    far_lbl,
                                );
                                add_graph_edge(
                                    &mut graph,
                                    relay,
                                    &mut centre_node,
                                    format!(
                                        "backup-leg:local:in:{}:{}:{}:{}",
                                        inc.fingerprint,
                                        inc.peer_id,
                                        conn.connection_id,
                                        backup.path_id
                                    ),
                                    (PortSide::Bottom, r_off),
                                    (centre_side, b_offset),
                                    b_tone,
                                    EdgeStyle::Bezier,
                                    local_lbl,
                                );
                            } else {
                                add_graph_edge(
                                    &mut graph,
                                    &mut node,
                                    &mut centre_node,
                                    format!(
                                        "backup:in:{}:{}:{}:{}",
                                        inc.fingerprint,
                                        inc.peer_id,
                                        conn.connection_id,
                                        backup.path_id
                                    ),
                                    (peer_side, b_offset),
                                    (centre_side, b_offset),
                                    b_tone,
                                    EdgeStyle::Bezier,
                                    format!(
                                        "{} Backup ready · {} · {}",
                                        conn.direction.arrow(),
                                        backup.label(),
                                        conn.connection_id
                                    ),
                                );
                            }
                        }
                    }
                }
            }

            machine_nodes.push((machine.fingerprint.clone(), node));
        }

        // Add machines discovered through authorised reporting servers on an
        // outer ring, positioned radially near their primary reporter (`#1295`).
        let visible_discovered: Vec<&DiscoveredMachineNode> = snapshot
            .discovered_machines
            .iter()
            .filter(|m| m.matches_query(&self.search.text) && m.matches_filter(self.filter))
            .collect();

        let mut node_positions: HashMap<String, [f32; 2]> = HashMap::new();
        node_positions.insert(
            THIS_MACHINE_NODE_ID.to_owned(),
            [-NODE_WIDTH / 2.0, -NODE_HEIGHT / 2.0],
        );
        for (id, node) in &machine_nodes {
            node_positions.insert(id.clone(), node.position);
        }

        let discovered_count = visible_discovered.len().max(1);
        let mut discovered_nodes: Vec<(String, GraphNode)> =
            Vec::with_capacity(visible_discovered.len());
        for (index, discovered) in visible_discovered.iter().enumerate() {
            let reporter_angle = discovered
                .relationships
                .first()
                .and_then(|r| node_positions.get(&r.reporter_fingerprint))
                .map(|pos| (pos[1] + NODE_HEIGHT / 2.0).atan2(pos[0] + NODE_WIDTH / 2.0));
            let base_angle = reporter_angle.unwrap_or_else(|| {
                (index as f32 / discovered_count as f32) * TAU - std::f32::consts::FRAC_PI_2
            });
            // Fan multiple discovered machines slightly so they never overlap.
            let spread = if visible_discovered.len() > 1 {
                let centered = index as f32 - (visible_discovered.len() as f32 - 1.0) / 2.0;
                centered * 0.32
            } else {
                0.0
            };
            let angle = base_angle + spread;
            let default_pos = [
                angle.cos() * OUTER_RING_RADIUS_X - NODE_WIDTH / 2.0,
                angle.sin() * OUTER_RING_RADIUS_Y - NODE_HEIGHT / 2.0,
            ];
            let pos = self
                .manual_positions
                .get(&discovered.fingerprint)
                .copied()
                .unwrap_or(default_pos);
            node_positions.insert(discovered.fingerprint.clone(), pos);
            discovered_nodes.push((
                discovered.fingerprint.clone(),
                GraphNode::new(
                    discovered.fingerprint.clone(),
                    &discovered.primary_name,
                    pos,
                )
                .size(NODE_WIDTH, NODE_HEIGHT)
                .subtitle(discovered.subtitle()),
            ));
        }

        // Wire edges for visible attributed relationships between nodes present
        // in the graph (e.g. Studio -> NAS, iPhone -> Studio).
        let mut nodes_by_id: HashMap<String, GraphNode> = HashMap::new();
        nodes_by_id.insert(THIS_MACHINE_NODE_ID.to_owned(), centre_node);
        for (id, node) in machine_nodes {
            nodes_by_id.insert(id, node);
        }
        for (id, node) in discovered_nodes {
            nodes_by_id.insert(id, node);
        }

        let visible_rels: Vec<&AttributedRelationship> = snapshot
            .reported_relationships
            .iter()
            .filter(|r| r.matches_query(&self.search.text) && r.matches_filter(self.filter))
            .collect();
        for rel in visible_rels {
            let peer_node_id = if snapshot.this_machine.fingerprint.as_deref()
                == Some(rel.peer_fingerprint.as_str())
            {
                THIS_MACHINE_NODE_ID.to_owned()
            } else {
                rel.peer_fingerprint.clone()
            };
            let (from_id, to_id) = match rel.direction {
                DisclosedDirection::Incoming => (peer_node_id, rel.reporter_fingerprint.clone()),
                DisclosedDirection::Outgoing | DisclosedDirection::Unknown => {
                    (rel.reporter_fingerprint.clone(), peer_node_id)
                }
            };
            if from_id == to_id
                || !nodes_by_id.contains_key(&from_id)
                || !nodes_by_id.contains_key(&to_id)
            {
                continue;
            }
            let from_pos = node_positions.get(&from_id).copied().unwrap_or([0.0, 0.0]);
            let to_pos = node_positions.get(&to_id).copied().unwrap_or([0.0, 0.0]);
            let (from_side, to_side) =
                sides_for_vector(to_pos[0] - from_pos[0], to_pos[1] - from_pos[1]);
            if !rel.stale && !rel.connections.is_empty() {
                let visible_conns: Vec<&DisclosedConnection> = rel
                    .connections
                    .iter()
                    .filter(|conn| {
                        !snapshot.is_reported_connection_absorbed(
                            &rel.reporter_fingerprint,
                            rel.direction,
                            &rel.peer_fingerprint,
                            &conn.connection_id,
                        )
                    })
                    .collect();
                let conn_count = visible_conns.len();
                for (idx, conn) in visible_conns.into_iter().enumerate() {
                    let offset = (idx as f32 + 1.0) / (conn_count as f32 + 1.0);
                    let edge_id = rel.connection_edge_id(&conn.connection_id);
                    let reconciled = snapshot.reconciled_match_for_reported_connection(
                        &rel.reporter_fingerprint,
                        rel.direction,
                        &rel.peer_fingerprint,
                        &conn.connection_id,
                    );
                    let reports_differ =
                        reconciled.is_some_and(ReconciledConnection::reports_differ);
                    let tone = if reports_differ || conn.state == DisclosedConnectionState::Draining
                    {
                        PortTone::Warning
                    } else {
                        PortTone::Success
                    };
                    if let Some(from_node) = nodes_by_id.get_mut(&from_id) {
                        from_node.ports.push(
                            PortSpec::output(edge_id.clone(), "")
                                .side(from_side)
                                .offset(offset)
                                .tone(tone),
                        );
                    }
                    if let Some(to_node) = nodes_by_id.get_mut(&to_id) {
                        to_node.ports.push(
                            PortSpec::input(edge_id.clone(), "")
                                .side(to_side)
                                .offset(offset)
                                .tone(tone),
                        );
                    }
                    let mut label = match reconciled {
                        Some(ReconciledConnection::Matched {
                            primary_account,
                            secondary_account,
                            ..
                        }) if reports_differ => {
                            format!(
                                "→ {}",
                                reports_differ_summary(primary_account, secondary_account)
                            )
                        }
                        Some(ReconciledConnection::Matched {
                            primary_account,
                            secondary_account,
                            ..
                        }) => {
                            format!(
                                "→ {} · {}, {}",
                                conn.primary_label(),
                                primary_account.source_name,
                                secondary_account.source_name
                            )
                        }
                        _ => format!("→ {} · via {}", conn.primary_label(), rel.reporter_name),
                    };
                    if conn.state == DisclosedConnectionState::Draining {
                        label.push_str(" · Draining");
                    }
                    let edge = GraphEdge::new(
                        edge_id.clone(),
                        PortEndpoint::new(from_id.clone(), edge_id.clone()),
                        PortEndpoint::new(to_id.clone(), edge_id),
                    )
                    .tone(tone)
                    .style(EdgeStyle::Straight)
                    .label(label);
                    graph.add_edge(edge);
                }
            } else {
                let edge_id = rel.edge_id();
                let tone = rel.tone();
                if let Some(from_node) = nodes_by_id.get_mut(&from_id) {
                    from_node.ports.push(
                        PortSpec::output(edge_id.clone(), "")
                            .side(from_side)
                            .offset(0.5)
                            .tone(tone),
                    );
                }
                if let Some(to_node) = nodes_by_id.get_mut(&to_id) {
                    to_node.ports.push(
                        PortSpec::input(edge_id.clone(), "")
                            .side(to_side)
                            .offset(0.5)
                            .tone(tone),
                    );
                }
                let label = if rel.stale {
                    disclosed_stale_edge_label(&rel.reporter_name)
                } else {
                    disclosed_edge_label(rel.connectivity, &rel.reporter_name)
                };
                let edge = GraphEdge::new(
                    edge_id.clone(),
                    PortEndpoint::new(from_id, edge_id.clone()),
                    PortEndpoint::new(to_id, edge_id),
                )
                .tone(tone)
                .style(EdgeStyle::Straight)
                .label(label);
                graph.add_edge(edge);
            }
        }

        if let Some(centre) = nodes_by_id.remove(THIS_MACHINE_NODE_ID) {
            graph.add_node(centre);
        }
        if let Some(relay) = relay_node {
            graph.add_node(relay);
        }
        for machine in &visible {
            if let Some(node) = nodes_by_id.remove(&machine.fingerprint) {
                graph.add_node(node);
            }
        }
        for discovered in &visible_discovered {
            if let Some(node) = nodes_by_id.remove(&discovered.fingerprint) {
                graph.add_node(node);
            }
        }

        std::mem::swap(graph.camera_mut(), self.graph.camera_mut());
        self.graph = graph;
    }

    /// Resolves a `NodeGraph` edge ID back to a `MapSelection`.
    pub(crate) fn selection_from_edge_id(
        edge_id: &str,
        snapshot: &NetworkMapSnapshot,
    ) -> Option<MapSelection> {
        // Normalize relay-leg and backup edge IDs back to the owning connection.
        let conn_rest = edge_id
            .strip_prefix("conn-leg:local:")
            .or_else(|| edge_id.strip_prefix("conn-leg:far:"))
            .or_else(|| edge_id.strip_prefix("conn:"));
        if let Some(rest) = conn_rest {
            let (direction, tail) = if let Some(t) = rest.strip_prefix("out:") {
                (ConnectionDirection::Outgoing, t)
            } else {
                let t = rest.strip_prefix("in:")?;
                (ConnectionDirection::Incoming, t)
            };
            let (fp, tail) = tail.split_once(':')?;
            let (pairing_key, conn_id) = tail.rsplit_once(':')?;
            if snapshot
                .connection(fp, direction, pairing_key, conn_id)
                .is_some()
            {
                return Some(MapSelection::Connection {
                    fingerprint: fp.to_owned(),
                    direction,
                    pairing_key: pairing_key.to_owned(),
                    connection_id: conn_id.to_owned(),
                });
            }
            return None;
        }
        let backup_rest = edge_id
            .strip_prefix("backup-leg:local:")
            .or_else(|| edge_id.strip_prefix("backup-leg:far:"))
            .or_else(|| edge_id.strip_prefix("backup:"));
        if let Some(rest) = backup_rest {
            let (direction, tail) = if let Some(t) = rest.strip_prefix("out:") {
                (ConnectionDirection::Outgoing, t)
            } else {
                let t = rest.strip_prefix("in:")?;
                (ConnectionDirection::Incoming, t)
            };
            let (fp, tail) = tail.split_once(':')?;
            let (tail, _path_id) = tail.rsplit_once(':')?;
            let (pairing_key, conn_id) = tail.rsplit_once(':')?;
            if snapshot
                .connection(fp, direction, pairing_key, conn_id)
                .is_some()
            {
                return Some(MapSelection::Connection {
                    fingerprint: fp.to_owned(),
                    direction,
                    pairing_key: pairing_key.to_owned(),
                    connection_id: conn_id.to_owned(),
                });
            }
            return None;
        }
        if let Some(rest) = edge_id.strip_prefix("out:") {
            let (fp, alias) = rest.split_once(':')?;
            if snapshot.outgoing(fp, alias).is_some() {
                return Some(MapSelection::Outgoing {
                    fingerprint: fp.to_owned(),
                    alias: alias.to_owned(),
                });
            }
        } else if let Some(rest) = edge_id.strip_prefix("in:") {
            let (fp, peer_id) = rest.split_once(':')?;
            if snapshot.incoming(fp, peer_id).is_some() {
                return Some(MapSelection::Incoming {
                    fingerprint: fp.to_owned(),
                    peer_id: peer_id.to_owned(),
                });
            }
        } else if let Some(rest) = edge_id.strip_prefix("remote-conn:") {
            let mut parts = rest.splitn(4, ':');
            let reporter_fp = parts.next()?;
            let dir_tag = parts.next()?;
            let peer_fp = parts.next()?;
            let conn_id = parts.next()?;
            let direction = AttributedRelationship::parse_direction_tag(dir_tag)?;
            if snapshot
                .reported_connection(reporter_fp, direction, peer_fp, conn_id)
                .is_some()
            {
                return Some(MapSelection::ReportedConnection {
                    reporter_fingerprint: reporter_fp.to_owned(),
                    direction,
                    peer_fingerprint: peer_fp.to_owned(),
                    connection_id: conn_id.to_owned(),
                });
            }
        } else if let Some(rest) = edge_id.strip_prefix("remote:") {
            let mut parts = rest.splitn(3, ':');
            let reporter_fp = parts.next()?;
            let dir_tag = parts.next()?;
            let peer_fp = parts.next()?;
            let direction = AttributedRelationship::parse_direction_tag(dir_tag)?;
            if snapshot
                .reported_relationship(reporter_fp, direction, peer_fp)
                .is_some()
            {
                return Some(MapSelection::ReportedRelationship {
                    reporter_fingerprint: reporter_fp.to_owned(),
                    direction,
                    peer_fingerprint: peer_fp.to_owned(),
                });
            }
        }
        None
    }

    /// Resolves a `NodeGraph` node ID back to a `MapSelection`.
    pub(crate) fn selection_from_node_id(
        node_id: &str,
        snapshot: &NetworkMapSnapshot,
    ) -> Option<MapSelection> {
        if node_id == THIS_MACHINE_NODE_ID {
            return Some(MapSelection::ThisMachine);
        }
        if let Some(machine) = snapshot.machine(node_id) {
            return Some(MapSelection::Machine {
                fingerprint: machine.fingerprint.clone(),
                alias: Some(machine.primary_name.clone()),
            });
        }
        let discovered = snapshot.discovered_machine(node_id)?;
        Some(MapSelection::DiscoveredMachine {
            fingerprint: discovered.fingerprint.clone(),
        })
    }
}

fn sides_for_vector(dx: f32, dy: f32) -> (PortSide, PortSide) {
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 {
            (PortSide::Right, PortSide::Left)
        } else {
            (PortSide::Left, PortSide::Right)
        }
    } else if dy >= 0.0 {
        (PortSide::Bottom, PortSide::Top)
    } else {
        (PortSide::Top, PortSide::Bottom)
    }
}

fn lane_offset(lane: usize, total: usize) -> f32 {
    if total <= 1 {
        0.5
    } else {
        let step = 0.72 / (total - 1) as f32;
        0.14 + lane as f32 * step
    }
}

#[allow(clippy::too_many_arguments)]
fn add_graph_edge(
    graph: &mut NodeGraphState,
    from_node: &mut GraphNode,
    to_node: &mut GraphNode,
    edge_id: String,
    (from_side, from_offset): (PortSide, f32),
    (to_side, to_offset): (PortSide, f32),
    tone: PortTone,
    style: EdgeStyle,
    label: String,
) {
    from_node.ports.push(
        PortSpec::output(edge_id.clone(), "")
            .side(from_side)
            .offset(from_offset)
            .tone(tone),
    );
    to_node.ports.push(
        PortSpec::input(edge_id.clone(), "")
            .side(to_side)
            .offset(to_offset)
            .tone(tone),
    );
    graph.add_edge(
        GraphEdge::new(
            edge_id.clone(),
            PortEndpoint::new(from_node.id.clone(), edge_id.clone()),
            PortEndpoint::new(to_node.id.clone(), edge_id),
        )
        .tone(tone)
        .style(style)
        .label(label),
    );
}

fn relay_edge_leg_labels(
    conn: &LiveConnectionRecord,
    kind: ServingPathKind,
    leg_labels: Option<(String, String)>,
    is_backup: bool,
    paused: bool,
) -> (String, String) {
    let (local_leg, far_leg) = leg_labels.unwrap_or_else(|| {
        (
            format!("{} · Local leg: Unknown", conn.connection_id),
            format!("{} · Far leg: Unknown", conn.connection_id),
        )
    });
    let prefix = if is_backup {
        format!("{} Backup ready · {}", conn.direction.arrow(), kind.label())
    } else {
        format!("{} {}", conn.direction.arrow(), kind.label())
    };
    let mut local_parts = vec![local_leg, prefix.clone()];
    if !is_backup {
        if let Some(ts_match) = conn
            .primary
            .as_ref()
            .and_then(|p| p.tailscale_match.as_ref())
        {
            local_parts.push(ts_match.tag_label().to_owned());
        }
        local_parts.push(conn.work_state.label().to_owned());
        if paused {
            local_parts.push("Paused".to_owned());
        }
    }
    let far_parts = [far_leg, prefix];
    (local_parts.join(" · "), far_parts.join(" · "))
}

fn advance_connection_ages(
    mut conn: LiveConnectionRecord,
    elapsed_ms: u64,
    allow_tailscale_match: bool,
    tailscale_ttl_ms: u64,
) -> LiveConnectionRecord {
    if let Some(primary) = &mut conn.primary {
        if elapsed_ms > 0 {
            if let Some(age) = &mut primary.last_response_age_ms {
                *age = age.saturating_add(elapsed_ms);
            }
            primary.latency.advance_age_ms(elapsed_ms);
        }
        if !allow_tailscale_match {
            primary.tailscale_match = None;
        } else if let Some(ts_match) = &mut primary.tailscale_match {
            if elapsed_ms > 0 {
                ts_match.advance_age_ms(elapsed_ms);
            }
            if ts_match.sample_age_ms > tailscale_ttl_ms {
                primary.tailscale_match = None;
            }
        }
    }
    if elapsed_ms > 0 {
        for backup in &mut conn.backups {
            if let Some(age) = &mut backup.last_validation_age_ms {
                *age = age.saturating_add(elapsed_ms);
            }
            backup.latency.advance_age_ms(elapsed_ms);
        }
    }
    conn
}

pub(crate) fn connection_edge_label(conn: &LiveConnectionRecord, paused: bool) -> String {
    let mut parts = vec![format!(
        "{} {}",
        conn.direction.arrow(),
        conn.primary_label()
    )];
    if let Some(ts_match) = conn
        .primary
        .as_ref()
        .and_then(|p| p.tailscale_match.as_ref())
    {
        parts.push(ts_match.tag_label().to_owned());
    }
    parts.push(conn.work_state.label().to_owned());
    parts.push(conn.backup_summary_label());
    if !conn.subscriptions.is_empty() {
        let count = conn.subscriptions.len();
        parts.push(if count == 1 {
            "1 subscription".to_owned()
        } else {
            format!("{count} subscriptions")
        });
    }
    if paused {
        parts.push("Paused".to_owned());
    }
    parts.join(" · ")
}

fn connection_tone(conn: &LiveConnectionRecord, paused: bool) -> PortTone {
    if conn.primary.is_none() {
        return PortTone::Warning;
    }
    match conn.work_state {
        ConnectionWorkState::CarryingWork => PortTone::Success,
        ConnectionWorkState::Idle => {
            if paused {
                PortTone::Warning
            } else {
                PortTone::Info
            }
        }
        ConnectionWorkState::Draining | ConnectionWorkState::Unknown => PortTone::Warning,
    }
}
