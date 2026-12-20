//! Phone-centred network map projection and passive observation tracker
//! (Spec #1276 Phase 4, #1251, #1275, #1301).
//!
//! Reads only existing local thin-client observations (`Redeemer` live
//! outgoing connections, passive per-remote connectivity snapshots, stored
//! pairings, and access grants). Opening or watching the map never initiates
//! probes, dials, discovery, permission prompts, recovery, or active viewing
//! demand, and never changes any window's outlook or open session.

use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
};

use shaman_client_model::{
    connectivity::{BACKUP_COST, PAUSED_ACCESS_REMEDY, PresentedHistoryEvent, connection_timeline},
    remote_access::{Barred, RemoteAccess},
};
use shaman_protocol::{
    BackupEvidence, BackupPathObservation, BackupPathState, ConnectionDirection,
    ConnectionWorkState, LiveConnectionRecord, PathInstance, RelayLegCarrier, Remote,
    RemoteConnectivitySnapshot, ServingPathKind, Way, format_elapsed_age,
};
use tokio::sync::watch;

/// Stable node identifier for this iPhone at the centre of the map.
pub const THIS_IPHONE_NODE_ID: &str = "this-iphone";

/// Maximum ended connections retained in memory per paired server so ended
/// connections stay inspectable alongside replacements without unbounded
/// growth.
const MAX_ENDED_PER_REMOTE: usize = 8;

/// Freshness of the local network observations shown on the iPhone map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapFreshness {
    /// Current passive local observations from this iPhone's core.
    Fresh,
    /// Genuine foreground return or wake invalidated previous local path and
    /// backup readings; awaiting fresh observations from normal recovery.
    Refreshing,
}

/// Overall standing of one paired outgoing server on the phone-centred map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapServerStanding {
    Connected,
    Idle,
    Refreshing,
    Unreachable,
    NeedsUpdate,
}

/// Lifecycle state of one individual connection between this iPhone and a
/// paired server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapConnectionState {
    Active,
    Draining,
    Stale,
    Ended,
}

/// Core-owned screen words and labels for the iPhone network map so Swift
/// holds no domain prose or classification logic (`ios/AGENTS.md`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapWords {
    pub title: String,
    pub open_from_device_label: String,
    pub open_from_server_label: String,
    pub graph_mode_label: String,
    pub list_mode_label: String,
    pub back_label: String,
    pub centre_on_iphone_label: String,
    pub zoom_in_label: String,
    pub zoom_out_label: String,
    pub lower_sheet_label: String,
    pub raise_sheet_label: String,
    pub show_evidence_label: String,
    pub paired_servers_heading: String,
    pub related_machines_heading: String,
    pub connections_heading: String,
    pub evidence_heading: String,
    pub recent_changes_heading: String,
    pub offered_ways_heading: String,
    pub attempts_heading: String,
    pub access_label: String,
    pub empty_servers_message: String,
    pub no_attempts_message: String,
    pub no_recent_changes_message: String,
    pub local_observations_heading: String,
    pub ended_connection_badge: String,
}

/// Returns the core-owned words for the iPhone network map.
#[uniffi::export]
pub fn network_map_words() -> NetworkMapWords {
    NetworkMapWords {
        title: "Network map".to_owned(),
        open_from_device_label: "Network map".to_owned(),
        open_from_server_label: "Show on network map".to_owned(),
        graph_mode_label: "Map".to_owned(),
        list_mode_label: "List".to_owned(),
        back_label: "Back".to_owned(),
        centre_on_iphone_label: "Centre on this iPhone".to_owned(),
        zoom_in_label: "Zoom in".to_owned(),
        zoom_out_label: "Zoom out".to_owned(),
        lower_sheet_label: "Lower sheet".to_owned(),
        raise_sheet_label: "Raise sheet".to_owned(),
        show_evidence_label: "Show evidence".to_owned(),
        paired_servers_heading: "Paired with this iPhone".to_owned(),
        related_machines_heading: "Related machines".to_owned(),
        connections_heading: "Connections".to_owned(),
        evidence_heading: "Technical evidence".to_owned(),
        recent_changes_heading: "Recent changes".to_owned(),
        offered_ways_heading: "Offered ways".to_owned(),
        attempts_heading: "Attempts and checks".to_owned(),
        access_label: "Access".to_owned(),
        empty_servers_message: "No paired servers yet.".to_owned(),
        no_attempts_message: "No attempt in progress.".to_owned(),
        no_recent_changes_message: "No recent changes recorded.".to_owned(),
        local_observations_heading: "Observed by this iPhone".to_owned(),
        ended_connection_badge: "Ended".to_owned(),
    }
}

/// Summary for the central "This iPhone" node on the map.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapPhone {
    pub id: String,
    pub name: String,
    pub node_detail: String,
    pub summary: String,
    pub expanded_note: String,
    pub accessibility_label: String,
}

/// One individual connection (active, draining, stale, or recently ended)
/// between this iPhone and a paired server.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapConnection {
    /// Process-local opaque connection ID, preserved across backup promotion
    /// and never reused for replacement connections.
    pub id: String,
    /// Stable short connection tag (`"A"`, `"B"`, `"C"`, ...) scoped to this
    /// paired server within the current process lifetime.
    pub badge: String,
    /// Core-owned sheet heading when this connection is selected (e.g. `"Studio · A"`).
    pub inspector_title: String,
    pub state: NetworkMapConnectionState,
    /// Whether this connection's graph wire should be drawn dashed (e.g. stale,
    /// draining, or ended).
    pub edge_dashed: bool,
    /// Whether this connection's graph pill and wire should be drawn muted
    /// (ended connection kept visibly distinct beside any replacement).
    pub edge_muted: bool,
    /// True only when fresh evidence confirms at least one validated backup.
    /// Always false when `state == Stale` or `state == Ended`.
    pub has_ready_backup: bool,
    pub route_label: String,
    pub wire_title: String,
    pub wire_subtitle: String,
    pub backup_label: String,
    pub work_state_label: String,
    pub direction_label: String,
    pub recent_event: Option<String>,
    pub recent_changes: Vec<String>,
    pub primary_path_detail: String,
    pub relay_legs: Vec<String>,
    pub backup_details: Vec<String>,
    pub replacement_connection_id: Option<String>,
    pub replacement_action_label: Option<String>,
    pub missing_evidence: Vec<String>,
    pub accessibility_label: String,
    pub accessibility_announcement: Option<String>,
}

/// One paired outgoing server shown around this iPhone on the map.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapServer {
    /// Full identity fingerprint (stable across renames).
    pub id: String,
    /// Current remote alias (used to match `ServerRow.remote`).
    pub remote: String,
    pub name: String,
    /// Core-owned SF Symbol name for this machine node (never guessed by Swift).
    pub symbol_name: String,
    /// Core-owned default connection ID to select when focusing this server
    /// (first non-ended connection, or first ended connection if none are live).
    pub default_connection_id: Option<String>,
    /// Whether the server's idle/unconnected wire should be drawn dashed.
    pub edge_dashed: bool,
    pub direction_label: String,
    pub standing: NetworkMapServerStanding,
    pub node_detail: String,
    pub collapsed_summary: String,
    pub collapsed_note: Option<String>,
    pub access_label: String,
    pub access_paused: bool,
    pub access_remedy: Option<String>,
    pub offered_ways: Vec<String>,
    pub attempts: Vec<String>,
    pub last_check_summary: String,
    pub diagnostic_note: Option<String>,
    pub connections: Vec<NetworkMapConnection>,
    pub accessibility_label: String,
}

/// Complete, revisioned snapshot of this iPhone's network map.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapSnapshot {
    pub revision: u64,
    pub freshness: NetworkMapFreshness,
    pub freshness_banner: Option<String>,
    pub phone: NetworkMapPhone,
    pub servers: Vec<NetworkMapServer>,
    pub words: NetworkMapWords,
}

/// Listener notified whenever this iPhone's passive network map snapshot
/// changes.
#[uniffi::export(with_foreign)]
pub trait NetworkMapListener: Send + Sync {
    fn changed(&self, snapshot: NetworkMapSnapshot);
}

/// Raw server input for live or unit-level projection.
#[derive(Clone, Debug)]
pub(crate) struct ServerProjectionInput {
    pub fingerprint: String,
    pub remote_name: String,
    pub access_label: String,
    pub access_paused: bool,
    pub access_remedy: Option<String>,
    pub unreachable: bool,
    pub needs_update_note: Option<String>,
    pub offered_ways: Vec<String>,
    pub diagnostic_note_override: Option<String>,
    pub snapshot: RemoteConnectivitySnapshot,
}

/// Neutral UniFFI input for projecting one paired server from raw observations.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapServerObservation {
    pub fingerprint: String,
    pub name: String,
    pub access_label: String,
    pub access_paused: bool,
    pub unreachable: bool,
    pub needs_update_note: Option<String>,
    pub offered_ways: Vec<String>,
    pub attempts: Vec<String>,
    pub last_check_age_ms: Option<u64>,
    pub diagnostic_note: Option<String>,
}

/// Neutral UniFFI path kind for projecting raw connection observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapPathKind {
    DirectQuic,
    DirectTcp,
    DirectWsl,
    RelayQuic,
    RelayHttp2WebSocket,
    Unknown,
}

impl From<NetworkMapPathKind> for ServingPathKind {
    fn from(kind: NetworkMapPathKind) -> Self {
        match kind {
            NetworkMapPathKind::DirectQuic => Self::DirectQuic,
            NetworkMapPathKind::DirectTcp => Self::DirectTcp,
            NetworkMapPathKind::DirectWsl => Self::DirectWsl,
            NetworkMapPathKind::RelayQuic => Self::RelayQuic,
            NetworkMapPathKind::RelayHttp2WebSocket => Self::RelayHttp2WebSocket,
            NetworkMapPathKind::Unknown => Self::Unknown,
        }
    }
}

/// Neutral UniFFI relay leg carrier for projecting raw connection observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRelayCarrier {
    Udp,
    WebSocket,
    Unknown,
}

impl From<NetworkMapRelayCarrier> for RelayLegCarrier {
    fn from(carrier: NetworkMapRelayCarrier) -> Self {
        match carrier {
            NetworkMapRelayCarrier::Udp => Self::Udp,
            NetworkMapRelayCarrier::WebSocket => Self::WebSocket,
            NetworkMapRelayCarrier::Unknown => Self::Unknown,
        }
    }
}

/// Neutral UniFFI backup path observation input.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapBackupObservation {
    pub path_id: String,
    pub kind: NetworkMapPathKind,
    pub this_device_carrier: Option<NetworkMapRelayCarrier>,
    pub remote_carrier: Option<NetworkMapRelayCarrier>,
    pub ready: bool,
    pub awaiting_validation: bool,
    pub last_validation_age_ms: Option<u64>,
}

/// Neutral UniFFI connection observation input.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapConnectionObservation {
    pub connection_id: String,
    pub peer_fingerprint: String,
    pub primary_path_id: Option<String>,
    pub primary_kind: Option<NetworkMapPathKind>,
    pub primary_local_carrier: Option<NetworkMapRelayCarrier>,
    pub primary_remote_carrier: Option<NetworkMapRelayCarrier>,
    pub primary_response_age_ms: Option<u64>,
    pub backups: Vec<NetworkMapBackupObservation>,
    pub backup_evidence_complete: bool,
    pub carrying_work: bool,
    pub draining: bool,
    /// Explicit connection ID that this new connection replaced, where
    /// replacement evidence exists (never inferred from timing alone).
    pub replacement_of: Option<String>,
}

/// Stateful neutral projector exposed over UniFFI so callers can project
/// coherent sequences of raw observations (handoffs, replacements, wake/stale)
/// through the exact same Rust logic used by the live core.
#[derive(uniffi::Object)]
pub struct NetworkMapProjectorHandle {
    projector: Mutex<NetworkMapProjector>,
}

#[uniffi::export]
impl NetworkMapProjectorHandle {
    #[uniffi::constructor]
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            projector: Mutex::new(NetworkMapProjector::new()),
        })
    }

    pub fn project(
        &self,
        servers: Vec<NetworkMapServerObservation>,
        connections: Vec<NetworkMapConnectionObservation>,
        freshness: NetworkMapFreshness,
    ) -> NetworkMapSnapshot {
        let server_inputs: Vec<ServerProjectionInput> = servers
            .into_iter()
            .map(|server| {
                let snapshot = RemoteConnectivitySnapshot {
                    remote: server.name.clone(),
                    last_check_age_ms: server.last_check_age_ms,
                    attempts: server
                        .attempts
                        .into_iter()
                        .map(|label| shaman_protocol::RemoteAttemptDetail { label })
                        .collect(),
                    ..RemoteConnectivitySnapshot::default()
                };
                let access_remedy = server
                    .access_paused
                    .then(|| PAUSED_ACCESS_REMEDY.to_owned());
                ServerProjectionInput {
                    fingerprint: server.fingerprint,
                    remote_name: server.name,
                    access_label: server.access_label,
                    access_paused: server.access_paused,
                    access_remedy,
                    unreachable: server.unreachable,
                    needs_update_note: server.needs_update_note,
                    offered_ways: server.offered_ways,
                    diagnostic_note_override: server.diagnostic_note,
                    snapshot,
                }
            })
            .collect();

        let mut explicit_replacements: HashMap<String, String> = HashMap::new();
        let live_records: Vec<LiveConnectionRecord> = connections
            .into_iter()
            .map(|conn| {
                if let Some(ended_id) = conn.replacement_of {
                    explicit_replacements.insert(ended_id, conn.connection_id.clone());
                }
                let primary = conn.primary_kind.map(|kind| PathInstance {
                    path_id: conn
                        .primary_path_id
                        .unwrap_or_else(|| format!("{}-primary", conn.connection_id)),
                    kind: kind.into(),
                    this_device_carrier: conn.primary_local_carrier.map(Into::into),
                    remote_carrier: conn.primary_remote_carrier.map(Into::into),
                    last_response_age_ms: conn.primary_response_age_ms,
                    latency: shaman_protocol::PathLatencyReading::Unavailable,
                    loss: shaman_protocol::PathLossReading::Unavailable,
                    traffic_counters: None,
                    tailscale_match: None,
                });
                let backups = conn
                    .backups
                    .into_iter()
                    .map(|backup| BackupPathObservation {
                        path_id: backup.path_id,
                        kind: backup.kind.into(),
                        this_device_carrier: backup.this_device_carrier.map(Into::into),
                        remote_carrier: backup.remote_carrier.map(Into::into),
                        state: if backup.ready {
                            BackupPathState::Ready
                        } else if backup.awaiting_validation {
                            BackupPathState::AwaitingValidation
                        } else {
                            BackupPathState::Unavailable
                        },
                        last_validation_age_ms: backup.last_validation_age_ms,
                        latency: shaman_protocol::PathLatencyReading::Unavailable,
                    })
                    .collect();
                let work_state = if conn.draining {
                    ConnectionWorkState::Draining
                } else if conn.carrying_work {
                    ConnectionWorkState::CarryingWork
                } else {
                    ConnectionWorkState::Idle
                };
                LiveConnectionRecord {
                    connection_id: conn.connection_id,
                    direction: ConnectionDirection::Outgoing,
                    peer_fingerprint: conn.peer_fingerprint,
                    remote_alias: None,
                    peer_id: None,
                    primary,
                    backups,
                    backup_evidence: if conn.backup_evidence_complete {
                        BackupEvidence::Complete
                    } else {
                        BackupEvidence::Incomplete
                    },
                    work_state,
                    subscriptions: Vec::new(),
                    missing_evidence: Vec::new(),
                }
            })
            .collect();

        self.projector
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .project_with_replacements(
                &server_inputs,
                &live_records,
                freshness,
                &explicit_replacements,
            )
    }
}

/// Retained memory-only state for a connection that has ended so it stays
/// visible and inspectable alongside any replacement connection.
#[derive(Clone, Debug)]
struct RetainedEndedConnection {
    id: String,
    badge: String,
    last_primary_label: String,
    replacement_connection_id: Option<String>,
    recent_event: String,
    recent_changes: Vec<String>,
}

/// Per-paired-server in-memory tracking state for stable connection badges,
/// handoff detection, and ended/replaced connection retention.
#[derive(Default)]
struct PerRemoteTracker {
    badges: HashMap<String, String>,
    next_badge_index: usize,
    last_live: HashMap<String, LiveConnectionRecord>,
    last_notes: HashMap<String, Vec<String>>,
    ended: Vec<RetainedEndedConnection>,
}

impl PerRemoteTracker {
    fn badge_for(&mut self, connection_id: &str) -> String {
        if let Some(existing) = self.badges.get(connection_id) {
            return existing.clone();
        }
        let badge = format_badge(self.next_badge_index);
        self.next_badge_index += 1;
        self.badges.insert(connection_id.to_owned(), badge.clone());
        badge
    }

    fn note(&mut self, connection_id: &str, line: String) {
        let notes = self.last_notes.entry(connection_id.to_owned()).or_default();
        if notes.last().map(String::as_str) != Some(line.as_str()) {
            notes.push(line);
            if notes.len() > 8 {
                let excess = notes.len() - 8;
                notes.drain(0..excess);
            }
        }
    }
}

fn format_badge(index: usize) -> String {
    let letter = char::from(b'A' + (index % 26) as u8);
    let cycle = index / 26;
    if cycle == 0 {
        letter.to_string()
    } else {
        format!("{letter}{cycle}")
    }
}

/// Stateful projector that turns raw passive thin-client observations into
/// revisioned [`NetworkMapSnapshot`] values.
pub(crate) struct NetworkMapProjector {
    revision: u64,
    per_remote: HashMap<String, PerRemoteTracker>,
}

impl NetworkMapProjector {
    pub(crate) fn new() -> Self {
        Self {
            revision: 0,
            per_remote: HashMap::new(),
        }
    }

    pub(crate) fn project(
        &mut self,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        freshness: NetworkMapFreshness,
    ) -> NetworkMapSnapshot {
        self.project_with_replacements(servers, live_connections, freshness, &HashMap::new())
    }

    pub(crate) fn project_with_replacements(
        &mut self,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        freshness: NetworkMapFreshness,
        explicit_replacements: &HashMap<String, String>,
    ) -> NetworkMapSnapshot {
        self.revision = self.revision.saturating_add(1);

        // Purge tracking state for any remote that was removed or replaced by a
        // different identity fingerprint.
        let active_fingerprints: HashSet<&str> =
            servers.iter().map(|s| s.fingerprint.as_str()).collect();
        self.per_remote
            .retain(|fp, _| active_fingerprints.contains(fp.as_str()));

        // Group live outgoing connections by peer fingerprint.
        let mut live_by_fp: HashMap<&str, Vec<&LiveConnectionRecord>> = HashMap::new();
        for conn in live_connections {
            if conn.direction == ConnectionDirection::Outgoing {
                live_by_fp
                    .entry(conn.peer_fingerprint.as_str())
                    .or_default()
                    .push(conn);
            }
        }

        let mut projected_servers = Vec::with_capacity(servers.len());
        let mut connected_count = 0usize;
        let mut idle_count = 0usize;

        for server in servers {
            let tracker = self
                .per_remote
                .entry(server.fingerprint.clone())
                .or_default();
            let current_live = live_by_fp
                .get(server.fingerprint.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let current_ids: HashSet<&str> = current_live
                .iter()
                .map(|c| c.connection_id.as_str())
                .collect();

            // Assign badges to current live connections in deterministic order.
            for conn in current_live {
                let is_new = !tracker.last_live.contains_key(&conn.connection_id);
                let badge = tracker.badge_for(&conn.connection_id);
                if is_new {
                    let route = conn.primary_label();
                    tracker.note(&conn.connection_id, format!("{badge} opened on {route}."));
                }
            }

            // Detect handoffs (backup promoted to primary on the same connection_id,
            // matched strictly by actual path_id) and other path changes on surviving
            // connections, including transitions that land during Refreshing.
            let mut announcements: HashMap<String, String> = HashMap::new();
            for conn in current_live {
                let badge = tracker.badge_for(&conn.connection_id);
                if let Some(prev) = tracker.last_live.get(&conn.connection_id).cloned() {
                    let prev_primary = prev.primary.as_ref().map(|p| (p.path_id.as_str(), p.kind));
                    let curr_primary = conn.primary.as_ref().map(|p| (p.path_id.as_str(), p.kind));
                    if prev_primary != curr_primary {
                        let prev_label = prev.primary_label();
                        let curr_label = conn.primary_label();
                        let promoted_backup = prev.ready_backups().any(|b| {
                            conn.primary
                                .as_ref()
                                .is_some_and(|p| p.path_id == b.path_id)
                        });
                        let note = if promoted_backup {
                            format!(
                                "{badge} moved from {prev_label} to its {curr_label} backup. Same connection."
                            )
                        } else {
                            format!(
                                "{badge} changed from {prev_label} to {curr_label}. Same connection."
                            )
                        };
                        tracker.note(&conn.connection_id, note.clone());
                        announcements.insert(conn.connection_id.clone(), note);
                    } else if freshness == NetworkMapFreshness::Fresh {
                        let prev_ready = prev.ready_backups().count();
                        let curr_ready = conn.ready_backups().count();
                        if prev_ready == 0 && curr_ready > 0 {
                            if let Some(b) = conn.ready_backups().next() {
                                tracker.note(
                                    &conn.connection_id,
                                    format!(
                                        "{badge} validated its {} backup. {} still carries {badge}.",
                                        b.label(),
                                        conn.primary_label()
                                    ),
                                );
                            }
                        } else if prev_ready > 0 && curr_ready == 0 {
                            tracker.note(
                                &conn.connection_id,
                                format!("{badge} no longer has a validated backup."),
                            );
                        }
                    }
                }
            }

            // Detect connections that ended since the previous snapshot and keep
            // them separate from any replacement connection. Only link ended A to
            // replacement C when explicit replacement evidence exists; never
            // fabricate links from unrelated new connections.
            let ended_ids: Vec<String> = tracker
                .last_live
                .keys()
                .filter(|id| !current_ids.contains(id.as_str()))
                .cloned()
                .collect();

            for ended_id in ended_ids {
                if let Some(prev) = tracker.last_live.remove(&ended_id) {
                    let badge = tracker.badge_for(&ended_id);
                    let history_replacement = server
                        .snapshot
                        .history
                        .iter()
                        .rev()
                        .find(|entry| entry.connection_id.as_deref() == Some(ended_id.as_str()))
                        .and_then(|entry| entry.replacement_connection_id.clone());
                    let replacement_id = history_replacement
                        .or_else(|| explicit_replacements.get(&ended_id).cloned());
                    let replacement_badge = replacement_id
                        .as_deref()
                        .map(|rep_id| tracker.badge_for(rep_id));

                    let event_line = match &replacement_badge {
                        Some(rep_badge) => {
                            let rep_route = replacement_id
                                .as_deref()
                                .and_then(|rid| {
                                    current_live.iter().find(|c| c.connection_id == rid)
                                })
                                .map(|c| c.primary_label())
                                .unwrap_or_else(|| "a new path".to_owned());
                            format!("{badge} ended. {rep_badge} replaced it on {rep_route}.")
                        }
                        None => format!("{badge} ended."),
                    };
                    tracker.note(&ended_id, event_line.clone());
                    announcements.insert(ended_id.clone(), event_line.clone());

                    if let Some(rep_id) = &replacement_id
                        && let Some(rep_badge) = &replacement_badge
                    {
                        let rep_route = current_live
                            .iter()
                            .find(|c| c.connection_id == *rep_id)
                            .map(|c| c.primary_label())
                            .unwrap_or_else(|| "a new path".to_owned());
                        tracker.note(
                            rep_id,
                            format!("{rep_badge} opened on {rep_route} after {badge} ended."),
                        );
                    }

                    let changes = tracker
                        .last_notes
                        .get(&ended_id)
                        .cloned()
                        .unwrap_or_else(|| vec![event_line.clone()]);
                    tracker.ended.retain(|e| e.id != ended_id);
                    tracker.ended.insert(
                        0,
                        RetainedEndedConnection {
                            id: ended_id,
                            badge,
                            last_primary_label: prev.primary_label(),
                            replacement_connection_id: replacement_id,
                            recent_event: event_line,
                            recent_changes: changes,
                        },
                    );
                    if tracker.ended.len() > MAX_ENDED_PER_REMOTE {
                        tracker.ended.truncate(MAX_ENDED_PER_REMOTE);
                    }
                }
            }

            // Update last_live snapshot for surviving and newly opened connections.
            for conn in current_live {
                tracker
                    .last_live
                    .insert(conn.connection_id.clone(), (*conn).clone());
            }

            // Project live connections first, then retained ended connections.
            let direction_label = format!("This iPhone → {}", server.remote_name);
            let mut projected_connections: Vec<NetworkMapConnection> = Vec::new();

            for conn in current_live {
                let badge = tracker.badge_for(&conn.connection_id);
                let timeline = connection_timeline(&server.snapshot.history, &conn.connection_id);
                let local_notes = tracker
                    .last_notes
                    .get(&conn.connection_id)
                    .cloned()
                    .unwrap_or_default();
                let announcement = announcements.get(&conn.connection_id).cloned();
                projected_connections.push(project_live_connection(
                    conn,
                    &server.remote_name,
                    &badge,
                    &direction_label,
                    freshness,
                    &timeline,
                    &local_notes,
                    announcement,
                ));
            }

            // Sort live connections deterministically by badge so cards stay
            // visually stable across handoffs.
            projected_connections.sort_by(|a, b| a.badge.cmp(&b.badge));

            // Append retained ended connections so ended A stays visible and
            // selectable separately from replacement C.
            for ended in &tracker.ended {
                let rep_badge = ended
                    .replacement_connection_id
                    .as_deref()
                    .and_then(|rid| tracker.badges.get(rid))
                    .cloned();
                let announcement = announcements.get(&ended.id).cloned();
                projected_connections.push(project_ended_connection(
                    ended,
                    &server.remote_name,
                    rep_badge.as_deref(),
                    &direction_label,
                    announcement,
                ));
            }

            let live_count = current_live.len();
            let standing = if server.needs_update_note.is_some() {
                NetworkMapServerStanding::NeedsUpdate
            } else if server.unreachable && live_count == 0 {
                NetworkMapServerStanding::Unreachable
            } else if live_count > 0 {
                if freshness == NetworkMapFreshness::Refreshing {
                    NetworkMapServerStanding::Refreshing
                } else {
                    NetworkMapServerStanding::Connected
                }
            } else if freshness == NetworkMapFreshness::Refreshing {
                NetworkMapServerStanding::Refreshing
            } else {
                NetworkMapServerStanding::Idle
            };

            if live_count > 0 {
                connected_count += 1;
            } else {
                idle_count += 1;
            }

            let node_detail = match standing {
                NetworkMapServerStanding::NeedsUpdate => "Needs update".to_owned(),
                NetworkMapServerStanding::Unreachable => "Unreachable".to_owned(),
                NetworkMapServerStanding::Refreshing => "Refreshing".to_owned(),
                NetworkMapServerStanding::Idle => "Idle".to_owned(),
                NetworkMapServerStanding::Connected => {
                    if live_count == 1 {
                        projected_connections
                            .first()
                            .map(|c| c.route_label.clone())
                            .unwrap_or_else(|| "Connected".to_owned())
                    } else {
                        format!("{live_count} live connections")
                    }
                }
            };

            let collapsed_summary = build_collapsed_summary(
                standing,
                &projected_connections,
                live_count,
                server.needs_update_note.as_deref(),
            );

            let collapsed_note = if let Some(ended) = projected_connections.iter().find(|c| {
                c.state == NetworkMapConnectionState::Ended && c.replacement_connection_id.is_some()
            }) {
                ended.recent_event.clone()
            } else if server.access_paused {
                Some("Access is paused on this server.".to_owned())
            } else {
                None
            };

            let last_check_summary = match server.snapshot.last_check_age_ms {
                Some(age_ms) => format!("Last checked {}", format_elapsed_age(age_ms)),
                None => "No recent check.".to_owned(),
            };
            let attempts: Vec<String> = server
                .snapshot
                .attempts
                .iter()
                .map(|a| a.label.clone())
                .collect();
            let diagnostic_note = server
                .diagnostic_note_override
                .clone()
                .or_else(|| server.snapshot.diagnostic_note());

            let default_connection_id = projected_connections
                .iter()
                .find(|c| c.state != NetworkMapConnectionState::Ended)
                .or_else(|| projected_connections.first())
                .map(|c| c.id.clone());

            let accessibility_label = format!(
                "{}, {}, {}, access {}",
                server.remote_name, node_detail, collapsed_summary, server.access_label
            );

            projected_servers.push(NetworkMapServer {
                id: server.fingerprint.clone(),
                remote: server.remote_name.clone(),
                name: server.remote_name.clone(),
                symbol_name: server_symbol_name(&server.remote_name).to_owned(),
                default_connection_id,
                edge_dashed: true,
                direction_label,
                standing,
                node_detail,
                collapsed_summary,
                collapsed_note,
                access_label: server.access_label.clone(),
                access_paused: server.access_paused,
                access_remedy: server.access_remedy.clone(),
                offered_ways: server.offered_ways.clone(),
                attempts,
                last_check_summary,
                diagnostic_note,
                connections: projected_connections,
                accessibility_label,
            });
        }

        let total_servers = projected_servers.len();
        let phone_node_detail = match total_servers {
            0 => "No paired servers".to_owned(),
            1 => "1 paired server".to_owned(),
            n => format!("{n} paired servers"),
        };
        let phone_summary = if total_servers == 0 {
            "No outgoing pairings".to_owned()
        } else if freshness == NetworkMapFreshness::Refreshing {
            let noun = if total_servers == 1 {
                "pairing"
            } else {
                "pairings"
            };
            format!("{total_servers} outgoing {noun}")
        } else {
            format!("{connected_count} connected, {idle_count} idle")
        };
        let phone_expanded_note = match freshness {
            NetworkMapFreshness::Fresh => {
                "Outgoing pairings and active connections observed directly by this iPhone."
                    .to_owned()
            }
            NetworkMapFreshness::Refreshing => {
                "Previous path readings expired on wake. Waiting for fresh observations from normal recovery."
                    .to_owned()
            }
        };
        let phone = NetworkMapPhone {
            id: THIS_IPHONE_NODE_ID.to_owned(),
            name: "This iPhone".to_owned(),
            node_detail: phone_node_detail.clone(),
            summary: phone_summary.clone(),
            expanded_note: phone_expanded_note,
            accessibility_label: format!("This iPhone, {phone_node_detail}, {phone_summary}"),
        };

        let freshness_banner = match freshness {
            NetworkMapFreshness::Fresh => None,
            NetworkMapFreshness::Refreshing => Some(
                "Refreshing network · Previous observations are stale. No backup confirmed."
                    .to_owned(),
            ),
        };

        NetworkMapSnapshot {
            revision: self.revision,
            freshness,
            freshness_banner,
            phone,
            servers: projected_servers,
            words: network_map_words(),
        }
    }
}

fn build_collapsed_summary(
    standing: NetworkMapServerStanding,
    connections: &[NetworkMapConnection],
    live_count: usize,
    needs_update_note: Option<&str>,
) -> String {
    if let Some(note) = needs_update_note {
        return note.to_owned();
    }
    if standing == NetworkMapServerStanding::Unreachable && live_count == 0 {
        return "Unreachable".to_owned();
    }
    let live: Vec<&NetworkMapConnection> = connections
        .iter()
        .filter(|c| c.state != NetworkMapConnectionState::Ended)
        .collect();
    if live.is_empty() {
        return match standing {
            NetworkMapServerStanding::Refreshing => "Refreshing".to_owned(),
            _ => "Paired · idle".to_owned(),
        };
    }
    if standing == NetworkMapServerStanding::Refreshing {
        let badges: Vec<&str> = live.iter().map(|c| c.badge.as_str()).collect();
        return if badges.len() == 1 {
            format!("{} · path unconfirmed", badges[0])
        } else {
            format!("{} · paths unconfirmed", badges.join(" and "))
        };
    }
    // Summarise multiple connections separately without inventing one path for the machine.
    let parts: Vec<String> = live
        .iter()
        .map(|conn| {
            if conn.has_ready_backup {
                format!("{} · {} + backup ready", conn.badge, conn.route_label)
            } else {
                format!("{} · {}", conn.badge, conn.route_label)
            }
        })
        .collect();
    parts.join("   ")
}

fn server_symbol_name(name: &str) -> &'static str {
    if name.to_ascii_lowercase().contains("laptop") {
        "laptopcomputer"
    } else {
        "desktopcomputer"
    }
}

#[allow(clippy::too_many_arguments)]
fn project_live_connection(
    conn: &LiveConnectionRecord,
    server_name: &str,
    badge: &str,
    direction_label: &str,
    freshness: NetworkMapFreshness,
    timeline: &[PresentedHistoryEvent],
    local_notes: &[String],
    announcement: Option<String>,
) -> NetworkMapConnection {
    let stale = freshness == NetworkMapFreshness::Refreshing;
    let state = if stale {
        NetworkMapConnectionState::Stale
    } else if conn.work_state == ConnectionWorkState::Draining {
        NetworkMapConnectionState::Draining
    } else {
        NetworkMapConnectionState::Active
    };
    let edge_dashed = state != NetworkMapConnectionState::Active;

    let route_label = if stale {
        "Stale".to_owned()
    } else {
        conn.primary_label()
    };

    let has_ready_backup = !stale && conn.ready_backups().next().is_some();

    let backup_label = if stale {
        "Path unconfirmed".to_owned()
    } else {
        conn.backup_summary_label()
    };

    let wire_title = format!("{badge} · {route_label}");
    let wire_subtitle = if stale {
        "Unconfirmed".to_owned()
    } else if has_ready_backup {
        let first_ready = conn.ready_backups().next();
        if first_ready.is_some_and(|b| b.kind.is_relay()) {
            "Relay backup ready".to_owned()
        } else {
            "Backup ready".to_owned()
        }
    } else if conn.work_state == ConnectionWorkState::Draining {
        "Draining".to_owned()
    } else {
        backup_label.clone()
    };

    let work_state_label = if stale {
        "Unconfirmed".to_owned()
    } else {
        conn.work_state.label().to_owned()
    };

    let recent_changes: Vec<String> = if !timeline.is_empty() {
        timeline.iter().rev().map(|e| e.summary.clone()).collect()
    } else {
        local_notes.iter().rev().cloned().collect()
    };
    let recent_event = if stale {
        Some("Previous path readings are stale. Waiting for fresh observations.".to_owned())
    } else {
        recent_changes.first().cloned()
    };

    let primary_path_detail = if stale {
        "Previous path readings expired on wake. No current readiness.".to_owned()
    } else if let Some(primary) = &conn.primary {
        match primary.last_response_age_ms {
            Some(age_ms) => format!(
                "{} · last response {}",
                primary.label(),
                format_elapsed_age(age_ms)
            ),
            None => primary.label(),
        }
    } else {
        "Primary path unknown.".to_owned()
    };

    let relay_legs = if stale {
        Vec::new()
    } else if let Some(primary) = &conn.primary {
        match primary.relay_leg_labels(badge) {
            Some((local, far)) => vec![local, far],
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let backup_details = if stale {
        vec!["Previous backup readiness expired on wake. Awaiting fresh validation.".to_owned()]
    } else if conn.backups.is_empty() {
        vec![backup_label.clone()]
    } else {
        conn.backups
            .iter()
            .map(|backup| {
                let mut line = format!("{} · {}", backup.label(), backup.state.label());
                if let Some(age_ms) = backup.last_validation_age_ms {
                    line.push_str(&format!(" · validated {}", format_elapsed_age(age_ms)));
                }
                if backup.is_ready() && backup.kind == ServingPathKind::RelayQuic {
                    line.push_str(&format!(". {BACKUP_COST}"));
                }
                line
            })
            .collect()
    };

    let missing_evidence: Vec<String> = conn
        .missing_evidence
        .iter()
        .map(|evidence| evidence.label().to_owned())
        .collect();

    let accessibility_label = format!(
        "{server_name}, connection {badge}, {route_label}, {backup_label}, {work_state_label}"
    );

    NetworkMapConnection {
        id: conn.connection_id.clone(),
        badge: badge.to_owned(),
        inspector_title: format!("{server_name} · {badge}"),
        state,
        edge_dashed,
        edge_muted: false,
        has_ready_backup,
        route_label,
        wire_title,
        wire_subtitle,
        backup_label,
        work_state_label,
        direction_label: direction_label.to_owned(),
        recent_event,
        recent_changes,
        primary_path_detail,
        relay_legs,
        backup_details,
        replacement_connection_id: None,
        replacement_action_label: None,
        missing_evidence,
        accessibility_label,
        accessibility_announcement: announcement,
    }
}

fn project_ended_connection(
    ended: &RetainedEndedConnection,
    server_name: &str,
    replacement_badge: Option<&str>,
    direction_label: &str,
    announcement: Option<String>,
) -> NetworkMapConnection {
    let backup_label = match replacement_badge {
        Some(rep) => format!("Replaced by {rep}"),
        None => "Connection ended".to_owned(),
    };
    let replacement_action_label = replacement_badge.map(|rep| format!("Inspect {rep}"));
    let primary_path_detail = match replacement_badge {
        Some(rep) => format!(
            "Ended after using {}. Select {rep} for the replacement connection.",
            ended.last_primary_label
        ),
        None => format!("Ended after using {}.", ended.last_primary_label),
    };
    let accessibility_label = format!(
        "{server_name}, connection {}, ended, {backup_label}",
        ended.badge
    );

    NetworkMapConnection {
        id: ended.id.clone(),
        badge: ended.badge.clone(),
        inspector_title: format!("{server_name} · {}", ended.badge),
        state: NetworkMapConnectionState::Ended,
        edge_dashed: true,
        edge_muted: true,
        has_ready_backup: false,
        route_label: "Ended".to_owned(),
        wire_title: format!("{} · Ended", ended.badge),
        wire_subtitle: backup_label.clone(),
        backup_label,
        work_state_label: "Ended".to_owned(),
        direction_label: direction_label.to_owned(),
        recent_event: Some(ended.recent_event.clone()),
        recent_changes: ended.recent_changes.iter().rev().cloned().collect(),
        primary_path_detail,
        relay_legs: Vec::new(),
        backup_details: Vec::new(),
        replacement_connection_id: ended.replacement_connection_id.clone(),
        replacement_action_label,
        missing_evidence: Vec::new(),
        accessibility_label,
        accessibility_announcement: announcement,
    }
}

/// Formats one offered way into a concise human-readable line.
pub(crate) fn format_offered_way(way: &Way) -> String {
    match way {
        Way::Direct(address) => address.to_string(),
        Way::Hostname { host, port } => format!("{host}:{port}"),
        Way::Relay(address) => format!("Relay · {address}"),
        Way::Wsl { port } => format!("WSL · port {port}"),
        Way::Unknown => "Unrecognised way".to_owned(),
    }
}

/// Formats access standing for a paired server from its stored `Remote`.
pub(crate) fn remote_access_fields(remote: &Remote) -> (String, bool, Option<String>) {
    let access = RemoteAccess::of(remote);
    let paused = access.barred() == Some(Barred::Paused);
    let label = if paused {
        "Access paused".to_owned()
    } else {
        access
            .summary()
            .unwrap_or_else(|| "Access unknown".to_owned())
    };
    let remedy = paused.then(|| PAUSED_ACCESS_REMEDY.to_owned());
    (label, paused, remedy)
}

/// Shared device-wide passive network map tracker owned by `ThinClient`.
///
/// Multiple windows watching `watch_network_map` share this single passive
/// observation stream; opening the map starts no network work and adds no
/// viewing demand.
pub(crate) struct NetworkMapTracker {
    state: Mutex<TrackerInner>,
    shown: watch::Sender<NetworkMapSnapshot>,
}

struct TrackerInner {
    projector: NetworkMapProjector,
    freshness: NetworkMapFreshness,
    /// Minimum `Redeemer::connectivity_changes()` sequence required to clear
    /// `Refreshing` back to `Fresh` after a wake or genuine foreground return.
    awaiting_connectivity_seq_after: Option<u64>,
}

impl NetworkMapTracker {
    pub(crate) fn new() -> Self {
        let mut projector = NetworkMapProjector::new();
        let initial = projector.project(&[], &[], NetworkMapFreshness::Fresh);
        let (shown, _) = watch::channel(initial);
        Self {
            state: Mutex::new(TrackerInner {
                projector,
                freshness: NetworkMapFreshness::Fresh,
                awaiting_connectivity_seq_after: None,
            }),
            shown,
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<NetworkMapSnapshot> {
        self.shown.subscribe()
    }

    /// Marks local observations stale (e.g. on wake or genuine foreground
    /// return) and publishes immediately so no old backup reads as ready while
    /// awaiting fresh post-wake transport evidence (`connectivity_seq` >
    /// `pre_wake_connectivity_seq`).
    pub(crate) fn mark_refreshing(
        &self,
        pre_wake_connectivity_seq: u64,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
    ) {
        let snapshot = {
            let mut inner = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            inner.freshness = NetworkMapFreshness::Refreshing;
            inner.awaiting_connectivity_seq_after = Some(pre_wake_connectivity_seq);
            inner
                .projector
                .project(servers, live_connections, NetworkMapFreshness::Refreshing)
        };
        self.shown.send_replace(snapshot);
    }

    /// Projects fresh passive observations on initial open or after genuine
    /// post-wake transport observation evidence arrives (`connectivity_seq`
    /// strictly newer than the pre-wake sequence).
    pub(crate) fn refresh_on_connectivity_change(
        &self,
        connectivity_seq: u64,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
    ) {
        let snapshot = {
            let mut inner = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if let Some(pre_wake) = inner.awaiting_connectivity_seq_after {
                if connectivity_seq > pre_wake {
                    inner.freshness = NetworkMapFreshness::Fresh;
                    inner.awaiting_connectivity_seq_after = None;
                }
            } else {
                inner.freshness = NetworkMapFreshness::Fresh;
            }
            let freshness = inner.freshness;
            inner
                .projector
                .project(servers, live_connections, freshness)
        };
        self.shown.send_replace(snapshot);
    }

    /// Re-projects using the current freshness standing (used when pairings
    /// or listing re-renders change without fresh post-wake transport
    /// evidence). Never clears `Refreshing` back to `Fresh`.
    pub(crate) fn refresh_preserving_freshness(
        &self,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
    ) {
        let snapshot = {
            let mut inner = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let freshness = inner.freshness;
            inner
                .projector
                .project(servers, live_connections, freshness)
        };
        self.shown.send_replace(snapshot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_input(fp: &str, name: &str) -> ServerProjectionInput {
        let snapshot = RemoteConnectivitySnapshot {
            remote: name.to_owned(),
            ..RemoteConnectivitySnapshot::default()
        };
        ServerProjectionInput {
            fingerprint: fp.to_owned(),
            remote_name: name.to_owned(),
            access_label: "Full".to_owned(),
            access_paused: false,
            access_remedy: None,
            unreachable: false,
            needs_update_note: None,
            offered_ways: vec![
                "192.168.1.20:7791".to_owned(),
                "Relay · west.example".to_owned(),
            ],
            diagnostic_note_override: None,
            snapshot,
        }
    }

    fn live_conn(
        id: &str,
        fp: &str,
        primary_id: &str,
        kind: ServingPathKind,
        backups: Vec<BackupPathObservation>,
    ) -> LiveConnectionRecord {
        LiveConnectionRecord {
            connection_id: id.to_owned(),
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: fp.to_owned(),
            remote_alias: None,
            peer_id: None,
            primary: Some(PathInstance {
                path_id: primary_id.to_owned(),
                kind,
                this_device_carrier: kind.is_relay().then_some(RelayLegCarrier::Udp),
                remote_carrier: None,
                last_response_age_ms: Some(1_000),
                latency: shaman_protocol::PathLatencyReading::Unavailable,
                loss: shaman_protocol::PathLossReading::Unavailable,
                traffic_counters: None,
                tailscale_match: None,
            }),
            backups,
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::CarryingWork,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        }
    }

    #[test]
    fn backup_promotion_keeps_a_selected_and_leaves_b_direct() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");
        let scratch = server_input("fp-scratch", "scratch");

        let start = projector.project(
            &[studio.clone(), scratch.clone()],
            &[
                live_conn(
                    "conn-a",
                    "fp-studio",
                    "path-wifi",
                    ServingPathKind::DirectQuic,
                    vec![BackupPathObservation::ready(
                        "path-relay",
                        ServingPathKind::RelayQuic,
                    )],
                ),
                live_conn(
                    "conn-b",
                    "fp-studio",
                    "path-tcp",
                    ServingPathKind::DirectTcp,
                    vec![],
                ),
            ],
            NetworkMapFreshness::Fresh,
        );

        assert_eq!(start.phone.summary, "1 connected, 1 idle");
        assert_eq!(start.servers.len(), 2);
        let s_start = &start.servers[0];
        assert_eq!(s_start.connections.len(), 2);
        assert_eq!(s_start.connections[0].id, "conn-a");
        assert_eq!(s_start.connections[0].badge, "A");
        assert_eq!(s_start.connections[0].route_label, "Direct · QUIC");
        assert!(s_start.connections[0].has_ready_backup);
        assert_eq!(s_start.connections[1].id, "conn-b");
        assert_eq!(s_start.connections[1].badge, "B");
        assert_eq!(s_start.connections[1].route_label, "Direct · TCP");
        assert!(!s_start.connections[1].has_ready_backup);
        assert_eq!(start.servers[1].standing, NetworkMapServerStanding::Idle);
        assert_eq!(start.servers[1].collapsed_summary, "Paired · idle");

        // Promote A's validated relay backup atomically; B remains direct.
        let handoff = projector.project(
            &[studio.clone(), scratch.clone()],
            &[
                live_conn(
                    "conn-a",
                    "fp-studio",
                    "path-relay",
                    ServingPathKind::RelayQuic,
                    vec![],
                ),
                live_conn(
                    "conn-b",
                    "fp-studio",
                    "path-tcp",
                    ServingPathKind::DirectTcp,
                    vec![],
                ),
            ],
            NetworkMapFreshness::Fresh,
        );

        let s_handoff = &handoff.servers[0];
        assert_eq!(s_handoff.connections[0].id, "conn-a");
        assert_eq!(s_handoff.connections[0].badge, "A");
        assert_eq!(
            s_handoff.connections[0].route_label,
            "Relay · QUIC · UDP on this device"
        );
        assert!(!s_handoff.connections[0].has_ready_backup);
        assert_eq!(s_handoff.connections[0].backup_label, "No backup");
        assert!(
            s_handoff.connections[0]
                .recent_event
                .as_deref()
                .is_some_and(|e| e.contains("Same connection"))
        );
        assert_eq!(s_handoff.connections[1].id, "conn-b");
        assert_eq!(s_handoff.connections[1].route_label, "Direct · TCP");
    }

    #[test]
    fn ended_a_stays_separate_from_replacement_c() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");

        let _ = projector.project(
            std::slice::from_ref(&studio),
            &[
                live_conn(
                    "conn-a",
                    "fp-studio",
                    "path-relay",
                    ServingPathKind::RelayQuic,
                    vec![],
                ),
                live_conn(
                    "conn-b",
                    "fp-studio",
                    "path-tcp",
                    ServingPathKind::DirectTcp,
                    vec![],
                ),
            ],
            NetworkMapFreshness::Fresh,
        );

        // A ends and C opens with explicit replacement evidence; B stays untouched.
        let mut replacements = HashMap::new();
        replacements.insert("conn-a".to_owned(), "conn-c".to_owned());
        let replaced = projector.project_with_replacements(
            std::slice::from_ref(&studio),
            &[
                live_conn(
                    "conn-c",
                    "fp-studio",
                    "path-relay-2",
                    ServingPathKind::RelayHttp2WebSocket,
                    vec![],
                ),
                live_conn(
                    "conn-b",
                    "fp-studio",
                    "path-tcp",
                    ServingPathKind::DirectTcp,
                    vec![],
                ),
            ],
            NetworkMapFreshness::Fresh,
            &replacements,
        );

        let conns = &replaced.servers[0].connections;
        assert_eq!(conns.len(), 3);
        let conn_b = conns.iter().find(|c| c.id == "conn-b").unwrap();
        let conn_c = conns.iter().find(|c| c.id == "conn-c").unwrap();
        let conn_a = conns.iter().find(|c| c.id == "conn-a").unwrap();

        assert_eq!(conn_b.badge, "B");
        assert_eq!(conn_b.state, NetworkMapConnectionState::Active);

        assert_eq!(conn_c.badge, "C");
        assert_eq!(conn_c.state, NetworkMapConnectionState::Active);

        assert_eq!(conn_a.badge, "A");
        assert_eq!(conn_a.state, NetworkMapConnectionState::Ended);
        assert!(conn_a.edge_dashed);
        assert!(conn_a.edge_muted);
        assert_eq!(conn_a.backup_label, "Replaced by C");
        assert_eq!(conn_a.replacement_connection_id.as_deref(), Some("conn-c"));
        assert_eq!(
            conn_a.replacement_action_label.as_deref(),
            Some("Inspect C")
        );
        assert_eq!(conn_a.inspector_title, "Studio · A");
    }

    #[test]
    fn unrelated_new_connection_never_fabricates_replacement_link() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");

        let _ = projector.project(
            std::slice::from_ref(&studio),
            &[live_conn(
                "conn-a",
                "fp-studio",
                "path-wifi",
                ServingPathKind::DirectQuic,
                vec![],
            )],
            NetworkMapFreshness::Fresh,
        );

        let next = projector.project(
            std::slice::from_ref(&studio),
            &[live_conn(
                "conn-d",
                "fp-studio",
                "path-tcp",
                ServingPathKind::DirectTcp,
                vec![],
            )],
            NetworkMapFreshness::Fresh,
        );

        let conn_a = next.servers[0]
            .connections
            .iter()
            .find(|c| c.id == "conn-a")
            .unwrap();
        assert_eq!(conn_a.state, NetworkMapConnectionState::Ended);
        assert_eq!(conn_a.replacement_connection_id, None);
        assert_eq!(conn_a.backup_label, "Connection ended");
    }

    #[test]
    fn backup_promotion_matches_by_path_id_and_records_during_refreshing() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");

        let _ = projector.project(
            std::slice::from_ref(&studio),
            &[live_conn(
                "conn-a",
                "fp-studio",
                "path-wifi",
                ServingPathKind::DirectQuic,
                vec![BackupPathObservation::ready(
                    "path-relay-backup",
                    ServingPathKind::RelayQuic,
                )],
            )],
            NetworkMapFreshness::Fresh,
        );

        let during_refresh = projector.project(
            std::slice::from_ref(&studio),
            &[live_conn(
                "conn-a",
                "fp-studio",
                "path-relay-other",
                ServingPathKind::RelayQuic,
                vec![],
            )],
            NetworkMapFreshness::Refreshing,
        );
        let conn_a = &during_refresh.servers[0].connections[0];
        assert!(
            conn_a
                .recent_changes
                .iter()
                .any(|line| line.contains("changed from") && !line.contains("backup"))
        );
    }

    #[test]
    fn tracker_holds_refreshing_across_listing_rerenders_until_fresh_connectivity_seq() {
        let tracker = NetworkMapTracker::new();
        let studio = server_input("fp-studio", "Studio");
        let conn = live_conn(
            "conn-a",
            "fp-studio",
            "path-wifi",
            ServingPathKind::DirectQuic,
            vec![BackupPathObservation::ready(
                "path-relay",
                ServingPathKind::RelayQuic,
            )],
        );

        tracker.refresh_on_connectivity_change(
            10,
            std::slice::from_ref(&studio),
            std::slice::from_ref(&conn),
        );
        assert_eq!(
            tracker.subscribe().borrow().freshness,
            NetworkMapFreshness::Fresh
        );

        tracker.mark_refreshing(
            10,
            std::slice::from_ref(&studio),
            std::slice::from_ref(&conn),
        );
        assert_eq!(
            tracker.subscribe().borrow().freshness,
            NetworkMapFreshness::Refreshing
        );

        tracker.refresh_preserving_freshness(
            std::slice::from_ref(&studio),
            std::slice::from_ref(&conn),
        );
        assert_eq!(
            tracker.subscribe().borrow().freshness,
            NetworkMapFreshness::Refreshing
        );
        tracker.refresh_on_connectivity_change(
            10,
            std::slice::from_ref(&studio),
            std::slice::from_ref(&conn),
        );
        assert_eq!(
            tracker.subscribe().borrow().freshness,
            NetworkMapFreshness::Refreshing
        );

        tracker.refresh_on_connectivity_change(
            11,
            std::slice::from_ref(&studio),
            std::slice::from_ref(&conn),
        );
        assert_eq!(
            tracker.subscribe().borrow().freshness,
            NetworkMapFreshness::Fresh
        );
    }

    #[test]
    fn refreshing_marks_observations_stale_and_withdraws_backup_readiness() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");

        let stale = projector.project(
            &[studio],
            &[live_conn(
                "conn-a",
                "fp-studio",
                "path-wifi",
                ServingPathKind::DirectQuic,
                vec![BackupPathObservation::ready(
                    "path-relay",
                    ServingPathKind::RelayQuic,
                )],
            )],
            NetworkMapFreshness::Refreshing,
        );

        assert_eq!(stale.freshness, NetworkMapFreshness::Refreshing);
        assert!(stale.freshness_banner.is_some());
        let conn_a = &stale.servers[0].connections[0];
        assert_eq!(conn_a.state, NetworkMapConnectionState::Stale);
        assert!(!conn_a.has_ready_backup);
        assert_eq!(conn_a.route_label, "Stale");
        assert_eq!(conn_a.backup_label, "Path unconfirmed");
    }

    #[test]
    fn words_never_mention_version_or_floor() {
        let words = network_map_words();
        for text in [
            &words.title,
            &words.open_from_device_label,
            &words.open_from_server_label,
            &words.empty_servers_message,
            &words.no_attempts_message,
            &words.no_recent_changes_message,
        ] {
            let lower = text.to_ascii_lowercase();
            assert!(!lower.contains("version"), "leaked version: {text}");
            assert!(!lower.contains("floor"), "leaked floor: {text}");
        }
    }
}
