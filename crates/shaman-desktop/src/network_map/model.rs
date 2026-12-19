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
use shaman_client_model::client::ClientModel;
use shaman_protocol::{
    Outlook, Peer, PeerActivePath, PeerGrant, Remote, RemoteConnectivitySnapshot, RemoteStatus,
    SessionTimestamp, Way,
};

/// Node ID used in `NodeGraphState` for this machine at the centre of the map.
pub(crate) const THIS_MACHINE_NODE_ID: &str = "this-machine";

/// Default width and height of a machine card in the node graph.
pub(crate) const NODE_WIDTH: f32 = 168.0;
pub(crate) const NODE_HEIGHT: f32 = 88.0;

/// Radius of the default ring around this machine.
const RING_RADIUS_X: f32 = 310.0;
const RING_RADIUS_Y: f32 = 210.0;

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
    /// Access is granted with a known preset or custom summary.
    Allowed(String),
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
            Self::Allowed(words) => words.as_str(),
            Self::Unknown => "Access unknown",
        }
    }
}

fn access_from_grant(grant: Option<PeerGrant>) -> AccessStanding {
    match grant {
        None => AccessStanding::Unknown,
        Some(grant) if grant.capabilities().is_empty() => AccessStanding::Paused,
        Some(grant) => AccessStanding::Allowed(grant.summary()),
    }
}

/// Connectivity standing for an outgoing pairing (`This machine -> Remote`).
///
/// Saved ways (`Remote::ways`) NEVER produce `Connected`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum OutgoingConnectivity {
    /// An already-recorded passive local observation reported a live connection.
    Connected { path_summary: String },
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
            Self::Connected { path_summary } => format!("Connected · {path_summary}"),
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
            Self::Connected { path_summary } => format!("Connected · {path_summary}"),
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
    pub(crate) kind: &'static str,
    pub(crate) address: String,
}

impl SavedWay {
    fn from_way(way: &Way) -> Self {
        let kind = match way {
            Way::Direct(_) => "Direct address",
            Way::Hostname { .. } => "Hostname",
            Way::Relay(_) => "Relay",
            Way::Wsl { .. } => "WSL",
            Way::Unknown => "Saved way",
        };
        Self {
            kind,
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

/// One machine identity on the map, grouped strictly by full fingerprint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MachineNode {
    pub(crate) fingerprint: String,
    pub(crate) primary_name: String,
    pub(crate) aliases: Vec<MachineAlias>,
    pub(crate) is_selected_remote: bool,
    pub(crate) outgoing: Vec<OutgoingPairing>,
    pub(crate) incoming: Vec<IncomingPairing>,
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

/// Information about this machine at the centre of the map.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalMachineNode {
    pub(crate) fingerprint: Option<String>,
    pub(crate) selected_remote: Option<String>,
}

/// Coherent local snapshot of this machine's pairings, read passively from existing state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NetworkMapSnapshot {
    pub(crate) this_machine: LocalMachineNode,
    pub(crate) machines: Vec<MachineNode>,
    pub(crate) evidence: EvidenceStanding,
}

impl NetworkMapSnapshot {
    /// Builds a snapshot purely from existing local model state without issuing any network work.
    pub(crate) fn from_local(
        model: &ClientModel,
        passive_connectivity: &HashMap<String, RemoteConnectivitySnapshot>,
        passive_loaded: bool,
    ) -> Self {
        let remotes_heard = model.remotes().heard();
        let peers_heard = model.peers_heard();
        let evidence = match (remotes_heard, peers_heard) {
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
            passive_connectivity,
            passive_loaded,
            evidence,
        )
    }

    pub(crate) fn from_parts(
        own_fingerprint: Option<String>,
        selected_remote: Option<String>,
        remotes: &[Remote],
        peers: &[Peer],
        passive_connectivity: &HashMap<String, RemoteConnectivitySnapshot>,
        passive_loaded: bool,
        evidence: EvidenceStanding,
    ) -> Self {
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
                let connectivity = outgoing_connectivity(
                    remote,
                    passive_connectivity.get(&remote.name),
                    passive_loaded,
                );
                let access = access_from_grant(remote.grant());
                let saved_ways = remote.ways.iter().map(SavedWay::from_way).collect();
                outgoing.push(OutgoingPairing {
                    alias: remote.name.clone(),
                    fingerprint: fingerprint.clone(),
                    connectivity,
                    access,
                    saved_ways,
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
                let connectivity = incoming_connectivity(peer);
                let access = access_from_grant(peer.grant.grant());
                incoming.push(IncomingPairing {
                    peer_id: peer.id.clone(),
                    name: peer.name.clone(),
                    fingerprint: fingerprint.clone(),
                    connectivity,
                    access,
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

        Self {
            this_machine: LocalMachineNode {
                fingerprint: own_fingerprint,
                selected_remote,
            },
            machines,
            evidence,
        }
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

    pub(crate) fn is_empty(&self) -> bool {
        self.machines.is_empty()
    }
}

fn outgoing_connectivity(
    remote: &Remote,
    passive: Option<&RemoteConnectivitySnapshot>,
    passive_loaded: bool,
) -> OutgoingConnectivity {
    match remote.status {
        RemoteStatus::Revoked => return OutgoingConnectivity::Revoked,
        RemoteStatus::Behind => return OutgoingConnectivity::NeedsRemoteUpdate,
        RemoteStatus::Ahead => return OutgoingConnectivity::NeedsLocalUpdate,
        RemoteStatus::Unavailable => return OutgoingConnectivity::Unavailable,
        RemoteStatus::Available => {}
    }
    // Never infer a live connection from `remote.ways`. Only an explicit existing passive
    // connectivity observation with a reported active connection establishes a connected state,
    // and only a loaded passive loopback observation establishes Idle (otherwise Unknown).
    if let Some(obs) = passive {
        if let Some(path) = obs.selected_work_path {
            return OutgoingConnectivity::Connected {
                path_summary: path.label().to_owned(),
            };
        }
        if let Some(first) = obs.connections.first() {
            return OutgoingConnectivity::Connected {
                path_summary: first.path.label().to_owned(),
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

fn incoming_connectivity(peer: &Peer) -> IncomingConnectivity {
    if peer.behind {
        return IncomingConnectivity::NeedsPeerUpdate;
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
}

impl MapSelection {
    pub(crate) fn fingerprint(&self) -> Option<&str> {
        match self {
            Self::ThisMachine => None,
            Self::Machine { fingerprint, .. }
            | Self::Outgoing { fingerprint, .. }
            | Self::Incoming { fingerprint, .. } => Some(fingerprint.as_str()),
        }
    }
}

/// One entry in a window's independent Back/Forward navigation history.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NavEntry {
    pub(crate) selection: MapSelection,
    pub(crate) presentation: MapPresentation,
    pub(crate) viewport: Option<ViewportSnapshot>,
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
            self.selection = selection;
            self.notice = None;
            self.push_history();
            self.rebuild_graph(snapshot);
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
        self.focus_selection(tx);
    }

    pub(crate) fn focus_selection(&mut self, tx: &mut Tx) {
        self.graph.measure_viewport(self.viewport, 28.0, 0.25, 3.0);
        if let Some(bounds) = self.selection_world_bounds() {
            self.graph.camera_mut().fit_rect(bounds, tx);
        } else {
            self.graph.fit_graph(tx);
        }
        self.snapshot_current_viewport();
    }

    fn selection_world_bounds(&self) -> Option<[f32; 4]> {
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
            MapSelection::Machine { fingerprint, .. } => node_rect(fingerprint),
            MapSelection::Outgoing { fingerprint, .. }
            | MapSelection::Incoming { fingerprint, .. } => {
                let a = node_rect(THIS_MACHINE_NODE_ID)?;
                let b = node_rect(fingerprint)?;
                let min_x = a[0].min(b[0]);
                let min_y = a[1].min(b[1]);
                let max_x = (a[0] + a[2]).max(b[0] + b[2]);
                let max_y = (a[1] + a[3]).max(b[1] + b[3]);
                Some([min_x, min_y, max_x - min_x, max_y - min_y])
            }
        }
    }

    /// Reconciles selection, aliases, removals, and node graph geometry against `snapshot`.
    pub(crate) fn reconcile(&mut self, snapshot: &NetworkMapSnapshot) {
        // Drop manual positions for identities that no longer exist.
        self.manual_positions
            .retain(|fp, _| snapshot.machine(fp).is_some());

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
        }

        self.rebuild_graph(snapshot);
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
            let total_edges = machine.outgoing.len() + machine.incoming.len();
            let mut lane = 0usize;

            for out in &machine.outgoing {
                let offset = lane_offset(lane, total_edges);
                lane += 1;
                let edge_id = out.edge_id();
                let tone = if out.access.is_paused() && !out.connectivity.is_active() {
                    PortTone::Warning
                } else {
                    out.connectivity.tone()
                };
                centre_node.ports.push(
                    PortSpec::output(edge_id.clone(), "")
                        .side(centre_side)
                        .offset(offset)
                        .tone(tone),
                );
                node.ports.push(
                    PortSpec::input(edge_id.clone(), "")
                        .side(peer_side)
                        .offset(offset)
                        .tone(tone),
                );
                let edge = GraphEdge::new(
                    edge_id.clone(),
                    PortEndpoint::new(THIS_MACHINE_NODE_ID, edge_id.clone()),
                    PortEndpoint::new(machine.fingerprint.clone(), edge_id),
                )
                .tone(tone)
                .style(EdgeStyle::Straight)
                .label(out.edge_label());
                graph.add_edge(edge);
            }

            for inc in &machine.incoming {
                let offset = lane_offset(lane, total_edges);
                lane += 1;
                let edge_id = inc.edge_id();
                let tone = if inc.access.is_paused() && !inc.connectivity.is_active() {
                    PortTone::Warning
                } else {
                    inc.connectivity.tone()
                };
                node.ports.push(
                    PortSpec::output(edge_id.clone(), "")
                        .side(peer_side)
                        .offset(offset)
                        .tone(tone),
                );
                centre_node.ports.push(
                    PortSpec::input(edge_id.clone(), "")
                        .side(centre_side)
                        .offset(offset)
                        .tone(tone),
                );
                let edge = GraphEdge::new(
                    edge_id.clone(),
                    PortEndpoint::new(machine.fingerprint.clone(), edge_id.clone()),
                    PortEndpoint::new(THIS_MACHINE_NODE_ID, edge_id),
                )
                .tone(tone)
                .style(EdgeStyle::Straight)
                .label(inc.edge_label());
                graph.add_edge(edge);
            }

            machine_nodes.push(node);
        }

        graph.add_node(centre_node);
        for node in machine_nodes {
            graph.add_node(node);
        }

        std::mem::swap(graph.camera_mut(), self.graph.camera_mut());
        self.graph = graph;
    }

    /// Resolves a `NodeGraph` edge ID back to a `MapSelection`.
    pub(crate) fn selection_from_edge_id(
        edge_id: &str,
        snapshot: &NetworkMapSnapshot,
    ) -> Option<MapSelection> {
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
        let machine = snapshot.machine(node_id)?;
        Some(MapSelection::Machine {
            fingerprint: machine.fingerprint.clone(),
            alias: Some(machine.primary_name.clone()),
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
