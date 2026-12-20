//! Phone-centred network map projection and passive observation tracker
//! (Spec #1276 Phase 4, #1251, #1252, #1275, #1301, #1302).
//!
//! Reads only existing local thin-client observations (`Redeemer` live
//! outgoing connections, passive per-remote connectivity snapshots, memory-only
//! Bonjour discovery groups, stored pairings, and access grants). Opening or
//! watching the map never initiates probes, dials, discovery, permission
//! prompts, recovery, or active viewing demand, and never changes any window's
//! outlook or open session.
//!
//! Privacy invariants:
//! - Default snapshots never include raw IP addresses, technical hostnames,
//!   relay URLs, or OS interface names (such as `en0`). Offered ways appear
//!   only as non-identifying categories until explicitly revealed on demand.
//! - Sensitive technical details are materialized only via
//!   `sensitive_details` and are released automatically by the UI on leaving
//!   inspection.
//! - User-initiated redacted diagnostic copies use the strict `#1252` / `#1283`
//!   allowlist even while sensitive details are revealed.
//! - Local Tailscale peer status is never reported on iPhone.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use shaman_client_model::{
    connectivity::{
        BACKUP_COST, CHECK_CONNECTIVITY_LABEL, COPIED_DIAGNOSTICS_LABEL, COPY_DIAGNOSTICS_LABEL,
        ExplicitCheckOutcome, ExplicitCheckStanding, HIDE_NETWORK_DETAILS_LABEL,
        LOCAL_NETWORK_PERMISSION_REMEDY, OfferedWayCategory, PAUSED_ACCESS_REMEDY,
        PresentedHistoryEvent, RedactedAccessCategory, RedactedDiagnosticsConnection,
        RedactedDiagnosticsInput, RedactedDiagnosticsScope, SHOW_NETWORK_DETAILS_LABEL,
        connection_timeline, format_redacted_diagnostics,
    },
    remote_access::{Barred, RemoteAccess},
};
use shaman_protocol::{
    BackupEvidence, BackupPathObservation, BackupPathState, ConnectionDirection,
    ConnectionWorkState, DisclosedDirection, LiveConnectionRecord, LocalDiscoveryAssociation,
    LocalDiscoveryInterfaceGroup, LocalDiscoveryInterfaceKind, LocalDiscoverySnapshot,
    LocalDiscoveryStanding, PathInstance, PathLatencyReading, PathLossReading, RelayLegCarrier,
    Remote, RemoteConnectivitySnapshot, RemoteNetworkTopologySnapshot, ServingPathKind,
    TrafficRateReading, TrafficRateSampler, Way, format_elapsed_age,
};
use tokio::sync::{Notify, watch};

use crate::network_map_remote::{
    LocalConnectionReconciliation, NetworkMapAttributedAccount, NetworkMapRelatedMachine,
    NetworkMapRemoteMachine, NetworkMapRemoteRelationship, NetworkMapRemoteReportInput,
    NetworkMapReporterCoverage, NetworkMapReporterCoverageInput, REMOTE_DETAILS_HEADING,
    project_remote_topology, redacted_diagnostics_for_remote_machine,
    snapshot_from_uniffi_remote_inputs,
};

/// Stable node identifier for this iPhone at the centre of the map.
pub const THIS_IPHONE_NODE_ID: &str = "this-iphone";

/// Minimum interval between routine measurement-only network map updates while
/// Low Data Mode (`NWPath.isConstrained`) is active (`#1251`, `#1304`).
/// Topology changes, handoffs, replacements, withdrawals, and coverage updates
/// are always delivered immediately without throttling.
pub const DEFAULT_LOW_DATA_MEASUREMENT_MIN_INTERVAL: Duration = Duration::from_secs(10);

/// Maximum ended connections retained in memory per paired server so ended
/// connections stay inspectable alongside replacements without unbounded
/// growth.
const MAX_ENDED_PER_REMOTE: usize = 8;

/// Freshness of the local network observations shown on the iPhone map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapFreshness {
    /// Current passive local observations from this iPhone's core.
    Fresh,
    /// Genuine foreground return or wake invalidated previous local path,
    /// measurement, discovery, and backup readings; awaiting fresh
    /// observations from normal recovery.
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

/// Passive standing of local Bonjour discovery on this iPhone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapDiscoveryStanding {
    /// Local network permission is allowed and Bonjour observations are active.
    Active,
    /// Local discovery is idle or has no current matched announcements.
    Idle,
    /// iOS confirmed local network access is denied; show Settings link.
    Denied,
    /// Discovery evidence is currently unavailable (e.g. offline or refreshing).
    Unavailable,
}

/// Banner shown when iOS confirms local network / Bonjour access is denied.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapDiscoveryBanner {
    pub title: String,
    pub message: String,
    pub settings_label: String,
    pub accessibility_label: String,
}

/// One paired server currently matched by Bonjour on a receiving interface.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapDiscoveryMember {
    pub server_id: String,
    pub server_name: String,
    pub age_label: String,
    /// Present when this discovered server currently carries an active path
    /// (for example over a relay, showing that Bonjour discovery does not
    /// imply direct transport).
    pub path_note: Option<String>,
    pub uses_relay: bool,
    pub accessibility_label: String,
}

/// One receiving-interface group of current Bonjour matches observed by this
/// iPhone (`#1275`, `#1302`). Never carries raw OS interface names (`en0`) by
/// default; those are revealed only on demand via `sensitive_details`.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapDiscoveryGroup {
    pub id: String,
    pub title: String,
    pub badge: String,
    pub observer_label: String,
    pub age_label: String,
    pub limits_note: String,
    pub member_ids: Vec<String>,
    pub members: Vec<NetworkMapDiscoveryMember>,
    pub has_sensitive_details: bool,
    pub accessibility_label: String,
}

/// One redacted timeline item shown in "Recent changes" (`#1252`, `#1281`,
/// `#1302`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapHistoryEvent {
    pub sequence: u64,
    pub summary: String,
    pub explanation: String,
}

/// Sensitive technical network details materialized strictly on demand when
/// the reader taps "Show network details" and released automatically when
/// leaving inspection (`#1251`, `#1283`, `#1302`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapSensitiveDetails {
    pub heading: String,
    pub offered_ways: Vec<String>,
    pub discovery_interfaces: Vec<String>,
    pub empty_message: Option<String>,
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
    pub measurements_heading: String,
    pub latency_label: String,
    pub packet_loss_label: String,
    pub traffic_label: String,
    pub traffic_note: String,
    pub recent_changes_heading: String,
    pub offered_ways_heading: String,
    pub offered_ways_note: String,
    pub attempts_heading: String,
    pub explicit_check_heading: String,
    pub check_connectivity_label: String,
    pub recovery_heading: String,
    pub evidence_limitations_heading: String,
    pub show_network_details_label: String,
    pub hide_network_details_label: String,
    pub copy_diagnostics_label: String,
    pub copied_diagnostics_label: String,
    pub discovery_heading: String,
    pub discovery_observer_label: String,
    pub discovery_age_label: String,
    pub discovery_limits_label: String,
    pub discovery_members_heading: String,
    pub discovery_interface_label: String,
    pub access_label: String,
    pub empty_servers_message: String,
    pub no_attempts_message: String,
    pub no_recent_changes_message: String,
    pub local_observations_heading: String,
    pub ended_connection_badge: String,
    pub coverage_heading: String,
    pub discovered_machines_heading: String,
    pub reported_connections_heading: String,
    pub reported_by_heading: String,
    pub attributed_accounts_heading: String,
    pub remote_observations_heading: String,
    pub remote_addresses_heading: String,
    pub remote_interfaces_heading: String,
    pub loading_details_label: String,
    pub remote_details_heading: String,
    pub selection_removed_announcement: String,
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
        measurements_heading: "Measurements".to_owned(),
        latency_label: "Round-trip time".to_owned(),
        packet_loss_label: "Estimated packet loss".to_owned(),
        traffic_label: "Local transport traffic".to_owned(),
        traffic_note: "Transport bytes per second observed locally. Control packets can contribute; does not indicate session activity.".to_owned(),
        recent_changes_heading: "Recent changes".to_owned(),
        offered_ways_heading: "Offered ways".to_owned(),
        offered_ways_note: "Saved ways this server offered. Offered ways are not active paths."
            .to_owned(),
        attempts_heading: "Attempts".to_owned(),
        explicit_check_heading: "Explicit check".to_owned(),
        check_connectivity_label: CHECK_CONNECTIVITY_LABEL.to_owned(),
        recovery_heading: "Recovery".to_owned(),
        evidence_limitations_heading: "Evidence limits".to_owned(),
        show_network_details_label: SHOW_NETWORK_DETAILS_LABEL.to_owned(),
        hide_network_details_label: HIDE_NETWORK_DETAILS_LABEL.to_owned(),
        copy_diagnostics_label: COPY_DIAGNOSTICS_LABEL.to_owned(),
        copied_diagnostics_label: COPIED_DIAGNOSTICS_LABEL.to_owned(),
        discovery_heading: "Local network discovery".to_owned(),
        discovery_observer_label: "Observer".to_owned(),
        discovery_age_label: "Evidence age".to_owned(),
        discovery_limits_label: "Limits".to_owned(),
        discovery_members_heading: "Matched on this interface".to_owned(),
        discovery_interface_label: "Receiving interface".to_owned(),
        access_label: "Access".to_owned(),
        empty_servers_message: "No paired servers yet.".to_owned(),
        no_attempts_message: "No attempt in progress.".to_owned(),
        no_recent_changes_message: "No recent changes recorded.".to_owned(),
        local_observations_heading: "Observed by this iPhone".to_owned(),
        ended_connection_badge: "Ended".to_owned(),
        coverage_heading: "Server coverage".to_owned(),
        discovered_machines_heading: "Discovered through servers".to_owned(),
        reported_connections_heading: "Reported connections".to_owned(),
        reported_by_heading: "Reported by".to_owned(),
        attributed_accounts_heading: "Endpoint reports".to_owned(),
        remote_observations_heading: "Desktop network observations".to_owned(),
        remote_addresses_heading: "Available addresses".to_owned(),
        remote_interfaces_heading: "Observed interfaces".to_owned(),
        loading_details_label: "Loading network details…".to_owned(),
        remote_details_heading: REMOTE_DETAILS_HEADING.to_owned(),
        selection_removed_announcement: "Selection no longer available. Returned to This iPhone."
            .to_owned(),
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
    /// Measured smoothed latency shown on half-height connection cards when
    /// available (`None` when awaiting, unavailable, or stale).
    pub latency_badge: Option<String>,
    /// Core-resolved trailing status label on the connection card (measured
    /// latency when available, otherwise the connection's work state) so Swift
    /// never folds between fields.
    pub card_status_label: String,
    /// Full end-to-end round-trip time reading shown in expanded measurements.
    pub primary_latency_label: String,
    /// Local rolling 30-second estimated packet loss (expanded details only).
    pub primary_loss_label: String,
    /// Local transport send/receive byte rates (expanded details only).
    pub traffic_rate_label: String,
    pub recent_event: Option<String>,
    pub recent_changes: Vec<String>,
    pub history_events: Vec<NetworkMapHistoryEvent>,
    pub primary_path_detail: String,
    pub relay_legs: Vec<String>,
    pub backup_details: Vec<String>,
    pub replacement_connection_id: Option<String>,
    pub replacement_action_label: Option<String>,
    pub missing_evidence: Vec<String>,
    pub evidence_limitations: Vec<String>,
    pub accessibility_label: String,
    pub accessibility_announcement: Option<String>,
    pub reconciliation_badge: Option<String>,
    pub reconciliation_summary: Option<String>,
    pub reconciliation_note: Option<String>,
    pub attributed_accounts: Vec<NetworkMapAttributedAccount>,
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
    /// Safe non-identifying category summary of saved offered ways (never raw
    /// IP addresses, technical hostnames, or relay URLs).
    pub offered_ways_summary: String,
    pub attempts: Vec<String>,
    /// Core-owned eligibility flag: explicit connectivity checks are permitted
    /// only on this phone's outgoing pairings.
    pub can_check_connectivity: bool,
    pub is_checking_connectivity: bool,
    /// Standing of explicit connectivity checks, strictly separate from live
    /// paths.
    pub check_standing_label: String,
    /// Typed recovery / fallback note, distinct from attempts and checks.
    pub recovery_note: Option<String>,
    /// Pairing-level redacted history events (for idle/unconnected servers or
    /// pairing-level transitions).
    pub history_events: Vec<NetworkMapHistoryEvent>,
    /// Non-identifying Bonjour discovery labels where currently matched (e.g.
    /// `"Wi-Fi · seen 4s ago"`).
    pub discovery_group_labels: Vec<String>,
    /// Explains missing, unsupported, stale, or permission-limited evidence.
    pub evidence_limitations: Vec<String>,
    /// True when tapping "Show network details" has permitted technical
    /// details to reveal on demand.
    pub has_sensitive_details: bool,
    pub connections: Vec<NetworkMapConnection>,
    pub remote_relationships: Vec<NetworkMapRemoteRelationship>,
    pub related_machines: Vec<NetworkMapRelatedMachine>,
    pub unmatched_accounts_note: Option<String>,
    pub accessibility_label: String,
}

/// Complete, revisioned snapshot of this iPhone's network map.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapSnapshot {
    pub revision: u64,
    pub freshness: NetworkMapFreshness,
    pub freshness_banner: Option<String>,
    pub low_data_mode: bool,
    pub low_data_banner: Option<String>,
    pub discovery_standing: NetworkMapDiscoveryStanding,
    pub discovery_banner: Option<NetworkMapDiscoveryBanner>,
    pub discovery_groups: Vec<NetworkMapDiscoveryGroup>,
    pub phone: NetworkMapPhone,
    pub servers: Vec<NetworkMapServer>,
    pub coverage_summary: String,
    pub coverage_note: String,
    pub coverage: Vec<NetworkMapReporterCoverage>,
    pub remote_machines: Vec<NetworkMapRemoteMachine>,
    pub remote_relationships: Vec<NetworkMapRemoteRelationship>,
    pub live_remote_detail_target_ids: Vec<String>,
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
    pub access_category: RedactedAccessCategory,
    pub access_paused: bool,
    pub access_remedy: Option<String>,
    pub unreachable: bool,
    pub needs_update_note: Option<String>,
    pub offered_way_categories: Vec<OfferedWayCategory>,
    /// Sensitive raw offered way strings, kept strictly out of default
    /// snapshots and materialized only on demand via `sensitive_details`.
    pub raw_offered_ways: Vec<String>,
    pub check_standing: ExplicitCheckStanding,
    pub diagnostic_note_override: Option<String>,
    pub snapshot: RemoteConnectivitySnapshot,
}

/// Neutral UniFFI explicit check outcome for projecting raw observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapCheckOutcome {
    Reachable,
    Recorded,
    Unavailable,
    WrongPin,
    Revoked,
    NeedsRemoteUpdate,
    NeedsLocalUpdate,
    TimedOut,
    Failed,
}

impl From<NetworkMapCheckOutcome> for ExplicitCheckOutcome {
    fn from(outcome: NetworkMapCheckOutcome) -> Self {
        match outcome {
            NetworkMapCheckOutcome::Reachable => Self::Reachable,
            NetworkMapCheckOutcome::Recorded => Self::Recorded,
            NetworkMapCheckOutcome::Unavailable => Self::Unavailable {
                reason: None,
                wrong_pin: false,
            },
            NetworkMapCheckOutcome::WrongPin => Self::Unavailable {
                reason: None,
                wrong_pin: true,
            },
            NetworkMapCheckOutcome::Revoked => Self::Revoked,
            NetworkMapCheckOutcome::NeedsRemoteUpdate => Self::NeedsRemoteUpdate,
            NetworkMapCheckOutcome::NeedsLocalUpdate => Self::NeedsLocalUpdate,
            NetworkMapCheckOutcome::TimedOut => Self::TimedOut,
            NetworkMapCheckOutcome::Failed => Self::Failed,
        }
    }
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
    pub is_checking: bool,
    pub last_check_outcome: Option<NetworkMapCheckOutcome>,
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
    pub latency_ms: Option<u64>,
    pub latency_age_ms: Option<u64>,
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
    pub primary_latency_ms: Option<u64>,
    pub primary_latency_age_ms: Option<u64>,
    pub primary_latency_awaiting: bool,
    pub primary_loss_sent_packets: Option<u64>,
    pub primary_loss_lost_packets: Option<u64>,
    pub traffic_send_bytes_per_sec: Option<u64>,
    pub traffic_recv_bytes_per_sec: Option<u64>,
    pub traffic_awaiting: bool,
    pub backups: Vec<NetworkMapBackupObservation>,
    pub backup_evidence_complete: bool,
    pub carrying_work: bool,
    pub draining: bool,
    /// Explicit connection ID that this new connection replaced, where
    /// replacement evidence exists (never inferred from timing alone).
    pub replacement_of: Option<String>,
}

/// Neutral UniFFI Bonjour discovery member observation input.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapDiscoveryMemberInput {
    pub fingerprint: String,
    pub age_ms: u64,
}

/// Neutral UniFFI receiving-interface Bonjour group input.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapDiscoveryGroupInput {
    pub interface_index: u32,
    pub interface_name: String,
    pub interface_description: Option<String>,
    pub browse_generation: u64,
    pub freshest_age_ms: u64,
    pub members: Vec<NetworkMapDiscoveryMemberInput>,
}

/// Neutral UniFFI local Bonjour discovery observation input.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapDiscoveryObservation {
    pub standing: NetworkMapDiscoveryStanding,
    pub browse_generation: u64,
    pub groups: Vec<NetworkMapDiscoveryGroupInput>,
}

/// Stateful neutral projector exposed over UniFFI so callers can project
/// coherent sequences of raw observations (handoffs, replacements, wake/stale,
/// Bonjour discovery, measurements, on-demand sensitive details, and redacted
/// diagnostics) through the exact same Rust logic used by the live core.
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

    pub fn set_low_data_mode(&self, enabled: bool) {
        self.projector
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .set_low_data_mode(enabled);
    }

    pub fn project(
        &self,
        servers: Vec<NetworkMapServerObservation>,
        connections: Vec<NetworkMapConnectionObservation>,
        discovery: NetworkMapDiscoveryObservation,
        freshness: NetworkMapFreshness,
    ) -> NetworkMapSnapshot {
        self.project_with_remote(
            THIS_IPHONE_NODE_ID.to_owned(),
            servers,
            connections,
            discovery,
            freshness,
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project_with_remote(
        &self,
        local_phone_fingerprint: String,
        servers: Vec<NetworkMapServerObservation>,
        connections: Vec<NetworkMapConnectionObservation>,
        discovery: NetworkMapDiscoveryObservation,
        freshness: NetworkMapFreshness,
        connection_correlations: Vec<String>,
        coverage: Vec<NetworkMapReporterCoverageInput>,
        remote_reports: Vec<NetworkMapRemoteReportInput>,
    ) -> NetworkMapSnapshot {
        let mut correlation_by_conn_id: HashMap<String, String> = HashMap::new();
        for pair in connection_correlations {
            if let Some((conn_id, corr_id)) = pair.split_once('=') {
                correlation_by_conn_id.insert(conn_id.to_owned(), corr_id.to_owned());
            }
        }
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
                let access_category =
                    classify_access_label(&server.access_label, server.access_paused);
                let offered_way_categories = server
                    .offered_ways
                    .iter()
                    .map(|raw| classify_offered_way_string(raw))
                    .collect();
                let check_standing = if server.is_checking {
                    ExplicitCheckStanding::Checking
                } else if let Some(outcome) = server.last_check_outcome {
                    ExplicitCheckStanding::completed(
                        outcome.into(),
                        server.last_check_age_ms.unwrap_or(0),
                    )
                } else if let Some(age_ms) = server.last_check_age_ms {
                    ExplicitCheckStanding::completed(ExplicitCheckOutcome::Recorded, age_ms)
                } else {
                    ExplicitCheckStanding::NotRun
                };
                ServerProjectionInput {
                    fingerprint: server.fingerprint,
                    remote_name: server.name,
                    access_label: server.access_label,
                    access_category,
                    access_paused: server.access_paused,
                    access_remedy,
                    unreachable: server.unreachable,
                    needs_update_note: server.needs_update_note,
                    offered_way_categories,
                    raw_offered_ways: server.offered_ways,
                    check_standing,
                    diagnostic_note_override: server.diagnostic_note,
                    snapshot,
                }
            })
            .collect();

        let mut explicit_replacements: HashMap<String, String> = HashMap::new();
        let mut traffic_overrides: HashMap<String, TrafficRateReading> = HashMap::new();
        let live_records: Vec<LiveConnectionRecord> = connections
            .into_iter()
            .map(|conn| {
                if let Some(ended_id) = conn.replacement_of {
                    explicit_replacements.insert(ended_id, conn.connection_id.clone());
                }
                if let (Some(send), Some(recv)) = (
                    conn.traffic_send_bytes_per_sec,
                    conn.traffic_recv_bytes_per_sec,
                ) {
                    traffic_overrides.insert(
                        conn.connection_id.clone(),
                        TrafficRateReading::Measured {
                            send_bytes_per_sec: send,
                            recv_bytes_per_sec: recv,
                        },
                    );
                } else if conn.traffic_awaiting {
                    traffic_overrides.insert(
                        conn.connection_id.clone(),
                        TrafficRateReading::AwaitingMeasurement,
                    );
                }
                let primary_latency = match conn.primary_latency_ms {
                    Some(ms) => PathLatencyReading::Measured {
                        smoothed_ms: ms,
                        sample_age_ms: conn.primary_latency_age_ms.unwrap_or(0),
                    },
                    None if conn.primary_latency_awaiting => {
                        PathLatencyReading::AwaitingMeasurement
                    }
                    None => PathLatencyReading::Unavailable,
                };
                let primary_loss = match conn.primary_loss_sent_packets {
                    Some(sent) => PathLossReading::from_quic_window(
                        sent,
                        conn.primary_loss_lost_packets.unwrap_or(0),
                    ),
                    None => PathLossReading::Unavailable,
                };
                let primary = conn.primary_kind.map(|kind| PathInstance {
                    path_id: conn
                        .primary_path_id
                        .unwrap_or_else(|| format!("{}-primary", conn.connection_id)),
                    kind: kind.into(),
                    this_device_carrier: conn.primary_local_carrier.map(Into::into),
                    remote_carrier: conn.primary_remote_carrier.map(Into::into),
                    last_response_age_ms: conn.primary_response_age_ms,
                    latency: primary_latency,
                    loss: primary_loss,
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
                        latency: match backup.latency_ms {
                            Some(ms) => PathLatencyReading::Measured {
                                smoothed_ms: ms,
                                sample_age_ms: backup.latency_age_ms.unwrap_or(0),
                            },
                            None => PathLatencyReading::Unavailable,
                        },
                    })
                    .collect();
                let work_state = if conn.draining {
                    ConnectionWorkState::Draining
                } else if conn.carrying_work {
                    ConnectionWorkState::CarryingWork
                } else {
                    ConnectionWorkState::Idle
                };
                let correlation_id = correlation_by_conn_id.get(&conn.connection_id).cloned();
                LiveConnectionRecord {
                    connection_id: conn.connection_id,
                    correlation_id,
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

        let discovery_snapshot = LocalDiscoverySnapshot {
            standing: match discovery.standing {
                NetworkMapDiscoveryStanding::Active | NetworkMapDiscoveryStanding::Idle => {
                    LocalDiscoveryStanding::Active
                }
                NetworkMapDiscoveryStanding::Denied => LocalDiscoveryStanding::DeniedOrDisabled,
                NetworkMapDiscoveryStanding::Unavailable => LocalDiscoveryStanding::Unavailable,
            },
            browse_generation: discovery.browse_generation,
            correlation_support: shaman_protocol::LocalDiscoveryPlatformSupport::Unsupported,
            groups: discovery
                .groups
                .into_iter()
                .map(|g| LocalDiscoveryInterfaceGroup {
                    interface_index: g.interface_index,
                    interface_name: g.interface_name,
                    interface_kind: LocalDiscoveryInterfaceKind::Unknown,
                    interface_description: g.interface_description,
                    wifi_name: None,
                    browse_generation: g.browse_generation,
                    continuity_generation: g.browse_generation,
                    freshest_age_ms: g.freshest_age_ms,
                    associations: g
                        .members
                        .into_iter()
                        .map(|m| LocalDiscoveryAssociation {
                            fingerprint: m.fingerprint,
                            remote_name: String::new(),
                            age_ms: m.age_ms,
                            expires_in_ms: 60_000,
                        })
                        .collect(),
                })
                .collect(),
            inferred_groups: Vec::new(),
        };

        let (remote_snapshot, revealable) =
            snapshot_from_uniffi_remote_inputs(coverage, remote_reports);

        self.projector
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .project_full(
                &local_phone_fingerprint,
                &server_inputs,
                &live_records,
                &discovery_snapshot,
                discovery.standing,
                freshness,
                &explicit_replacements,
                Some(&traffic_overrides),
                &remote_snapshot,
                |rep, dir, peer, cid| {
                    revealable.contains(&(rep.to_owned(), dir, peer.to_owned(), cid.to_owned()))
                },
            )
    }

    pub fn sensitive_details(&self, target_id: String) -> Option<NetworkMapSensitiveDetails> {
        self.projector
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .sensitive_details(&target_id)
    }

    pub fn redacted_diagnostics(
        &self,
        machine_id: String,
        connection_id: Option<String>,
    ) -> String {
        self.projector
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .redacted_diagnostics(&machine_id, connection_id.as_deref())
    }
}

/// Retained memory-only state for a connection that has ended so it stays
/// visible and inspectable alongside any replacement connection.
#[derive(Clone, Debug)]
struct RetainedEndedConnection {
    id: String,
    badge: String,
    last_record: LiveConnectionRecord,
    last_primary_label: String,
    replacement_connection_id: Option<String>,
    recent_event: String,
    recent_changes: Vec<String>,
    history_events: Vec<NetworkMapHistoryEvent>,
}

/// Per-paired-server in-memory tracking state for stable connection badges,
/// handoff detection, and ended/replaced connection retention.
#[derive(Default)]
struct PerRemoteTracker {
    badges: HashMap<String, String>,
    next_badge_index: usize,
    last_live: HashMap<String, LiveConnectionRecord>,
    last_notes: HashMap<String, Vec<NetworkMapHistoryEvent>>,
    next_note_seq: u64,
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

    fn note(&mut self, connection_id: &str, summary: String, explanation: String) {
        let notes = self.last_notes.entry(connection_id.to_owned()).or_default();
        if notes.last().map(|e| e.summary.as_str()) != Some(summary.as_str()) {
            self.next_note_seq = self.next_note_seq.saturating_add(1);
            notes.push(NetworkMapHistoryEvent {
                sequence: self.next_note_seq,
                summary,
                explanation,
            });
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

/// Retained private metadata for one active discovery group so OS interface
/// names are revealed only on demand via `sensitive_details`.
#[derive(Clone, Debug)]
struct RetainedDiscoveryGroup {
    id: String,
    title: String,
    interface_name: String,
    member_ids: Vec<String>,
}

/// Stateful projector that turns raw passive thin-client observations into
/// revisioned [`NetworkMapSnapshot`] values.
pub(crate) struct NetworkMapProjector {
    revision: u64,
    started_at: Instant,
    traffic_sampler: TrafficRateSampler,
    per_remote: HashMap<String, PerRemoteTracker>,
    last_freshness: NetworkMapFreshness,
    last_discovery_standing: LocalDiscoveryStanding,
    last_servers: HashMap<String, ServerProjectionInput>,
    last_live_by_fp: HashMap<String, Vec<LiveConnectionRecord>>,
    last_discovery_groups: Vec<RetainedDiscoveryGroup>,
    last_remote_snapshot: RemoteNetworkTopologySnapshot,
    low_data_mode: bool,
}

impl NetworkMapProjector {
    pub(crate) fn new() -> Self {
        Self {
            revision: 0,
            started_at: Instant::now(),
            traffic_sampler: TrafficRateSampler::default(),
            per_remote: HashMap::new(),
            last_freshness: NetworkMapFreshness::Fresh,
            last_discovery_standing: LocalDiscoveryStanding::Unavailable,
            last_servers: HashMap::new(),
            last_live_by_fp: HashMap::new(),
            last_discovery_groups: Vec::new(),
            last_remote_snapshot: RemoteNetworkTopologySnapshot::default(),
            low_data_mode: false,
        }
    }

    pub(crate) fn set_low_data_mode(&mut self, enabled: bool) {
        self.low_data_mode = enabled;
    }

    pub(crate) fn is_low_data_mode(&self) -> bool {
        self.low_data_mode
    }

    pub(crate) fn invalidate_measurements(&mut self) {
        self.traffic_sampler.invalidate_all();
    }

    #[cfg(test)]
    pub(crate) fn project(
        &mut self,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        freshness: NetworkMapFreshness,
    ) -> NetworkMapSnapshot {
        let empty_discovery = LocalDiscoverySnapshot::default();
        let empty_remote = RemoteNetworkTopologySnapshot::default();
        self.project_full(
            THIS_IPHONE_NODE_ID,
            servers,
            live_connections,
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            freshness,
            &HashMap::new(),
            None,
            &empty_remote,
            |_, _, _, _| false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn project_full<F>(
        &mut self,
        local_phone_fingerprint: &str,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        freshness: NetworkMapFreshness,
        explicit_replacements: &HashMap<String, String>,
        traffic_overrides: Option<&HashMap<String, TrafficRateReading>>,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal_remote_detail: F,
    ) -> NetworkMapSnapshot
    where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        self.revision = self.revision.saturating_add(1);
        self.last_freshness = freshness;
        self.last_discovery_standing = local_discovery.standing;
        self.last_remote_snapshot = remote_snapshot.clone();

        if freshness == NetworkMapFreshness::Refreshing {
            self.traffic_sampler.invalidate_all();
        } else {
            let now_ms = self.started_at.elapsed().as_millis() as u64;
            self.traffic_sampler.sample_all(1, now_ms, live_connections);
        }

        // Purge tracking state for any remote that was removed or replaced by a
        // different identity fingerprint.
        let active_fingerprints: HashSet<&str> =
            servers.iter().map(|s| s.fingerprint.as_str()).collect();
        self.per_remote
            .retain(|fp, _| active_fingerprints.contains(fp.as_str()));

        // Store raw server inputs in memory for on-demand sensitive reveal and
        // redacted diagnostic copy.
        self.last_servers.clear();
        for s in servers {
            self.last_servers.insert(s.fingerprint.clone(), s.clone());
        }

        // Group live outgoing connections by peer fingerprint.
        let mut live_by_fp: HashMap<&str, Vec<&LiveConnectionRecord>> = HashMap::new();
        self.last_live_by_fp.clear();
        for conn in live_connections {
            if conn.direction == ConnectionDirection::Outgoing {
                live_by_fp
                    .entry(conn.peer_fingerprint.as_str())
                    .or_default()
                    .push(conn);
                self.last_live_by_fp
                    .entry(conn.peer_fingerprint.clone())
                    .or_default()
                    .push(conn.clone());
            }
        }

        // Project Bonjour discovery groups first (rejecting all old discoveries
        // on wake/refreshing or confirmed denial).
        let effective_discovery_standing = match discovery_standing {
            NetworkMapDiscoveryStanding::Denied => NetworkMapDiscoveryStanding::Denied,
            _ if freshness == NetworkMapFreshness::Refreshing => {
                NetworkMapDiscoveryStanding::Unavailable
            }
            other => other,
        };
        let (discovery_groups, retained_groups, server_discovery_labels) = project_discovery_groups(
            servers,
            &live_by_fp,
            local_discovery,
            effective_discovery_standing,
            freshness,
        );
        self.last_discovery_groups = retained_groups;

        let discovery_banner = (effective_discovery_standing
            == NetworkMapDiscoveryStanding::Denied)
            .then(|| NetworkMapDiscoveryBanner {
                title: "Local network access denied".to_owned(),
                message: LOCAL_NETWORK_PERMISSION_REMEDY.to_owned(),
                settings_label: "Open Settings".to_owned(),
                accessibility_label: format!(
                    "Local network access denied. {LOCAL_NETWORK_PERMISSION_REMEDY}"
                ),
            });

        let paired_pairs: Vec<(String, String)> = servers
            .iter()
            .map(|s| (s.fingerprint.clone(), s.remote_name.clone()))
            .collect();
        let projected_remote = project_remote_topology(
            local_phone_fingerprint,
            &paired_pairs,
            &live_by_fp,
            remote_snapshot,
            can_reveal_remote_detail,
        );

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
                    tracker.note(
                        &conn.connection_id,
                        format!("{badge} opened on {route}."),
                        format!("Connection {badge} established over {route}."),
                    );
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
                        let (note, explanation) = if promoted_backup {
                            (
                                format!(
                                    "{badge} moved from {prev_label} to its {curr_label} backup. Same connection."
                                ),
                                format!(
                                    "Connection {badge} promoted its validated {curr_label} backup to primary while keeping the same connection."
                                ),
                            )
                        } else {
                            (
                                format!(
                                    "{badge} changed from {prev_label} to {curr_label}. Same connection."
                                ),
                                format!(
                                    "Active path changed from {prev_label} to {curr_label} on connection {badge}."
                                ),
                            )
                        };
                        tracker.note(&conn.connection_id, note.clone(), explanation);
                        announcements.insert(conn.connection_id.clone(), note);
                    } else if freshness == NetworkMapFreshness::Fresh {
                        let prev_ready = prev.ready_backups().count();
                        let curr_ready = conn.ready_backups().count();
                        if prev_ready == 0 && curr_ready > 0 {
                            if let Some(b) = conn.ready_backups().next() {
                                let line = format!(
                                    "{badge} validated its {} backup. {} still carries {badge}.",
                                    b.label(),
                                    conn.primary_label()
                                );
                                tracker.note(
                                    &conn.connection_id,
                                    line.clone(),
                                    format!("Validated backup became ready on {}.", b.label()),
                                );
                            }
                        } else if prev_ready > 0 && curr_ready == 0 {
                            let line = format!("{badge} no longer has a validated backup.");
                            tracker.note(
                                &conn.connection_id,
                                line,
                                "Validated backup is no longer ready on this connection."
                                    .to_owned(),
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

                    let (event_line, explanation) = match &replacement_badge {
                        Some(rep_badge) => {
                            let rep_route = replacement_id
                                .as_deref()
                                .and_then(|rid| {
                                    current_live.iter().find(|c| c.connection_id == rid)
                                })
                                .map(|c| c.primary_label())
                                .unwrap_or_else(|| "a new path".to_owned());
                            (
                                format!("{badge} ended. {rep_badge} replaced it on {rep_route}."),
                                format!(
                                    "Connection {badge} ended and was replaced by separate connection {rep_badge} on {rep_route}."
                                ),
                            )
                        }
                        None => (
                            format!("{badge} ended."),
                            format!("Connection {badge} closed."),
                        ),
                    };
                    tracker.note(&ended_id, event_line.clone(), explanation);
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
                            format!(
                                "Connection {rep_badge} opened on {rep_route} as a separate replacement after {badge} ended."
                            ),
                        );
                    }

                    let history_events: Vec<NetworkMapHistoryEvent> = tracker
                        .last_notes
                        .get(&ended_id)
                        .cloned()
                        .unwrap_or_else(|| {
                            vec![NetworkMapHistoryEvent {
                                sequence: 1,
                                summary: event_line.clone(),
                                explanation: event_line.clone(),
                            }]
                        });
                    let changes: Vec<String> =
                        history_events.iter().map(|e| e.summary.clone()).collect();
                    tracker.ended.retain(|e| e.id != ended_id);
                    tracker.ended.insert(
                        0,
                        RetainedEndedConnection {
                            id: ended_id,
                            badge,
                            last_primary_label: prev.primary_label(),
                            last_record: prev,
                            replacement_connection_id: replacement_id,
                            recent_event: event_line,
                            recent_changes: changes,
                            history_events,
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
                let traffic = traffic_overrides
                    .and_then(|map| map.get(&conn.connection_id).copied())
                    .unwrap_or_else(|| self.traffic_sampler.reading_for(&conn.connection_id));
                let reconciliation = projected_remote
                    .local_reconciliation
                    .get(&(server.fingerprint.clone(), conn.connection_id.clone()))
                    .cloned()
                    .unwrap_or_default();
                projected_connections.push(project_live_connection(
                    conn,
                    &server.remote_name,
                    &badge,
                    &direction_label,
                    freshness,
                    effective_discovery_standing,
                    server.access_paused,
                    traffic,
                    &timeline,
                    &local_notes,
                    announcement,
                    reconciliation,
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

            let attempts: Vec<String> = server
                .snapshot
                .attempts
                .iter()
                .map(|a| a.label.clone())
                .collect();
            let recovery_note = server
                .diagnostic_note_override
                .clone()
                .or_else(|| server.snapshot.diagnostic_note());
            let offered_ways_summary =
                OfferedWayCategory::redacted_summary(&server.offered_way_categories);
            let check_standing_label = server.check_standing.label();
            let is_checking_connectivity = server.check_standing.is_checking();

            let history_events: Vec<NetworkMapHistoryEvent> = server
                .snapshot
                .history
                .iter()
                .rev()
                .map(|entry| {
                    let presented = PresentedHistoryEvent::from_entry(entry);
                    NetworkMapHistoryEvent {
                        sequence: presented.sequence,
                        summary: presented.summary,
                        explanation: presented.explanation,
                    }
                })
                .collect();

            let discovery_group_labels = server_discovery_labels
                .get(&server.fingerprint)
                .cloned()
                .unwrap_or_default();

            let mut evidence_limitations = Vec::new();
            if freshness == NetworkMapFreshness::Refreshing {
                evidence_limitations.push(
                    "Local path, discovery, and measurement readings are stale after wake."
                        .to_owned(),
                );
            }
            if effective_discovery_standing == NetworkMapDiscoveryStanding::Denied {
                evidence_limitations.push(
                    "Local network access is denied on this iPhone; Bonjour discovery is unavailable."
                        .to_owned(),
                );
            }
            if server.access_paused {
                evidence_limitations.push(
                    "Access is paused on this pairing (permission-limited; tracked separately from connectivity)."
                        .to_owned(),
                );
            }

            let has_sensitive_details =
                !server.raw_offered_ways.is_empty() || !discovery_group_labels.is_empty();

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
                offered_ways_summary,
                attempts,
                can_check_connectivity: true,
                is_checking_connectivity,
                check_standing_label,
                recovery_note,
                history_events,
                discovery_group_labels,
                evidence_limitations,
                has_sensitive_details,
                connections: projected_connections,
                remote_relationships: projected_remote
                    .server_remote_relationships
                    .get(&server.fingerprint)
                    .cloned()
                    .unwrap_or_default(),
                related_machines: projected_remote
                    .server_related_machines
                    .get(&server.fingerprint)
                    .cloned()
                    .unwrap_or_default(),
                unmatched_accounts_note: projected_remote
                    .server_unmatched_notes
                    .get(&server.fingerprint)
                    .cloned(),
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
                "Outgoing pairings, active connections, and permitted Bonjour discovery observed directly by this iPhone."
                    .to_owned()
            }
            NetworkMapFreshness::Refreshing => {
                "Previous path, measurement, and discovery readings expired on wake. Waiting for fresh observations from normal recovery."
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

        let low_data_banner = self.low_data_mode.then(|| {
            "Low Data Mode · Routine measurements reduced; details load on demand.".to_owned()
        });

        NetworkMapSnapshot {
            revision: self.revision,
            freshness,
            freshness_banner,
            low_data_mode: self.low_data_mode,
            low_data_banner,
            discovery_standing: effective_discovery_standing,
            discovery_banner,
            discovery_groups,
            phone,
            servers: projected_servers,
            coverage_summary: projected_remote.coverage_summary,
            coverage_note: projected_remote.coverage_note,
            coverage: projected_remote.coverage,
            remote_machines: projected_remote.remote_machines,
            remote_relationships: projected_remote.remote_relationships,
            live_remote_detail_target_ids: projected_remote.live_remote_detail_target_ids,
            words: network_map_words(),
        }
    }

    /// Materializes permitted sensitive technical details strictly on demand
    /// for a server fingerprint or discovery group ID (`#1251`, `#1283`,
    /// `#1302`). Returns `None` when the target is unknown.
    pub(crate) fn sensitive_details(&self, target_id: &str) -> Option<NetworkMapSensitiveDetails> {
        if let Some(group) = self
            .last_discovery_groups
            .iter()
            .find(|g| g.id == target_id)
        {
            let iface = if group.interface_name.trim().is_empty() {
                Vec::new()
            } else {
                vec![format!("{} ({})", group.interface_name, group.title)]
            };
            let empty_message = iface
                .is_empty()
                .then(|| "No receiving interface name available.".to_owned());
            return Some(NetworkMapSensitiveDetails {
                heading: "Network details".to_owned(),
                offered_ways: Vec::new(),
                discovery_interfaces: iface,
                empty_message,
            });
        }

        let server = self.last_servers.get(target_id)?;
        let discovery_interfaces: Vec<String> = self
            .last_discovery_groups
            .iter()
            .filter(|g| {
                g.member_ids.iter().any(|id| id == target_id) && !g.interface_name.trim().is_empty()
            })
            .map(|g| format!("{} ({})", g.interface_name, g.title))
            .collect();
        let empty_message = (server.raw_offered_ways.is_empty() && discovery_interfaces.is_empty())
            .then(|| "No permitted addresses, hostnames, or interfaces recorded.".to_owned());
        Some(NetworkMapSensitiveDetails {
            heading: "Network details".to_owned(),
            offered_ways: server.raw_offered_ways.clone(),
            discovery_interfaces,
            empty_message,
        })
    }

    /// Formats a user-initiated redacted diagnostic copy using the strict
    /// `#1252` / `#1283` allowlist. Always excludes IP addresses, hostnames,
    /// relay URLs, interface names, machine aliases, fingerprints, traffic
    /// rates, credentials, and raw errors — even after sensitive details have
    /// been revealed.
    pub(crate) fn redacted_diagnostics(
        &self,
        machine_id: &str,
        connection_id: Option<&str>,
    ) -> String {
        let Some(server) = self.last_servers.get(machine_id) else {
            if let Some(remote_diag) = redacted_diagnostics_for_remote_machine(
                machine_id,
                connection_id,
                &self.last_remote_snapshot,
            ) {
                return remote_diag;
            }
            return format_redacted_diagnostics(&RedactedDiagnosticsInput {
                scope: RedactedDiagnosticsScope::OutgoingPairing,
                access: RedactedAccessCategory::Unknown,
                evidence_stale: self.last_freshness == NetworkMapFreshness::Refreshing,
                connections: Vec::new(),
                aggregate_backup: None,
                offered_ways: &[],
                attempts: &[],
                check_standing: ExplicitCheckStanding::NotRun,
                recovery_note: None,
                discovery_standing: self.last_discovery_standing,
                evidence_limitations: Vec::new(),
                history: &[],
            });
        };

        let live = self
            .last_live_by_fp
            .get(machine_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let tracker = self.per_remote.get(machine_id);

        let mut scope = RedactedDiagnosticsScope::OutgoingPairing;
        let mut connections: Vec<RedactedDiagnosticsConnection<'_>> = Vec::new();
        let mut evidence_limitations = Vec::new();

        if let Some(target_conn_id) = connection_id {
            scope = RedactedDiagnosticsScope::OutgoingConnection;
            if let Some((idx, record)) = live
                .iter()
                .enumerate()
                .find(|(_, c)| c.connection_id == target_conn_id)
            {
                connections.push(RedactedDiagnosticsConnection {
                    anonymous_ref: format!("connection-{}", idx + 1),
                    record,
                    ended: false,
                });
                collect_connection_limitations(
                    record,
                    self.last_freshness,
                    &mut evidence_limitations,
                );
            } else if let Some(ended) =
                tracker.and_then(|t| t.ended.iter().find(|e| e.id == target_conn_id))
            {
                connections.push(RedactedDiagnosticsConnection {
                    anonymous_ref: "connection-ended".to_owned(),
                    record: &ended.last_record,
                    ended: true,
                });
            }
        } else {
            for (idx, record) in live.iter().enumerate() {
                connections.push(RedactedDiagnosticsConnection {
                    anonymous_ref: format!("connection-{}", idx + 1),
                    record,
                    ended: false,
                });
            }
        }

        if server.access_paused {
            evidence_limitations.push(
                "Access is paused on this pairing (permission-limited; tracked separately from connectivity)."
                    .to_owned(),
            );
        }

        let recovery_note = server
            .diagnostic_note_override
            .as_deref()
            .or_else(|| server.snapshot.diagnostic_note().map(|_| ""))
            .filter(|s| !s.is_empty());
        let owned_recovery = server.snapshot.diagnostic_note();
        let recovery_ref = recovery_note.or(owned_recovery.as_deref());

        format_redacted_diagnostics(&RedactedDiagnosticsInput {
            scope,
            access: server.access_category,
            evidence_stale: self.last_freshness == NetworkMapFreshness::Refreshing,
            connections,
            aggregate_backup: None,
            offered_ways: &server.offered_way_categories,
            attempts: &server.snapshot.attempts,
            check_standing: server.check_standing,
            recovery_note: recovery_ref,
            discovery_standing: self.last_discovery_standing,
            evidence_limitations,
            history: &server.snapshot.history,
        })
    }
}

fn project_discovery_groups(
    servers: &[ServerProjectionInput],
    live_by_fp: &HashMap<&str, Vec<&LiveConnectionRecord>>,
    local_discovery: &LocalDiscoverySnapshot,
    standing: NetworkMapDiscoveryStanding,
    freshness: NetworkMapFreshness,
) -> (
    Vec<NetworkMapDiscoveryGroup>,
    Vec<RetainedDiscoveryGroup>,
    HashMap<String, Vec<String>>,
) {
    if freshness == NetworkMapFreshness::Refreshing
        || standing == NetworkMapDiscoveryStanding::Denied
        || standing == NetworkMapDiscoveryStanding::Unavailable
        || local_discovery.standing != LocalDiscoveryStanding::Active
    {
        return (Vec::new(), Vec::new(), HashMap::new());
    }

    let server_lookup: HashMap<&str, &ServerProjectionInput> = servers
        .iter()
        .map(|s| (s.fingerprint.as_str(), s))
        .collect();

    let mut groups_by_index: BTreeMap<u32, &LocalDiscoveryInterfaceGroup> = BTreeMap::new();
    for raw in &local_discovery.groups {
        // Fence stale browse generations strictly.
        if local_discovery.browse_generation > 0
            && raw.browse_generation < local_discovery.browse_generation
        {
            continue;
        }
        groups_by_index.insert(raw.interface_index, raw);
    }

    let mut out_groups = Vec::new();
    let mut retained = Vec::new();
    let mut labels_by_server: HashMap<String, Vec<String>> = HashMap::new();
    let mut fallback_ordinal = 1usize;

    for raw in groups_by_index.values() {
        let mut members = Vec::new();
        for assoc in &raw.associations {
            let Some(server) = server_lookup.get(assoc.fingerprint.as_str()) else {
                continue;
            };
            let live = live_by_fp
                .get(assoc.fingerprint.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let uses_relay = live
                .iter()
                .any(|c| c.primary.as_ref().is_some_and(|p| p.kind.is_relay()));
            let path_note = live.first().map(|c| {
                if c.primary.as_ref().is_some_and(|p| p.kind.is_relay()) {
                    format!(
                        "Using {} (relay active despite local match)",
                        c.primary_label()
                    )
                } else {
                    format!("Active on {}", c.primary_label())
                }
            });
            let age_label = format!("Seen {}", format_elapsed_age(assoc.age_ms));
            let accessibility_label = match &path_note {
                Some(note) => format!("{}, {age_label}, {note}", server.remote_name),
                None => format!("{}, {age_label}", server.remote_name),
            };
            members.push(NetworkMapDiscoveryMember {
                server_id: server.fingerprint.clone(),
                server_name: server.remote_name.clone(),
                age_label,
                path_note,
                uses_relay,
                accessibility_label,
            });
        }
        if members.is_empty() {
            continue;
        }
        members.sort_by(|a, b| {
            a.server_name
                .to_ascii_lowercase()
                .cmp(&b.server_name.to_ascii_lowercase())
                .then_with(|| a.server_id.cmp(&b.server_id))
        });

        let title = safe_discovery_group_title(raw, &mut fallback_ordinal);
        let continuity = if raw.continuity_generation != 0 {
            raw.continuity_generation
        } else {
            raw.browse_generation
        };
        let id = format!("lan:{continuity}:{}", raw.interface_index);
        let match_noun = if members.len() == 1 {
            "match"
        } else {
            "matches"
        };
        let badge = format!("{title} · {} {match_noun}", members.len());
        let observer_label = "Observed by this iPhone".to_owned();
        let age_label = format!("Seen {}", format_elapsed_age(raw.freshest_age_ms));
        let limits_note = "Bonjour announcements received on this interface alone. Local discovery is separate from authenticated paths; a discovered machine can still use a relay. No local Tailscale peer status on iPhone.".to_owned();
        let member_ids: Vec<String> = members.iter().map(|m| m.server_id.clone()).collect();
        let has_sensitive_details = !raw.interface_name.trim().is_empty();
        let accessibility_label = format!(
            "{title} local network group, {} {match_noun}, {observer_label}, {age_label}",
            members.len()
        );

        for m in &members {
            labels_by_server
                .entry(m.server_id.clone())
                .or_default()
                .push(format!("{title} · {}", m.age_label));
        }

        retained.push(RetainedDiscoveryGroup {
            id: id.clone(),
            title: title.clone(),
            interface_name: raw.interface_name.clone(),
            member_ids: member_ids.clone(),
        });
        out_groups.push(NetworkMapDiscoveryGroup {
            id,
            title,
            badge,
            observer_label,
            age_label,
            limits_note,
            member_ids,
            members,
            has_sensitive_details,
            accessibility_label,
        });
    }

    (out_groups, retained, labels_by_server)
}

fn safe_discovery_group_title(
    raw: &LocalDiscoveryInterfaceGroup,
    fallback_ordinal: &mut usize,
) -> String {
    if let Some(desc) = raw
        .interface_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return desc.to_owned();
    }
    match raw.interface_kind {
        LocalDiscoveryInterfaceKind::Unknown => {
            let ordinal = *fallback_ordinal;
            *fallback_ordinal += 1;
            format!("Local network {ordinal}")
        }
        kind => kind.label().to_owned(),
    }
}

fn collect_connection_limitations(
    conn: &LiveConnectionRecord,
    freshness: NetworkMapFreshness,
    out: &mut Vec<String>,
) {
    if freshness == NetworkMapFreshness::Refreshing {
        out.push("Previous path and measurement readings expired on wake.".to_owned());
        return;
    }
    if conn.backups.is_empty() && conn.backup_evidence != BackupEvidence::Complete {
        out.push("Backup evidence is incomplete on this connection.".to_owned());
    }
    if let Some(primary) = &conn.primary {
        let is_quic = matches!(
            primary.kind,
            ServingPathKind::DirectQuic | ServingPathKind::RelayQuic
        );
        if matches!(primary.latency, PathLatencyReading::Unavailable) {
            out.push(if is_quic {
                "Round-trip latency is currently unavailable on this QUIC path.".to_owned()
            } else {
                "End-to-end round-trip latency is unsupported on this transport.".to_owned()
            });
        }
        if matches!(primary.loss, PathLossReading::Unavailable) {
            out.push(if is_quic {
                "Estimated packet loss is currently unavailable on this QUIC path.".to_owned()
            } else {
                "Estimated packet loss is unsupported on this transport.".to_owned()
            });
        }
    }
    for missing in &conn.missing_evidence {
        out.push(missing.label().to_owned());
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
    discovery_standing: NetworkMapDiscoveryStanding,
    access_paused: bool,
    traffic: TrafficRateReading,
    timeline: &[PresentedHistoryEvent],
    local_notes: &[NetworkMapHistoryEvent],
    announcement: Option<String>,
    reconciliation: LocalConnectionReconciliation,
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

    let (latency_badge, primary_latency_label, primary_loss_label, traffic_rate_label) = if stale {
        (
            None,
            "Unconfirmed".to_owned(),
            "Unconfirmed".to_owned(),
            "Unconfirmed".to_owned(),
        )
    } else {
        let latency_reading = conn
            .primary
            .as_ref()
            .map(|p| p.latency)
            .unwrap_or(PathLatencyReading::Unavailable);
        let badge_text = matches!(latency_reading, PathLatencyReading::Measured { .. })
            .then(|| latency_reading.label());
        let loss_label = conn
            .primary
            .as_ref()
            .map(|p| p.loss.label())
            .unwrap_or_else(|| PathLossReading::Unavailable.label());
        (
            badge_text,
            latency_reading.label(),
            loss_label,
            traffic.label(),
        )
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

    let history_events: Vec<NetworkMapHistoryEvent> = if !timeline.is_empty() {
        timeline
            .iter()
            .rev()
            .map(|e| NetworkMapHistoryEvent {
                sequence: e.sequence,
                summary: e.summary.clone(),
                explanation: e.explanation.clone(),
            })
            .collect()
    } else {
        local_notes.iter().rev().cloned().collect()
    };
    let recent_changes: Vec<String> = history_events.iter().map(|e| e.summary.clone()).collect();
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
                if matches!(backup.latency, PathLatencyReading::Measured { .. }) {
                    line.push_str(&format!(" · {}", backup.latency.label()));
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

    let mut evidence_limitations = Vec::new();
    collect_connection_limitations(conn, freshness, &mut evidence_limitations);
    if discovery_standing == NetworkMapDiscoveryStanding::Denied {
        evidence_limitations.push(
            "Local network access is denied on this iPhone; Bonjour discovery is unavailable."
                .to_owned(),
        );
    }
    if access_paused {
        evidence_limitations.push(
            "Access is paused on this pairing (permission-limited; tracked separately from connectivity)."
                .to_owned(),
        );
    }

    let accessibility_label = match &latency_badge {
        Some(latency) => format!(
            "{server_name}, connection {badge}, {route_label}, {latency}, {backup_label}, {work_state_label}"
        ),
        None => format!(
            "{server_name}, connection {badge}, {route_label}, {backup_label}, {work_state_label}"
        ),
    };

    let card_status_label = latency_badge
        .clone()
        .unwrap_or_else(|| work_state_label.clone());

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
        latency_badge,
        card_status_label,
        primary_latency_label,
        primary_loss_label,
        traffic_rate_label,
        recent_event,
        recent_changes,
        history_events,
        primary_path_detail,
        relay_legs,
        backup_details,
        replacement_connection_id: None,
        replacement_action_label: None,
        missing_evidence,
        evidence_limitations,
        accessibility_label,
        accessibility_announcement: announcement,
        reconciliation_badge: reconciliation.badge,
        reconciliation_summary: reconciliation.summary,
        reconciliation_note: reconciliation.note,
        attributed_accounts: reconciliation.accounts,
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
        latency_badge: None,
        card_status_label: "Ended".to_owned(),
        primary_latency_label: "Unavailable".to_owned(),
        primary_loss_label: "Unavailable".to_owned(),
        traffic_rate_label: "Unavailable".to_owned(),
        recent_event: Some(ended.recent_event.clone()),
        recent_changes: ended.recent_changes.iter().rev().cloned().collect(),
        history_events: ended.history_events.iter().rev().cloned().collect(),
        primary_path_detail,
        relay_legs: Vec::new(),
        backup_details: Vec::new(),
        replacement_connection_id: ended.replacement_connection_id.clone(),
        replacement_action_label,
        missing_evidence: Vec::new(),
        evidence_limitations: vec![
            "Connection has ended; live measurements are unavailable.".to_owned(),
        ],
        accessibility_label,
        accessibility_announcement: announcement,
        reconciliation_badge: None,
        reconciliation_summary: None,
        reconciliation_note: None,
        attributed_accounts: Vec::new(),
    }
}

/// Formats one offered way into a raw technical line for on-demand reveal.
pub(crate) fn format_offered_way(way: &Way) -> String {
    match way {
        Way::Direct(address) => address.to_string(),
        Way::Hostname { host, port } => format!("{host}:{port}"),
        Way::Relay(address) => format!("Relay · {address}"),
        Way::Wsl { port } => format!("WSL · port {port}"),
        Way::Unknown => "Unrecognised way".to_owned(),
    }
}

fn classify_offered_way_string(raw: &str) -> OfferedWayCategory {
    let trimmed = raw.trim();
    if trimmed.starts_with("Relay")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
    {
        return OfferedWayCategory::Relay;
    }
    if trimmed.starts_with("WSL") || trimmed.starts_with("wsl") {
        return OfferedWayCategory::Wsl;
    }
    if trimmed.parse::<std::net::SocketAddr>().is_ok()
        || trimmed.parse::<std::net::IpAddr>().is_ok()
    {
        return OfferedWayCategory::Direct;
    }
    if trimmed.contains(':') && !trimmed.contains(' ') {
        return OfferedWayCategory::Hostname;
    }
    OfferedWayCategory::Unknown
}

fn classify_access_label(label: &str, paused: bool) -> RedactedAccessCategory {
    if paused {
        return RedactedAccessCategory::Paused;
    }
    let lower = label.to_ascii_lowercase();
    if lower.contains("read") {
        RedactedAccessCategory::ReadOnly
    } else if lower.contains("unknown") {
        RedactedAccessCategory::Unknown
    } else {
        RedactedAccessCategory::Allowed
    }
}

/// Formats access standing for a paired server from its stored `Remote`.
pub(crate) fn remote_access_fields(
    remote: &Remote,
) -> (String, RedactedAccessCategory, bool, Option<String>) {
    let access = RemoteAccess::of(remote);
    let paused = access.barred() == Some(Barred::Paused);
    let label = if paused {
        "Access paused".to_owned()
    } else {
        access
            .summary()
            .unwrap_or_else(|| "Access unknown".to_owned())
    };
    let category = classify_access_label(&label, paused);
    let remedy = paused.then(|| PAUSED_ACCESS_REMEDY.to_owned());
    (label, category, paused, remedy)
}

/// Shared device-wide passive network map tracker owned by `ThinClient`.
///
/// Multiple windows watching `watch_network_map` share this single passive
/// observation stream; opening the map starts no network work and adds no
/// viewing demand.
pub(crate) struct NetworkMapTracker {
    state: Mutex<TrackerInner>,
    shown: watch::Sender<NetworkMapSnapshot>,
    deferred_notify: Arc<Notify>,
}

struct TrackerInner {
    projector: NetworkMapProjector,
    freshness: NetworkMapFreshness,
    /// Minimum `Redeemer::connectivity_changes()` sequence required to clear
    /// `Refreshing` back to `Fresh` after a wake or genuine foreground return.
    awaiting_connectivity_seq_after: Option<u64>,
    low_data_measurement_min_interval: Duration,
    last_routine_measurement_publish: Option<Instant>,
    /// Latest routine measurement-only snapshot deferred during Low Data Mode,
    /// flushed once `deferred_deadline` elapses so deferred readings are never
    /// dropped permanently (`#1251`, `#1304`).
    deferred_snapshot: Option<NetworkMapSnapshot>,
    deferred_deadline: Option<Instant>,
}

impl TrackerInner {
    fn clear_deferred(&mut self) {
        self.deferred_snapshot = None;
        self.deferred_deadline = None;
    }

    /// Decides whether `candidate` should publish immediately or be held as
    /// `deferred_snapshot` until `low_data_measurement_min_interval` elapses.
    /// Returns `(Some(snapshot), false)` when publishing immediately, or
    /// `(None, true)` when held for deferred flush.
    fn admit(
        &mut self,
        prev: &NetworkMapSnapshot,
        candidate: NetworkMapSnapshot,
        now: Instant,
    ) -> (Option<NetworkMapSnapshot>, bool) {
        if self.projector.is_low_data_mode() && is_routine_measurement_only_change(prev, &candidate)
        {
            if let Some(last) = self.last_routine_measurement_publish {
                let elapsed = now.saturating_duration_since(last);
                if elapsed < self.low_data_measurement_min_interval {
                    self.deferred_snapshot = Some(candidate);
                    self.deferred_deadline = Some(last + self.low_data_measurement_min_interval);
                    return (None, true);
                }
            }
            self.clear_deferred();
            self.last_routine_measurement_publish = Some(now);
            (Some(candidate), false)
        } else {
            self.clear_deferred();
            if self.projector.is_low_data_mode() {
                self.last_routine_measurement_publish = Some(now);
            }
            (Some(candidate), false)
        }
    }
}

fn remote_relationships_structurally_equal(
    prev: &[NetworkMapRemoteRelationship],
    next: &[NetworkMapRemoteRelationship],
) -> bool {
    if prev.len() != next.len() {
        return false;
    }
    for (pr, nr) in prev.iter().zip(next) {
        if pr.id != nr.id
            || pr.source_id != nr.source_id
            || pr.target_id != nr.target_id
            || pr.connectivity_label != nr.connectivity_label
            || pr.edge_label != nr.edge_label
            || pr.edge_dashed != nr.edge_dashed
            || pr.edge_muted != nr.edge_muted
            || pr.stale != nr.stale
            || pr.has_disagreement != nr.has_disagreement
            || pr.count_label != nr.count_label
            || pr.reporters != nr.reporters
            || pr.recent_changes.len() != nr.recent_changes.len()
            || pr.history_gap_note != nr.history_gap_note
            || pr.connections.len() != nr.connections.len()
        {
            return false;
        }
        for (pc, nc) in pr.connections.iter().zip(&nr.connections) {
            if pc.id != nc.id
                || pc.badge != nc.badge
                || pc.state_label != nc.state_label
                || pc.route_label != nc.route_label
                || pc.backup_label != nc.backup_label
                || pc.reports_differ != nc.reports_differ
                || pc.can_reveal_details != nc.can_reveal_details
                || pc.detail_target_id != nc.detail_target_id
            {
                return false;
            }
        }
    }
    true
}

/// Returns `true` when `next` differs from `prev` ONLY in routine measurement
/// readings (local or remote latency, packet loss, traffic rates, or progress/
/// validation ages) and carries no topology, standing, handoff, replacement,
/// coverage, freshness, Low Data Mode, discovery, or withdrawal change.
///
/// While Low Data Mode (`NWPath.isConstrained`) is active, routine
/// measurement-only snapshots are deferred until the throttle window expires,
/// while topology changes, handoffs, replacements, coverage updates, and
/// withdrawals are always published immediately (`#1251`, `#1304`).
pub(crate) fn is_routine_measurement_only_change(
    prev: &NetworkMapSnapshot,
    next: &NetworkMapSnapshot,
) -> bool {
    if prev.freshness != next.freshness
        || prev.low_data_mode != next.low_data_mode
        || prev.discovery_standing != next.discovery_standing
        || prev.discovery_banner != next.discovery_banner
        || prev.coverage_summary != next.coverage_summary
        || prev.live_remote_detail_target_ids != next.live_remote_detail_target_ids
    {
        return false;
    }

    if prev.coverage.len() != next.coverage.len() {
        return false;
    }
    for (pc, nc) in prev.coverage.iter().zip(&next.coverage) {
        if pc.reporter_id != nc.reporter_id
            || pc.reporter_name != nc.reporter_name
            || pc.state != nc.state
            || pc.stale != nc.stale
            || pc.delayed != nc.delayed
            || pc.disclosed_relationship_count != nc.disclosed_relationship_count
        {
            return false;
        }
    }

    if prev.remote_machines.len() != next.remote_machines.len() {
        return false;
    }
    for (pm, nm) in prev.remote_machines.iter().zip(&next.remote_machines) {
        if pm.id != nm.id
            || pm.name != nm.name
            || pm.badge != nm.badge
            || pm.stale != nm.stale
            || pm.reported_by_labels.len() != nm.reported_by_labels.len()
            || !remote_relationships_structurally_equal(&pm.relationships, &nm.relationships)
        {
            return false;
        }
    }

    if !remote_relationships_structurally_equal(
        &prev.remote_relationships,
        &next.remote_relationships,
    ) {
        return false;
    }

    if prev.discovery_groups.len() != next.discovery_groups.len() {
        return false;
    }
    for (pg, ng) in prev.discovery_groups.iter().zip(&next.discovery_groups) {
        if pg.id != ng.id
            || pg.title != ng.title
            || pg.member_ids != ng.member_ids
            || pg.members.len() != ng.members.len()
        {
            return false;
        }
        for (pm, nm) in pg.members.iter().zip(&ng.members) {
            if pm.server_id != nm.server_id || pm.uses_relay != nm.uses_relay {
                return false;
            }
        }
    }

    if prev.servers.len() != next.servers.len() {
        return false;
    }
    for (ps, ns) in prev.servers.iter().zip(&next.servers) {
        if ps.id != ns.id
            || ps.name != ns.name
            || ps.standing != ns.standing
            || ps.collapsed_summary != ns.collapsed_summary
            || ps.access_label != ns.access_label
            || ps.access_paused != ns.access_paused
            || ps.collapsed_note != ns.collapsed_note
            || ps.check_standing_label != ns.check_standing_label
            || ps.can_check_connectivity != ns.can_check_connectivity
            || ps.offered_ways_summary != ns.offered_ways_summary
            || ps.unmatched_accounts_note != ns.unmatched_accounts_note
            || ps.connections.len() != ns.connections.len()
        {
            return false;
        }
        for (pc, nc) in ps.connections.iter().zip(&ns.connections) {
            if pc.id != nc.id
                || pc.badge != nc.badge
                || pc.state != nc.state
                || pc.route_label != nc.route_label
                || pc.work_state_label != nc.work_state_label
                || pc.backup_label != nc.backup_label
                || pc.has_ready_backup != nc.has_ready_backup
                || pc.replacement_connection_id != nc.replacement_connection_id
                || pc.reconciliation_badge != nc.reconciliation_badge
                || pc.history_events.len() != nc.history_events.len()
            {
                return false;
            }
        }
    }

    true
}

impl NetworkMapTracker {
    pub(crate) fn new(low_data_measurement_min_interval: Duration) -> Self {
        let mut projector = NetworkMapProjector::new();
        let empty_discovery = LocalDiscoverySnapshot::default();
        let empty_remote = RemoteNetworkTopologySnapshot::default();
        let initial = projector.project_full(
            THIS_IPHONE_NODE_ID,
            &[],
            &[],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            NetworkMapFreshness::Fresh,
            &HashMap::new(),
            None,
            &empty_remote,
            |_, _, _, _| false,
        );
        let (shown, _) = watch::channel(initial);
        Self {
            state: Mutex::new(TrackerInner {
                projector,
                freshness: NetworkMapFreshness::Fresh,
                awaiting_connectivity_seq_after: None,
                low_data_measurement_min_interval,
                last_routine_measurement_publish: None,
                deferred_snapshot: None,
                deferred_deadline: None,
            }),
            shown,
            deferred_notify: Arc::new(Notify::new()),
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<NetworkMapSnapshot> {
        self.shown.subscribe()
    }

    pub(crate) fn deferred_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.deferred_notify)
    }

    pub(crate) fn deferred_deadline(&self) -> Option<Instant> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .deferred_deadline
    }

    /// Publishes any held routine measurement-only snapshot whose throttle
    /// window has expired at `now`. Returns `true` when a deferred snapshot
    /// was flushed.
    pub(crate) fn flush_deferred_at(&self, now: Instant) -> bool {
        let mut inner = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if inner
            .deferred_deadline
            .is_some_and(|deadline| now >= deadline)
        {
            inner.deferred_deadline = None;
            if let Some(snapshot) = inner.deferred_snapshot.take() {
                if inner.projector.is_low_data_mode() {
                    inner.last_routine_measurement_publish = Some(now);
                }
                self.shown.send_replace(snapshot);
                return true;
            }
        }
        false
    }

    /// Updates Low Data Mode (`NWPath.isConstrained`) without invalidating
    /// current freshness, and publishes immediately when the flag changes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn set_low_data_mode<F>(
        &self,
        enabled: bool,
        local_phone_fingerprint: &str,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal: F,
    ) where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        let mut inner = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if inner.projector.is_low_data_mode() == enabled {
            return;
        }
        inner.projector.set_low_data_mode(enabled);
        inner.clear_deferred();
        inner.last_routine_measurement_publish = enabled.then(Instant::now);
        let freshness = inner.freshness;
        let snapshot = inner.projector.project_full(
            local_phone_fingerprint,
            servers,
            live_connections,
            local_discovery,
            discovery_standing,
            freshness,
            &HashMap::new(),
            None,
            remote_snapshot,
            can_reveal,
        );
        self.shown.send_replace(snapshot);
    }

    pub(crate) fn sensitive_details(&self, target_id: &str) -> Option<NetworkMapSensitiveDetails> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .projector
            .sensitive_details(target_id)
    }

    pub(crate) fn redacted_diagnostics(
        &self,
        machine_id: &str,
        connection_id: Option<&str>,
    ) -> String {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .projector
            .redacted_diagnostics(machine_id, connection_id)
    }

    /// Marks local observations stale (e.g. on wake, route change, or genuine
    /// foreground return) and publishes immediately so no old backup reads as
    /// ready and no old discovery or measurement survives while awaiting fresh
    /// post-wake transport evidence (`connectivity_seq` > `pre_wake_connectivity_seq`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mark_refreshing<F>(
        &self,
        local_phone_fingerprint: &str,
        pre_wake_connectivity_seq: u64,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal: F,
    ) where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        let mut inner = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        inner.freshness = NetworkMapFreshness::Refreshing;
        inner.awaiting_connectivity_seq_after = Some(pre_wake_connectivity_seq);
        inner.clear_deferred();
        inner.projector.invalidate_measurements();
        let snapshot = inner.projector.project_full(
            local_phone_fingerprint,
            servers,
            live_connections,
            local_discovery,
            discovery_standing,
            NetworkMapFreshness::Refreshing,
            &HashMap::new(),
            None,
            remote_snapshot,
            can_reveal,
        );
        self.shown.send_replace(snapshot);
    }

    /// Projects fresh passive observations on initial open or after genuine
    /// post-wake transport observation evidence arrives (`connectivity_seq`
    /// strictly newer than the pre-wake sequence).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn refresh_on_connectivity_change<F>(
        &self,
        local_phone_fingerprint: &str,
        connectivity_seq: u64,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal: F,
    ) where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        self.refresh_on_connectivity_change_at(
            Instant::now(),
            local_phone_fingerprint,
            connectivity_seq,
            servers,
            live_connections,
            local_discovery,
            discovery_standing,
            remote_snapshot,
            can_reveal,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn refresh_on_connectivity_change_at<F>(
        &self,
        now: Instant,
        local_phone_fingerprint: &str,
        connectivity_seq: u64,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal: F,
    ) where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        let deferred = {
            let mut inner = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let prev = self.shown.borrow().clone();
            if let Some(pre_wake) = inner.awaiting_connectivity_seq_after {
                if connectivity_seq > pre_wake {
                    inner.freshness = NetworkMapFreshness::Fresh;
                    inner.awaiting_connectivity_seq_after = None;
                }
            } else {
                inner.freshness = NetworkMapFreshness::Fresh;
            }
            let freshness = inner.freshness;
            let candidate = inner.projector.project_full(
                local_phone_fingerprint,
                servers,
                live_connections,
                local_discovery,
                discovery_standing,
                freshness,
                &HashMap::new(),
                None,
                remote_snapshot,
                can_reveal,
            );
            let (maybe_snapshot, deferred) = inner.admit(&prev, candidate, now);
            if let Some(snapshot) = maybe_snapshot {
                self.shown.send_replace(snapshot);
            }
            deferred
        };
        if deferred {
            self.deferred_notify.notify_one();
        }
    }

    /// Re-projects using the current freshness standing (used when pairings,
    /// discovery permission, explicit checks, remote topology reports, or
    /// listing re-renders change without fresh post-wake transport evidence).
    /// Never clears `Refreshing` back to `Fresh`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn refresh_preserving_freshness<F>(
        &self,
        local_phone_fingerprint: &str,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal: F,
    ) where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        self.refresh_preserving_freshness_at(
            Instant::now(),
            local_phone_fingerprint,
            servers,
            live_connections,
            local_discovery,
            discovery_standing,
            remote_snapshot,
            can_reveal,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn refresh_preserving_freshness_at<F>(
        &self,
        now: Instant,
        local_phone_fingerprint: &str,
        servers: &[ServerProjectionInput],
        live_connections: &[LiveConnectionRecord],
        local_discovery: &LocalDiscoverySnapshot,
        discovery_standing: NetworkMapDiscoveryStanding,
        remote_snapshot: &RemoteNetworkTopologySnapshot,
        can_reveal: F,
    ) where
        F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
    {
        let deferred = {
            let mut inner = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let prev = self.shown.borrow().clone();
            let freshness = inner.freshness;
            let candidate = inner.projector.project_full(
                local_phone_fingerprint,
                servers,
                live_connections,
                local_discovery,
                discovery_standing,
                freshness,
                &HashMap::new(),
                None,
                remote_snapshot,
                can_reveal,
            );
            let (maybe_snapshot, deferred) = inner.admit(&prev, candidate, now);
            if let Some(snapshot) = maybe_snapshot {
                self.shown.send_replace(snapshot);
            }
            deferred
        };
        if deferred {
            self.deferred_notify.notify_one();
        }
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
            access_category: RedactedAccessCategory::Allowed,
            access_paused: false,
            access_remedy: None,
            unreachable: false,
            needs_update_note: None,
            offered_way_categories: vec![
                OfferedWayCategory::Direct,
                OfferedWayCategory::Hostname,
                OfferedWayCategory::Relay,
            ],
            raw_offered_ways: vec![
                "192.168.1.20:7791".to_owned(),
                "studio.local:7791".to_owned(),
                "Relay · west.example".to_owned(),
            ],
            check_standing: ExplicitCheckStanding::NotRun,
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
            correlation_id: None,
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
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 14,
                    sample_age_ms: 2_000,
                },
                loss: PathLossReading::from_quic_window(120, 0),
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
        assert_eq!(
            s_start.connections[0].latency_badge.as_deref(),
            Some("14 ms · 2s ago")
        );
        assert_eq!(s_start.connections[0].card_status_label, "14 ms · 2s ago");
        assert_eq!(
            s_start.connections[0].primary_loss_label,
            "0.0% (0/120 packets · 30s)"
        );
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
    fn sensitive_details_hidden_by_default_revealed_on_demand_and_excluded_from_diagnostics() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");
        let discovery = LocalDiscoverySnapshot {
            standing: LocalDiscoveryStanding::Active,
            browse_generation: 2,
            correlation_support: shaman_protocol::LocalDiscoveryPlatformSupport::Unsupported,
            groups: vec![LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: None,
                browse_generation: 2,
                continuity_generation: 2,
                freshest_age_ms: 4_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: "fp-studio".to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 4_000,
                    expires_in_ms: 60_000,
                }],
            }],
            inferred_groups: Vec::new(),
        };

        let snap = projector.project_full(
            THIS_IPHONE_NODE_ID,
            std::slice::from_ref(&studio),
            &[live_conn(
                "conn-a",
                "fp-studio",
                "path-relay",
                ServingPathKind::RelayQuic,
                vec![],
            )],
            &discovery,
            NetworkMapDiscoveryStanding::Active,
            NetworkMapFreshness::Fresh,
            &HashMap::new(),
            None,
            &RemoteNetworkTopologySnapshot::default(),
            |_, _, _, _| false,
        );

        let srv = &snap.servers[0];
        // Default snapshot hides raw IPs, hostnames, relay URLs, and OS interface names.
        assert_eq!(
            srv.offered_ways_summary,
            "1 direct address · 1 hostname · 1 relay"
        );
        assert!(!srv.offered_ways_summary.contains("192.168.1.20"));
        assert!(!srv.offered_ways_summary.contains("studio.local"));
        assert!(!srv.offered_ways_summary.contains("west.example"));
        assert_eq!(snap.discovery_groups.len(), 1);
        let group = &snap.discovery_groups[0];
        assert_eq!(group.title, "Wi-Fi");
        assert!(!group.title.contains("en0"));
        assert!(group.members[0].uses_relay);
        assert!(
            group.members[0]
                .path_note
                .as_deref()
                .is_some_and(|n| n.contains("relay active"))
        );

        // On-demand reveal returns permitted addresses, hostnames, and receiving interface.
        let revealed = projector
            .sensitive_details("fp-studio")
            .expect("sensitive details present");
        assert!(
            revealed
                .offered_ways
                .iter()
                .any(|w| w.contains("192.168.1.20"))
        );
        assert!(
            revealed
                .offered_ways
                .iter()
                .any(|w| w.contains("studio.local"))
        );
        assert!(
            revealed
                .discovery_interfaces
                .iter()
                .any(|i| i.contains("en0"))
        );

        // Redacted diagnostics copy NEVER leaks sensitive details even after reveal.
        let copy = projector.redacted_diagnostics("fp-studio", Some("conn-a"));
        assert!(copy.contains("14 ms"));
        assert!(copy.contains("0.0% (0/120 packets · 30s)"));
        assert!(copy.contains("connection-1"));
        assert!(!copy.contains("192.168.1.20"));
        assert!(!copy.contains("studio.local"));
        assert!(!copy.contains("west.example"));
        assert!(!copy.contains("en0"));
        assert!(!copy.contains("Studio"));
        assert!(!copy.contains("fp-studio"));

        // Redacted diagnostics for the phone node itself is still non-empty and redacted.
        let phone_copy = projector.redacted_diagnostics(THIS_IPHONE_NODE_ID, None);
        assert!(phone_copy.contains("Shaman network diagnostics (redacted)"));
        assert!(!phone_copy.contains("192.168.1.20"));
        assert!(!phone_copy.contains("en0"));
    }

    #[test]
    fn denial_and_wake_withdraw_discovery_groups_while_retaining_known_connections() {
        let mut projector = NetworkMapProjector::new();
        let studio = server_input("fp-studio", "Studio");
        let relay_conn = live_conn(
            "conn-a",
            "fp-studio",
            "path-relay",
            ServingPathKind::RelayQuic,
            vec![],
        );
        let discovery = LocalDiscoverySnapshot {
            standing: LocalDiscoveryStanding::Active,
            browse_generation: 1,
            correlation_support: shaman_protocol::LocalDiscoveryPlatformSupport::Unsupported,
            groups: vec![LocalDiscoveryInterfaceGroup {
                interface_index: 4,
                interface_name: "en0".to_owned(),
                interface_kind: LocalDiscoveryInterfaceKind::PhysicalWifi,
                interface_description: Some("Wi-Fi".to_owned()),
                wifi_name: None,
                browse_generation: 1,
                continuity_generation: 1,
                freshest_age_ms: 2_000,
                associations: vec![LocalDiscoveryAssociation {
                    fingerprint: "fp-studio".to_owned(),
                    remote_name: "Studio".to_owned(),
                    age_ms: 2_000,
                    expires_in_ms: 60_000,
                }],
            }],
            inferred_groups: Vec::new(),
        };

        // Confirmed denial withdraws discovery groups, shows Settings banner,
        // and retains the working relay connection.
        let denied_snap = projector.project_full(
            THIS_IPHONE_NODE_ID,
            std::slice::from_ref(&studio),
            std::slice::from_ref(&relay_conn),
            &LocalDiscoverySnapshot {
                standing: LocalDiscoveryStanding::DeniedOrDisabled,
                ..discovery.clone()
            },
            NetworkMapDiscoveryStanding::Denied,
            NetworkMapFreshness::Fresh,
            &HashMap::new(),
            None,
            &RemoteNetworkTopologySnapshot::default(),
            |_, _, _, _| false,
        );
        assert!(denied_snap.discovery_groups.is_empty());
        let banner = denied_snap
            .discovery_banner
            .as_ref()
            .expect("denial banner present");
        assert_eq!(banner.title, "Local network access denied");
        assert_eq!(banner.settings_label, "Open Settings");
        assert_eq!(denied_snap.servers[0].connections.len(), 1);
        assert_eq!(
            denied_snap.servers[0].connections[0].state,
            NetworkMapConnectionState::Active
        );

        // Wake withdraws old discovery groups even if stale data was passed.
        let wake_snap = projector.project_full(
            THIS_IPHONE_NODE_ID,
            std::slice::from_ref(&studio),
            std::slice::from_ref(&relay_conn),
            &discovery,
            NetworkMapDiscoveryStanding::Active,
            NetworkMapFreshness::Refreshing,
            &HashMap::new(),
            None,
            &RemoteNetworkTopologySnapshot::default(),
            |_, _, _, _| false,
        );
        assert!(wake_snap.discovery_groups.is_empty());
        assert_eq!(
            wake_snap.servers[0].connections[0].primary_latency_label,
            "Unconfirmed"
        );
        assert_eq!(wake_snap.servers[0].connections[0].latency_badge, None);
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
        let replaced = projector.project_full(
            THIS_IPHONE_NODE_ID,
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
            &LocalDiscoverySnapshot::default(),
            NetworkMapDiscoveryStanding::Idle,
            NetworkMapFreshness::Fresh,
            &replacements,
            None,
            &RemoteNetworkTopologySnapshot::default(),
            |_, _, _, _| false,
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
    fn words_never_mention_version_or_floor() {
        let words = network_map_words();
        for text in [
            &words.title,
            &words.open_from_device_label,
            &words.open_from_server_label,
            &words.empty_servers_message,
            &words.no_attempts_message,
            &words.no_recent_changes_message,
            &words.traffic_note,
            &words.offered_ways_note,
            &words.check_connectivity_label,
            &words.copy_diagnostics_label,
            &words.show_network_details_label,
            &words.selection_removed_announcement,
        ] {
            let lower = text.to_ascii_lowercase();
            assert!(!lower.contains("version"), "leaked version: {text}");
            assert!(!lower.contains("floor"), "leaked floor: {text}");
        }

        let mut projector = NetworkMapProjector::new();
        projector.set_low_data_mode(true);
        let low_data_snap = projector.project(&[], &[], NetworkMapFreshness::Fresh);
        let banner = low_data_snap
            .low_data_banner
            .expect("low data banner present");
        let lower = banner.to_ascii_lowercase();
        assert!(!lower.contains("version"), "leaked version: {banner}");
        assert!(!lower.contains("floor"), "leaked floor: {banner}");
    }

    #[test]
    fn low_data_mode_throttles_routine_measurements_but_delivers_handoffs_and_withdrawals_immediately()
     {
        let min_interval = Duration::from_millis(500);
        let tracker = NetworkMapTracker::new(min_interval);
        let studio = server_input("fp-studio", "Studio");
        let empty_discovery = LocalDiscoverySnapshot::default();
        let empty_remote = RemoteNetworkTopologySnapshot::default();
        let t0 = Instant::now();

        let make_conn = |latency_ms: u64, kind: ServingPathKind, backup_ready: bool| {
            let mut conn = live_conn(
                "conn-a",
                "fp-studio",
                if kind.is_relay() {
                    "path-relay"
                } else {
                    "path-wifi"
                },
                kind,
                if backup_ready {
                    vec![BackupPathObservation::ready(
                        "path-relay",
                        ServingPathKind::RelayQuic,
                    )]
                } else {
                    vec![]
                },
            );
            if let Some(primary) = conn.primary.as_mut() {
                primary.latency = PathLatencyReading::Measured {
                    smoothed_ms: latency_ms,
                    sample_age_ms: 1_000,
                };
            }
            conn
        };

        let rx = tracker.subscribe();
        tracker.refresh_on_connectivity_change_at(
            t0,
            THIS_IPHONE_NODE_ID,
            1,
            std::slice::from_ref(&studio),
            &[make_conn(14, ServingPathKind::DirectQuic, true)],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            &empty_remote,
            |_, _, _, _| false,
        );
        assert!(!rx.borrow().low_data_mode);
        assert_eq!(rx.borrow().low_data_banner, None);

        // Enable Low Data Mode without invalidating freshness.
        tracker.set_low_data_mode(
            true,
            THIS_IPHONE_NODE_ID,
            std::slice::from_ref(&studio),
            &[make_conn(14, ServingPathKind::DirectQuic, true)],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            &empty_remote,
            |_, _, _, _| false,
        );
        let after_low_data = rx.borrow().clone();
        assert!(after_low_data.low_data_mode);
        assert!(after_low_data.low_data_banner.is_some());
        assert_eq!(after_low_data.freshness, NetworkMapFreshness::Fresh);

        // Routine measurement-only change within `min_interval` is deferred
        // (held rather than dropped permanently).
        tracker.refresh_on_connectivity_change_at(
            t0 + Duration::from_millis(100),
            THIS_IPHONE_NODE_ID,
            2,
            std::slice::from_ref(&studio),
            &[make_conn(19, ServingPathKind::DirectQuic, true)],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            &empty_remote,
            |_, _, _, _| false,
        );
        assert_eq!(
            rx.borrow().revision,
            after_low_data.revision,
            "routine measurement-only update must be throttled inside Low Data Mode window"
        );
        assert!(tracker.deferred_deadline().is_some());
        assert!(
            !tracker.flush_deferred_at(t0 + Duration::from_millis(250)),
            "deferred reading must not flush before the window expires"
        );

        // Once the window expires, the held deferred reading flushes without
        // requiring another incoming event — never dropped permanently!
        let deadline = tracker.deferred_deadline().unwrap();
        assert!(
            tracker.flush_deferred_at(deadline),
            "held deferred measurement must flush once the Low Data Mode window expires"
        );
        let after_flush = rx.borrow().clone();
        assert!(after_flush.revision > after_low_data.revision);
        assert!(
            after_flush.servers[0].connections[0]
                .primary_latency_label
                .contains("19 ms")
        );
        assert!(tracker.deferred_deadline().is_none());

        // Another routine measurement update after the next window publishes too.
        let t_next = deadline + Duration::from_millis(600);
        tracker.refresh_on_connectivity_change_at(
            t_next,
            THIS_IPHONE_NODE_ID,
            3,
            std::slice::from_ref(&studio),
            &[make_conn(21, ServingPathKind::DirectQuic, true)],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            &empty_remote,
            |_, _, _, _| false,
        );
        let after_window = rx.borrow().clone();
        assert!(after_window.revision > after_flush.revision);
        assert!(
            after_window.servers[0].connections[0]
                .primary_latency_label
                .contains("21 ms")
        );

        // A handoff (Direct -> Relay, backup promoted) lands IMMEDIATELY even
        // 10ms after the last routine publish!
        tracker.refresh_on_connectivity_change_at(
            t_next + Duration::from_millis(10),
            THIS_IPHONE_NODE_ID,
            4,
            std::slice::from_ref(&studio),
            &[make_conn(45, ServingPathKind::RelayQuic, false)],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            &empty_remote,
            |_, _, _, _| false,
        );
        let after_handoff = rx.borrow().clone();
        assert!(after_handoff.revision > after_window.revision);
        assert!(
            after_handoff.servers[0].connections[0]
                .route_label
                .contains("Relay")
        );
        assert!(!after_handoff.servers[0].connections[0].has_ready_backup);

        // A withdrawal (server removed) also lands IMMEDIATELY even 5ms later.
        tracker.refresh_on_connectivity_change_at(
            t_next + Duration::from_millis(15),
            THIS_IPHONE_NODE_ID,
            5,
            &[],
            &[],
            &empty_discovery,
            NetworkMapDiscoveryStanding::Idle,
            &empty_remote,
            |_, _, _, _| false,
        );
        let after_withdrawal = rx.borrow().clone();
        assert!(after_withdrawal.revision > after_handoff.revision);
        assert!(after_withdrawal.servers.is_empty());
    }
}
