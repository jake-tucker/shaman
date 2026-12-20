//! Authorised remote network topology disclosure (`GET /v1/network/topology`,
//! `GET /v1/network/topology/events`) and shared viewer-side loopback
//! aggregation (`GET /v1/pairing/network/remote-topology`,
//! `GET /v1/pairing/network/remote-topology/events`) (Spec #1276 Phase 3,
//! #1249, #1250, #1295, #1296).
//!
//! Security, privacy, and liveness invariants enforced here:
//! - Reporter routes require live `PeerCapability::NetworkRead` (enforced by
//!   `serving::peer_access::PEER_ROUTES` and re-checked live in handlers, on
//!   every update, before sending any delayed/queued update, and on every
//!   heartbeat).
//! - Reporter routes inspect ONLY this server's own direct pairings where both
//!   endpoints have confirmed mutual sharing (`is_confirmed_shared`) and the
//!   pairing is not paused. Idle relationships and live connections (primary
//!   and validated backups, without work/session activity, addresses, or
//!   interfaces) are included.
//! - Filtering happens BEFORE forming identifiers, counts, sequence numbers,
//!   notifications, or errors: private/unconfirmed/paused pairings never
//!   advance `seq` or emit SSE events.
//! - No chained requests, no arbitrary identity lookup, and no forwarding of
//!   other machines' observations.
//! - Viewer loopback streams share ONE subscription per available authorised
//!   reporter across all open maps via [`SharedRemoteTopologyHub`], strictly
//!   over already-open standing outgoing connections (never dialling, probing,
//!   starting recovery, upgrading, setting viewing demand, or prolonging a
//!   retiring carrier), and cancel all remote subscriptions + clear all remote
//!   state as soon as the last map closes.
//! - Reporting heartbeats (10 s default) confirm delivery continuity only and
//!   never refresh path validation or peer response ages. Silence past 30 s or
//!   confirmed loss marks retained observations stale and withdraws live
//!   connection claims; stale evidence expires by 60 s from last valid
//!   progress. Known withdrawal purges immediately.
//! - Sustained observation traffic excluding initial snapshots is bounded to
//!   4 KiB/s per reporter and 32 KiB/s per viewer, prioritising withdrawals
//!   first, then handoffs, ahead of routine updates, with delays surfaced.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    ExistingTopologyFetch, ExistingTopologyStreamOpen, NetworkTopologyStreamItem,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
    time::Instant,
};

use super::{AppState, is_authenticated, session_error_response};
use crate::{
    protocol::{
        ConnectionDirection, ConnectionWorkState, DisclosedBackupEvidence, DisclosedBackupPath,
        DisclosedBackupState, DisclosedConnection, DisclosedConnectionState, DisclosedConnectivity,
        DisclosedDiagnosticReason, DisclosedDirection, DisclosedHistoryEvent,
        DisclosedLatencyReading, DisclosedPath, DisclosedPathKind, DisclosedRelationship,
        DisclosedRelayLegCarrier, DisclosedTransitionKind, LiveConnectionRecord,
        MAX_HISTORY_EVENTS_PER_REMOTE, MAX_HISTORY_EVENTS_TOTAL, NETWORK_TOPOLOGY_CHANGED_EVENT,
        NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_HEARTBEAT_EVENT,
        NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE, NETWORK_TOPOLOGY_PATH,
        NETWORK_TOPOLOGY_SNAPSHOT_EVENT, NETWORK_TOPOLOGY_WITHDRAWN_EVENT, NetworkTopologyEvent,
        NetworkTopologyHeartbeat, NetworkTopologySnapshot, NetworkTopologyWithdrawalReason,
        NetworkTopologyWithdrawn, PeerCapability, REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT,
        REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH, REMOTE_NETWORK_TOPOLOGY_PATH,
        REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT, RedactedHistoryEntry, Remote,
        RemoteNetworkTopologySnapshot, RemoteStatus, RemoteTopologyReport, ReporterCoverage,
        ReporterCoverageState, SessionErrorCode, TopologyUpdatePriority, classify_topology_change,
        has_latency_refresh_delta, snapshots_structurally_equal,
    },
    serving::capability_refusal,
};

static NEXT_REMOTE_TOPOLOGY_REVISION: AtomicU64 = AtomicU64::new(1);
static SERVER_REMOTE_TOPOLOGY_EPOCH: OnceLock<u64> = OnceLock::new();
static SERVER_HISTORY_EVENT_SALT: OnceLock<[u8; 16]> = OnceLock::new();

fn server_remote_topology_epoch() -> u64 {
    *SERVER_REMOTE_TOPOLOGY_EPOCH.get_or_init(|| {
        let raw = uuid::Uuid::new_v4().as_u128();
        let folded = (raw as u64) ^ ((raw >> 64) as u64);
        folded.max(1)
    })
}

/// Computes a stable, opaque per-event identifier scoped to this reporting
/// server's process and `(direction, peer_fingerprint, raw_sequence)`.
///
/// Reconnecting viewers receive the exact same `event_id` for an already-seen
/// event (enabling deduplication without resetting expiry), while hidden
/// pairings never create observable sequence gaps (`#1250`, `#1252`, `#1299`).
fn opaque_history_event_id(
    direction: DisclosedDirection,
    peer_fingerprint: &str,
    raw_sequence: u64,
) -> String {
    let salt = SERVER_HISTORY_EVENT_SALT.get_or_init(|| *uuid::Uuid::new_v4().as_bytes());
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(salt);
    ctx.update(&[match direction {
        DisclosedDirection::Outgoing => 1,
        DisclosedDirection::Incoming => 2,
        DisclosedDirection::Unknown => 0,
    }]);
    ctx.update(peer_fingerprint.as_bytes());
    ctx.update(&raw_sequence.to_le_bytes());
    let digest = ctx.finish();
    let bytes = &digest.as_ref()[..8];
    let mut out = String::with_capacity(16);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get(NETWORK_TOPOLOGY_PATH, network_topology_snapshot)
        .get(NETWORK_TOPOLOGY_EVENTS_PATH, network_topology_events)
        .get(
            REMOTE_NETWORK_TOPOLOGY_PATH,
            remote_network_topology_snapshot,
        )
        .get(
            REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH,
            remote_network_topology_events,
        )
}

// ---------------------------------------------------------------------------
// Bounded token-bucket rate limiter with priority support (`#1250`, `#1296`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct TokenBucket {
    rate_bytes_per_sec: f64,
    burst_bytes: f64,
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(rate_bytes_per_sec: u64, burst_bytes: u64, now: Instant) -> Self {
        let rate = rate_bytes_per_sec.max(1) as f64;
        let burst = burst_bytes.max(1) as f64;
        Self {
            rate_bytes_per_sec: rate,
            burst_bytes: burst,
            tokens: burst,
            last_refill: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.rate_bytes_per_sec).min(self.burst_bytes);
            self.last_refill = now;
        }
    }

    /// Attempts to consume `bytes` at `priority`.
    ///
    /// - `Withdrawal` is never delayed (may borrow into bounded debt so
    ///   subsequent routine updates yield).
    /// - `Handoff` is prioritised ahead of `Routine` and may use up to one
    ///   extra burst of priority reserve so handoffs stay responsive.
    /// - `Routine` requires non-negative token availability.
    ///
    /// Returns `None` when allowed immediately, or `Some(wait)` when the
    /// caller should delay and coalesce until tokens replenish.
    fn try_consume(
        &mut self,
        bytes: usize,
        priority: TopologyUpdatePriority,
        now: Instant,
    ) -> Option<Duration> {
        self.refill(now);
        let cost = bytes.max(1) as f64;
        match priority {
            TopologyUpdatePriority::Withdrawal => {
                // Withdrawals are never delayed; account bytes (clamped to a
                // bounded floor) so routine traffic yields immediately after.
                self.tokens = (self.tokens - cost).max(-self.burst_bytes);
                None
            }
            TopologyUpdatePriority::Handoff => {
                // Handoffs run ahead of routine updates; allow while tokens
                // stay above `-burst/2`, otherwise wait only for the deficit.
                let handoff_floor = -(self.burst_bytes * 0.5);
                if self.tokens - cost >= handoff_floor {
                    self.tokens -= cost;
                    None
                } else {
                    let deficit = handoff_floor - (self.tokens - cost);
                    Some(Duration::from_secs_f64(
                        (deficit / self.rate_bytes_per_sec).max(0.001),
                    ))
                }
            }
            TopologyUpdatePriority::Routine => {
                if self.tokens >= cost {
                    self.tokens -= cost;
                    None
                } else {
                    let deficit = cost - self.tokens;
                    Some(Duration::from_secs_f64(
                        (deficit / self.rate_bytes_per_sec).max(0.001),
                    ))
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reporter side (`GET /v1/network/topology` & `/events`)
// ---------------------------------------------------------------------------

/// Verifies local API authentication and, when the request arrived through the
/// Serving proxy from an enrolled Peer, re-checks that the Peer still exists,
/// is not paused, and holds live `PeerCapability::NetworkRead`.
///
/// Returns `Ok(Some(peer_fingerprint))` for an authorised Peer, or `Ok(None)`
/// for a loopback client.
#[allow(clippy::result_large_err)]
fn verify_live_network_read(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<String>, Response> {
    if !is_authenticated(headers, &state.descriptor.token) {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    }
    let forwarded = state.serving.forwarded_peer(headers).map_err(|_| {
        session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "Invalid peer forwarding header.",
        )
    })?;
    let Some(peer) = forwarded else {
        return Ok(None);
    };
    if !peer_has_live_network_read(state, &peer.fingerprint) {
        return Err(capability_refusal(PeerCapability::NetworkRead));
    }
    Ok(Some(peer.fingerprint))
}

fn peer_has_live_network_read(state: &AppState, peer_fingerprint: &str) -> bool {
    state.serving.list_peers().into_iter().any(|live| {
        live.fingerprint == peer_fingerprint
            && live.grant.grant().is_some_and(|grant| {
                !grant.is_paused() && grant.allows(PeerCapability::NetworkRead)
            })
    })
}

/// Per-subscription opaque identifier translator (`#1250`, `#1296`).
///
/// Maps process-local `connection_id` and `path_id` strings to sequential
/// subscription-local opaque IDs (`"c1"`, `"c2"`, ..., `"p1"`, `"p2"`, ...)
/// strictly AFTER authorization and mutual-sharing filtering, so hidden
/// pairings or connections never advance any counter seen by the viewer.
/// Promotion preserves the same opaque connection and path IDs within the
/// subscription, while replacement mints a fresh opaque connection ID.
#[derive(Default)]
struct SubscriptionIdTranslator {
    next_conn_seq: u64,
    next_path_seq: u64,
    conn_ids: HashMap<String, String>,
    path_ids: HashMap<String, String>,
}

impl SubscriptionIdTranslator {
    fn translate_conn(&mut self, local_id: &str) -> String {
        if let Some(existing) = self.conn_ids.get(local_id) {
            return existing.clone();
        }
        self.next_conn_seq = self.next_conn_seq.saturating_add(1);
        let opaque = format!("c{}", self.next_conn_seq);
        self.conn_ids.insert(local_id.to_owned(), opaque.clone());
        opaque
    }

    fn translate_path(&mut self, local_id: &str) -> String {
        if let Some(existing) = self.path_ids.get(local_id) {
            return existing.clone();
        }
        self.next_path_seq = self.next_path_seq.saturating_add(1);
        let opaque = format!("p{}", self.next_path_seq);
        self.path_ids.insert(local_id.to_owned(), opaque.clone());
        opaque
    }

    /// Prunes closed local IDs while keeping monotonic sequence counters so
    /// replacement connections/paths never reuse a retired opaque ID.
    fn retain_live(&mut self, live_conns: &HashSet<&str>, live_paths: &HashSet<&str>) {
        self.conn_ids
            .retain(|local_id, _| live_conns.contains(local_id.as_str()));
        self.path_ids
            .retain(|local_id, _| live_paths.contains(local_id.as_str()));
    }
}

/// Converts a local [`LiveConnectionRecord`] into a Pairing-wire
/// [`DisclosedConnection`] using `translator` so process-local counters never
/// cross the Pairing wire (`#1250`, `#1296`).
fn disclosed_connection_from_live(
    record: &LiveConnectionRecord,
    translator: &mut SubscriptionIdTranslator,
) -> DisclosedConnection {
    let state = match record.work_state {
        ConnectionWorkState::Draining => DisclosedConnectionState::Draining,
        ConnectionWorkState::CarryingWork | ConnectionWorkState::Idle => {
            DisclosedConnectionState::Active
        }
        ConnectionWorkState::Unknown => DisclosedConnectionState::Unknown,
    };
    let primary = record.primary.as_ref().map(|p| DisclosedPath {
        path_id: translator.translate_path(&p.path_id),
        kind: DisclosedPathKind::from(p.kind),
        reporter_leg_carrier: p.this_device_carrier.map(DisclosedRelayLegCarrier::from),
        peer_leg_carrier: p.remote_carrier.map(DisclosedRelayLegCarrier::from),
        latency: Some(DisclosedLatencyReading::from(p.latency)),
    });
    let mut sorted_backups: Vec<&crate::protocol::BackupPathObservation> =
        record.backups.iter().collect();
    sorted_backups.sort_by(|a, b| a.path_id.cmp(&b.path_id));
    let mut backups: Vec<DisclosedBackupPath> = sorted_backups
        .into_iter()
        .map(|b| DisclosedBackupPath {
            path_id: translator.translate_path(&b.path_id),
            kind: DisclosedPathKind::from(b.kind),
            reporter_leg_carrier: b.this_device_carrier.map(DisclosedRelayLegCarrier::from),
            peer_leg_carrier: b.remote_carrier.map(DisclosedRelayLegCarrier::from),
            state: DisclosedBackupState::from(b.state),
            latency: Some(DisclosedLatencyReading::from(b.latency)),
        })
        .collect();
    backups.sort_by(|a, b| a.path_id.cmp(&b.path_id));
    DisclosedConnection {
        connection_id: translator.translate_conn(&record.connection_id),
        correlation_id: record.correlation_id.clone(),
        state,
        primary,
        backups,
        backup_evidence: DisclosedBackupEvidence::from(record.backup_evidence),
    }
}

/// Converts a local [`RedactedHistoryEntry`] into a Pairing-wire
/// [`DisclosedHistoryEvent`] when its transition is permitted for third-party
/// disclosure (`#1252`, `#1299`).
///
/// Local-only transitions (`CheckCompleted`, `BindFailed`, `AccessChanged`,
/// `Incompatible`, `Unknown`) return `None`, and local-only/admin/session
/// diagnostic reasons are redacted to `DisclosedDiagnosticReason::None`.
fn disclosed_history_event_from_local(
    direction: DisclosedDirection,
    peer_fingerprint: &str,
    entry: &RedactedHistoryEntry,
    translator: &mut SubscriptionIdTranslator,
    retained_conn_ids: &mut HashSet<String>,
) -> Option<DisclosedHistoryEvent> {
    let transition = DisclosedTransitionKind::from_local(entry.transition)?;
    let connection_id = entry.connection_id.as_deref().map(|local_id| {
        retained_conn_ids.insert(local_id.to_owned());
        translator.translate_conn(local_id)
    });
    let replacement_connection_id = entry.replacement_connection_id.as_deref().map(|local_id| {
        retained_conn_ids.insert(local_id.to_owned());
        translator.translate_conn(local_id)
    });
    Some(DisclosedHistoryEvent {
        event_id: opaque_history_event_id(direction, peer_fingerprint, entry.sequence),
        connection_id,
        transition,
        previous_path: entry.previous_path.map(DisclosedPathKind::from),
        path: entry.path.map(DisclosedPathKind::from),
        carrier: entry.carrier.map(DisclosedRelayLegCarrier::from),
        reason: DisclosedDiagnosticReason::from_local(entry.reason),
        replacement_connection_id,
        repeat_count: entry.repeat_count.max(1),
        elapsed_ms: entry.elapsed_ms,
    })
}

/// Builds a filtered [`NetworkTopologySnapshot`] strictly from this Server's
/// own direct pairings where both endpoints have confirmed sharing agreement
/// and the pairing is not paused.
///
/// Private, unconfirmed, paused, or revoked pairings are filtered out BEFORE
/// constructing any counts, identifiers, or ordering. Remotely discovered
/// relationships are never read or forwarded.
pub(crate) fn build_filtered_topology_snapshot(state: &AppState) -> NetworkTopologySnapshot {
    let mut translator = SubscriptionIdTranslator::default();
    build_filtered_topology_snapshot_with_translator(state, &mut translator)
}

fn build_filtered_topology_snapshot_with_translator(
    state: &AppState,
    translator: &mut SubscriptionIdTranslator,
) -> NetworkTopologySnapshot {
    let reporter_fingerprint = state
        .serving
        .redeemer()
        .own_fingerprint()
        .unwrap_or_default();
    let reporter_name = Some(shaman_pairing::machine_hostname());

    let live_outgoing = state.serving.redeemer().live_outgoing_connections();
    let live_incoming = state.serving.live_incoming_connections();

    // Index raw live connections by fingerprint without minting any opaque IDs
    // yet; IDs are minted ONLY for pairings that pass the sharing filter below.
    let mut raw_outgoing_by_fp: HashMap<&str, Vec<&LiveConnectionRecord>> = HashMap::new();
    for conn in &live_outgoing {
        if conn.direction == ConnectionDirection::Outgoing {
            raw_outgoing_by_fp
                .entry(conn.peer_fingerprint.as_str())
                .or_default()
                .push(conn);
        }
    }
    for conns in raw_outgoing_by_fp.values_mut() {
        conns.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
    }

    let mut raw_incoming_by_fp: HashMap<&str, Vec<&LiveConnectionRecord>> = HashMap::new();
    for conn in &live_incoming {
        if conn.direction == ConnectionDirection::Incoming {
            raw_incoming_by_fp
                .entry(conn.peer_fingerprint.as_str())
                .or_default()
                .push(conn);
        }
    }
    for conns in raw_incoming_by_fp.values_mut() {
        conns.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
    }

    // Outgoing pairings (this server -> remote), deduplicated per full
    // fingerprint so multiple local aliases to the same server emit one
    // directed relationship. Track the filtered alias names so permitted
    // history is collected strictly for disclosed pairings.
    let mut outgoing_by_fp: BTreeMap<String, (String, DisclosedConnectivity, Vec<String>)> =
        BTreeMap::new();
    for remote in state.serving.redeemer().committed_remotes() {
        if remote.status == RemoteStatus::Revoked {
            continue;
        }
        let paused = remote.grant().is_some_and(|g| g.is_paused());
        if !remote.network_sharing.is_confirmed_shared(paused) {
            continue;
        }
        let has_live = raw_outgoing_by_fp.contains_key(remote.fingerprint.as_str());
        let conn = if has_live {
            DisclosedConnectivity::Connected
        } else if remote.status == RemoteStatus::Unavailable {
            DisclosedConnectivity::Unavailable
        } else {
            DisclosedConnectivity::Idle
        };
        let remote_name = remote.name.clone();
        outgoing_by_fp
            .entry(remote.fingerprint.clone())
            .and_modify(|(name, existing_conn, aliases)| {
                if remote.name < *name {
                    *name = remote.name.clone();
                }
                if !aliases.contains(&remote_name) {
                    aliases.push(remote_name.clone());
                }
                if conn == DisclosedConnectivity::Connected {
                    *existing_conn = DisclosedConnectivity::Connected;
                } else if *existing_conn == DisclosedConnectivity::Unavailable
                    && conn == DisclosedConnectivity::Idle
                {
                    *existing_conn = DisclosedConnectivity::Idle;
                }
            })
            .or_insert_with(|| (remote.name, conn, vec![remote_name]));
    }

    // Incoming pairings (peer -> this server), deduplicated per full
    // fingerprint. Paused peers are always hidden from third-party reports.
    let mut incoming_by_fp: BTreeMap<String, (String, DisclosedConnectivity, Vec<String>)> =
        BTreeMap::new();
    for peer in state.serving.list_peers() {
        let paused = peer.grant.grant().is_some_and(|g| g.is_paused());
        if !peer.network_sharing.is_confirmed_shared(paused) {
            continue;
        }
        let has_live = raw_incoming_by_fp.contains_key(peer.fingerprint.as_str());
        let conn = if peer.connected || has_live {
            DisclosedConnectivity::Connected
        } else {
            DisclosedConnectivity::Idle
        };
        let peer_id = peer.id.clone();
        incoming_by_fp
            .entry(peer.fingerprint.clone())
            .and_modify(|(name, existing_conn, peer_ids)| {
                if peer.name < *name {
                    *name = peer.name.clone();
                }
                if !peer_ids.contains(&peer_id) {
                    peer_ids.push(peer_id.clone());
                }
                if conn == DisclosedConnectivity::Connected {
                    *existing_conn = DisclosedConnectivity::Connected;
                }
            })
            .or_insert_with(|| (peer.name, conn, vec![peer_id]));
    }

    let history_arc = state.serving.redeemer().shared_connectivity_history();
    let history_now_ms = (state.serving.redeemer().shared_history_clock())();

    let mut live_disclosed_conns: HashSet<String> = HashSet::new();
    let mut live_disclosed_paths: HashSet<&str> = HashSet::new();
    let mut relationships = Vec::with_capacity(outgoing_by_fp.len() + incoming_by_fp.len());

    for (peer_fingerprint, (peer_name, connectivity, aliases)) in outgoing_by_fp {
        let mut connections = Vec::new();
        if let Some(raw_conns) = raw_outgoing_by_fp.get(peer_fingerprint.as_str()) {
            for raw in raw_conns {
                live_disclosed_conns.insert(raw.connection_id.clone());
                if let Some(p) = &raw.primary {
                    live_disclosed_paths.insert(p.path_id.as_str());
                }
                for b in &raw.backups {
                    live_disclosed_paths.insert(b.path_id.as_str());
                }
                connections.push(disclosed_connection_from_live(raw, translator));
            }
            connections.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
        }

        let (raw_history, mut history_truncated) = {
            let mut guard = history_arc
                .lock()
                .expect("connectivity history lock is not poisoned");
            let mut entries = Vec::new();
            let mut truncated = false;
            for alias in &aliases {
                truncated |= guard.is_remote_truncated(ConnectionDirection::Outgoing, alias);
                entries.extend(guard.entries_for_remote(alias, history_now_ms));
            }
            (entries, truncated)
        };
        let mut recent_changes = Vec::new();
        let mut seen_event_ids = HashSet::new();
        for entry in &raw_history {
            if let Some(ev) = disclosed_history_event_from_local(
                DisclosedDirection::Outgoing,
                &peer_fingerprint,
                entry,
                translator,
                &mut live_disclosed_conns,
            ) && seen_event_ids.insert(ev.event_id.clone())
            {
                recent_changes.push(ev);
            }
        }
        recent_changes.sort_by(|a, b| {
            a.elapsed_ms
                .cmp(&b.elapsed_ms)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
        if recent_changes.len() > MAX_HISTORY_EVENTS_PER_REMOTE {
            recent_changes.truncate(MAX_HISTORY_EVENTS_PER_REMOTE);
            history_truncated = true;
        }

        relationships.push(DisclosedRelationship {
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint,
            peer_name,
            connectivity,
            connections,
            recent_changes,
            history_truncated,
        });
    }
    for (peer_fingerprint, (peer_name, connectivity, peer_ids)) in incoming_by_fp {
        let mut connections = Vec::new();
        if let Some(raw_conns) = raw_incoming_by_fp.get(peer_fingerprint.as_str()) {
            for raw in raw_conns {
                live_disclosed_conns.insert(raw.connection_id.clone());
                if let Some(p) = &raw.primary {
                    live_disclosed_paths.insert(p.path_id.as_str());
                }
                for b in &raw.backups {
                    live_disclosed_paths.insert(b.path_id.as_str());
                }
                connections.push(disclosed_connection_from_live(raw, translator));
            }
            connections.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
        }

        let (raw_history, mut history_truncated) = {
            let mut guard = history_arc
                .lock()
                .expect("connectivity history lock is not poisoned");
            let mut entries = Vec::new();
            let mut truncated = false;
            for peer_id in &peer_ids {
                truncated |= guard.is_remote_truncated(ConnectionDirection::Incoming, peer_id);
                entries.extend(guard.entries_for_incoming_peer(peer_id, history_now_ms));
            }
            (entries, truncated)
        };
        let mut recent_changes = Vec::new();
        let mut seen_event_ids = HashSet::new();
        for entry in &raw_history {
            if let Some(ev) = disclosed_history_event_from_local(
                DisclosedDirection::Incoming,
                &peer_fingerprint,
                entry,
                translator,
                &mut live_disclosed_conns,
            ) && seen_event_ids.insert(ev.event_id.clone())
            {
                recent_changes.push(ev);
            }
        }
        recent_changes.sort_by(|a, b| {
            a.elapsed_ms
                .cmp(&b.elapsed_ms)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
        if recent_changes.len() > MAX_HISTORY_EVENTS_PER_REMOTE {
            recent_changes.truncate(MAX_HISTORY_EVENTS_PER_REMOTE);
            history_truncated = true;
        }

        relationships.push(DisclosedRelationship {
            direction: DisclosedDirection::Incoming,
            peer_fingerprint,
            peer_name,
            connectivity,
            connections,
            recent_changes,
            history_truncated,
        });
    }

    let live_conn_refs: HashSet<&str> = live_disclosed_conns.iter().map(String::as_str).collect();
    translator.retain_live(&live_conn_refs, &live_disclosed_paths);

    NetworkTopologySnapshot {
        reporter_fingerprint,
        reporter_name,
        relationships,
    }
}

/// `GET /v1/network/topology` — filtered snapshot of this Server's own
/// mutually shared directed pairings.
async fn network_topology_snapshot(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = verify_live_network_read(&state, &headers) {
        return response;
    }
    Json(build_filtered_topology_snapshot(&state)).into_response()
}

/// `GET /v1/network/topology/events` — SSE stream of numbered filtered
/// topology snapshots, prioritised bounded updates (4 KiB/s sustained
/// excluding initial snapshot), 10 s reporting heartbeats, and immediate
/// withdrawal on access loss (`#1295`, `#1296`).
async fn network_topology_events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let viewer_fingerprint = match verify_live_network_read(&state, &headers) {
        Ok(fp) => fp,
        Err(response) => return response,
    };
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };

    // Subscribe to all local change watches BEFORE taking the initial snapshot
    // so changes racing with snapshot assembly are not missed.
    let mut remote_changes = state.serving.redeemer().listing_changes();
    let mut peer_changes = state.serving.peer_listing().changes();
    let mut outgoing_conn_changes = state.serving.redeemer().connectivity_changes();
    let mut incoming_conn_changes = state.serving.incoming_connectivity_changes();
    remote_changes.mark_unchanged();
    peer_changes.mark_unchanged();
    let _ = *outgoing_conn_changes.borrow_and_update();
    let _ = *incoming_conn_changes.borrow_and_update();

    let mut translator = SubscriptionIdTranslator::default();
    let initial_snapshot =
        build_filtered_topology_snapshot_with_translator(&state, &mut translator);
    let now = Instant::now();
    let heartbeat_interval = state.timings.remote_topology_heartbeat_interval;
    let latency_refresh_interval = state.timings.remote_topology_latency_refresh_interval;
    let bucket = TokenBucket::new(
        state.timings.remote_topology_reporter_bytes_per_sec,
        state.timings.remote_topology_reporter_burst_bytes,
        now,
    );
    let keepalive = KeepAlive::new().interval(state.timings.sse_keepalive_interval);

    struct StreamState {
        state: AppState,
        viewer_fingerprint: Option<String>,
        translator: SubscriptionIdTranslator,
        initial_pending: bool,
        withdrawn_sent: bool,
        last_sent: NetworkTopologySnapshot,
        seq: u64,
        bucket: TokenBucket,
        pending_flush_at: Option<Instant>,
        pending_latency_refresh: bool,
        heartbeat_interval: Duration,
        next_heartbeat_at: Instant,
        latency_refresh_interval: Duration,
        next_latency_refresh_at: Instant,
        remote_changes: watch::Receiver<u64>,
        peer_changes: watch::Receiver<u64>,
        outgoing_conn_changes: watch::Receiver<u64>,
        incoming_conn_changes: watch::Receiver<u64>,
        shutdown: watch::Receiver<Option<crate::protocol::ServerShutdown>>,
    }

    let initial_state = StreamState {
        state,
        viewer_fingerprint,
        translator,
        initial_pending: true,
        withdrawn_sent: false,
        last_sent: initial_snapshot,
        seq: 1,
        bucket,
        pending_flush_at: None,
        pending_latency_refresh: false,
        heartbeat_interval,
        next_heartbeat_at: now + heartbeat_interval,
        latency_refresh_interval,
        next_latency_refresh_at: now + latency_refresh_interval,
        remote_changes,
        peer_changes,
        outgoing_conn_changes,
        incoming_conn_changes,
        shutdown,
    };

    let stream = futures_util::stream::unfold(initial_state, |mut s| async move {
        if s.withdrawn_sent {
            return None;
        }
        if s.initial_pending {
            s.initial_pending = false;
            // Initial snapshot is excluded from the sustained 4 KiB/s budget.
            let payload = NetworkTopologyEvent {
                seq: s.seq,
                snapshot: s.last_sent.clone(),
                delayed: false,
            };
            let emitted_at = Instant::now();
            s.next_heartbeat_at = emitted_at + s.heartbeat_interval;
            s.next_latency_refresh_at = emitted_at + s.latency_refresh_interval;
            if let Ok(json) = serde_json::to_string(&payload) {
                let event = Event::default()
                    .event(NETWORK_TOPOLOGY_SNAPSHOT_EVENT)
                    .data(json);
                return Some((Ok::<Event, std::convert::Infallible>(event), s));
            }
        }
        loop {
            let local_changed = async {
                tokio::select! {
                    r = s.remote_changes.changed() => r.is_ok(),
                    r = s.peer_changes.changed() => r.is_ok(),
                    r = s.outgoing_conn_changes.changed() => r.is_ok(),
                    r = s.incoming_conn_changes.changed() => r.is_ok(),
                }
            };
            let flush_fut = async {
                match s.pending_flush_at {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let heartbeat_fut = tokio::time::sleep_until(s.next_heartbeat_at);
            let latency_refresh_fut = tokio::time::sleep_until(s.next_latency_refresh_at);

            enum Wake {
                Shutdown,
                LocalChanged(bool),
                FlushPending,
                LatencyRefresh,
                Heartbeat,
            }

            let wake = tokio::select! {
                biased;
                changed = s.shutdown.changed() => {
                    if changed.is_err() || s.shutdown.borrow().is_some() {
                        Wake::Shutdown
                    } else {
                        continue;
                    }
                }
                ok = local_changed => Wake::LocalChanged(ok),
                () = flush_fut => Wake::FlushPending,
                () = latency_refresh_fut => Wake::LatencyRefresh,
                () = heartbeat_fut => Wake::Heartbeat,
            };

            match wake {
                Wake::Shutdown => return None,
                Wake::LocalChanged(false) => return None,
                Wake::Heartbeat => {
                    if let Some(ref viewer_fp) = s.viewer_fingerprint
                        && !peer_has_live_network_read(&s.state, viewer_fp)
                    {
                        s.withdrawn_sent = true;
                        let payload = NetworkTopologyWithdrawn {
                            reason: NetworkTopologyWithdrawalReason::AccessRevoked,
                        };
                        if let Ok(json) = serde_json::to_string(&payload) {
                            let event = Event::default()
                                .event(NETWORK_TOPOLOGY_WITHDRAWN_EVENT)
                                .data(json);
                            return Some((Ok(event), s));
                        }
                        return None;
                    }
                    s.next_heartbeat_at = Instant::now() + s.heartbeat_interval;
                    let payload = NetworkTopologyHeartbeat {
                        seq: s.seq,
                        delayed: s.pending_flush_at.is_some(),
                    };
                    if let Ok(json) = serde_json::to_string(&payload) {
                        let event = Event::default()
                            .event(NETWORK_TOPOLOGY_HEARTBEAT_EVENT)
                            .data(json);
                        return Some((Ok(event), s));
                    }
                }
                Wake::LocalChanged(true) | Wake::FlushPending | Wake::LatencyRefresh => {
                    let is_latency_tick = matches!(wake, Wake::LatencyRefresh);
                    if is_latency_tick {
                        s.next_latency_refresh_at = Instant::now() + s.latency_refresh_interval;
                    }
                    // Re-check live `network:read` on every update, latency
                    // refresh, AND again before sending any delayed/queued
                    // update (`#1250`, `#1299`).
                    if let Some(ref viewer_fp) = s.viewer_fingerprint
                        && !peer_has_live_network_read(&s.state, viewer_fp)
                    {
                        s.withdrawn_sent = true;
                        let payload = NetworkTopologyWithdrawn {
                            reason: NetworkTopologyWithdrawalReason::AccessRevoked,
                        };
                        if let Ok(json) = serde_json::to_string(&payload) {
                            let event = Event::default()
                                .event(NETWORK_TOPOLOGY_WITHDRAWN_EVENT)
                                .data(json);
                            return Some((Ok(event), s));
                        }
                        return None;
                    }
                    let next = build_filtered_topology_snapshot_with_translator(
                        &s.state,
                        &mut s.translator,
                    );
                    let structurally_same = snapshots_structurally_equal(&s.last_sent, &next);
                    if is_latency_tick || s.pending_latency_refresh {
                        if structurally_same && !has_latency_refresh_delta(&s.last_sent, &next) {
                            if !is_latency_tick {
                                s.pending_flush_at = None;
                                s.pending_latency_refresh = false;
                            }
                            continue;
                        }
                    } else if structurally_same {
                        // Filter BEFORE forming sequence numbers or
                        // notifications: if no visible disclosed relationship,
                        // connection, or history changed structurally, emit
                        // nothing (preventing private pairings from advancing
                        // `seq`).
                        s.pending_flush_at = None;
                        continue;
                    }
                    let priority = classify_topology_change(&s.last_sent, &next);
                    let was_delayed = s.pending_flush_at.is_some();
                    let candidate = NetworkTopologyEvent {
                        seq: s.seq.saturating_add(1),
                        snapshot: next.clone(),
                        delayed: was_delayed,
                    };
                    let Ok(json) = serde_json::to_string(&candidate) else {
                        continue;
                    };
                    let now = Instant::now();
                    if let Some(wait) = s.bucket.try_consume(json.len(), priority, now) {
                        // Delay routine update until budget replenishes; future
                        // local changes will coalesce into this slot and
                        // withdrawals/handoffs will wake immediately.
                        s.pending_flush_at = Some(now + wait);
                        if is_latency_tick {
                            s.pending_latency_refresh = true;
                        }
                        continue;
                    }
                    s.pending_flush_at = None;
                    s.pending_latency_refresh = false;
                    s.seq = candidate.seq;
                    s.last_sent = next;
                    s.next_heartbeat_at = now + s.heartbeat_interval;
                    s.next_latency_refresh_at = now + s.latency_refresh_interval;
                    let event = Event::default()
                        .event(NETWORK_TOPOLOGY_CHANGED_EVENT)
                        .data(json);
                    return Some((Ok(event), s));
                }
            }
        }
    });

    Sse::new(stream).keep_alive(keepalive).into_response()
}

// ---------------------------------------------------------------------------
// Shared viewer-side loopback aggregation & coverage (`/v1/pairing/network/*`)
// ---------------------------------------------------------------------------

/// Process-wide hub on `AppState` that shares ONE upstream subscription per
/// available authorised reporter across all open maps on this Server and
/// cancels every upstream subscription + clears all remote state as soon as
/// the last map closes (`#1296`).
pub(super) struct SharedRemoteTopologyHub {
    inner: Arc<Mutex<SharedHubInner>>,
}

struct SharedHubInner {
    subscriber_count: usize,
    tx: watch::Sender<RemoteNetworkTopologySnapshot>,
    task: Option<JoinHandle<()>>,
}

struct SharedHubSubscription {
    inner: Arc<Mutex<SharedHubInner>>,
    rx: watch::Receiver<RemoteNetworkTopologySnapshot>,
}

impl Drop for SharedHubSubscription {
    fn drop(&mut self) {
        let mut guard = self.inner.lock().expect("shared topology hub lock");
        guard.subscriber_count = guard.subscriber_count.saturating_sub(1);
        if guard.subscriber_count == 0 {
            if let Some(task) = guard.task.take() {
                task.abort();
            }
            // Clear all remotely obtained topology, connections, and coverage
            // when the last map closes.
            let _ = guard.tx.send(RemoteNetworkTopologySnapshot::default());
        }
    }
}

impl SharedRemoteTopologyHub {
    pub(super) fn new() -> Self {
        let (tx, _) = watch::channel(RemoteNetworkTopologySnapshot::default());
        Self {
            inner: Arc::new(Mutex::new(SharedHubInner {
                subscriber_count: 0,
                tx,
                task: None,
            })),
        }
    }

    fn subscribe(&self, state: AppState) -> SharedHubSubscription {
        let mut guard = self.inner.lock().expect("shared topology hub lock");
        guard.subscriber_count = guard.subscriber_count.saturating_add(1);
        let rx = guard.tx.subscribe();
        if guard.task.is_none() {
            let tx = guard.tx.clone();
            let handle = tokio::spawn(async move {
                run_shared_topology_hub(state, tx).await;
            });
            guard.task = Some(handle);
        }
        SharedHubSubscription {
            inner: Arc::clone(&self.inner),
            rx,
        }
    }
}

#[derive(Clone, Debug)]
struct DistinctOutgoingServer {
    fingerprint: String,
    pin: Option<Fingerprint>,
    primary_name: String,
    static_block: Option<ReporterCoverageState>,
    /// Non-draining standing connection IDs currently open to this server.
    active_connection_ids: HashSet<String>,
}

impl DistinctOutgoingServer {
    fn has_existing_connection(&self) -> bool {
        !self.active_connection_ids.is_empty()
    }
}

fn distinct_outgoing_servers(state: &AppState) -> Vec<DistinctOutgoingServer> {
    let remotes = state.serving.redeemer().committed_remotes();
    let live_outgoing = state.serving.redeemer().live_outgoing_connections();
    let mut live_ids_by_fp: HashMap<&str, HashSet<String>> = HashMap::new();
    for conn in &live_outgoing {
        if conn.direction == ConnectionDirection::Outgoing
            && conn.work_state != ConnectionWorkState::Draining
        {
            live_ids_by_fp
                .entry(conn.peer_fingerprint.as_str())
                .or_default()
                .insert(conn.connection_id.clone());
        }
    }

    let mut by_fp: BTreeMap<String, Vec<Remote>> = BTreeMap::new();
    for remote in remotes {
        by_fp
            .entry(remote.fingerprint.clone())
            .or_default()
            .push(remote);
    }

    let mut servers = Vec::with_capacity(by_fp.len());
    for (fingerprint, mut group) in by_fp {
        group.sort_by(|a, b| a.name.cmp(&b.name));
        let primary_name = group[0].name.clone();
        let all_revoked = group.iter().all(|r| r.status == RemoteStatus::Revoked);
        let needs_remote_update = group.iter().any(|r| r.status == RemoteStatus::Behind);
        let needs_local_update = group.iter().any(|r| r.status == RemoteStatus::Ahead);
        let restricted = group.iter().any(|r| {
            r.grant()
                .is_some_and(|g| g.is_paused() || !g.allows(PeerCapability::NetworkRead))
        });

        let static_block = if all_revoked {
            Some(ReporterCoverageState::Unavailable)
        } else if needs_remote_update {
            Some(ReporterCoverageState::ReporterNeedsUpdate)
        } else if needs_local_update {
            Some(ReporterCoverageState::LocalNeedsUpdate)
        } else if restricted {
            Some(ReporterCoverageState::AccessRestricted)
        } else {
            None
        };

        let pin = Fingerprint::from_hex(&fingerprint).ok();
        let active_connection_ids = live_ids_by_fp
            .get(fingerprint.as_str())
            .cloned()
            .unwrap_or_default();
        servers.push(DistinctOutgoingServer {
            fingerprint,
            pin,
            primary_name,
            static_block,
            active_connection_ids,
        });
    }

    servers.sort_by(|a, b| {
        a.primary_name
            .to_ascii_lowercase()
            .cmp(&b.primary_name.to_ascii_lowercase())
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });
    servers
}

/// Loopback-only one-shot read of authorised remote topology and source
/// coverage across all distinct outgoing paired servers (strictly over
/// existing standing connections; never dials).
async fn remote_network_topology_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let servers = distinct_outgoing_servers(&state);
    let redeemer = state.serving.redeemer();
    let mut coverage = Vec::with_capacity(servers.len());
    let mut reports = Vec::new();

    for server in servers {
        if let Some(blocked) = server.static_block {
            coverage.push(ReporterCoverage {
                reporter_fingerprint: server.fingerprint,
                reporter_name: server.primary_name,
                state: blocked,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            });
            continue;
        }
        let Some(pin) = server.pin else {
            coverage.push(ReporterCoverage {
                reporter_fingerprint: server.fingerprint,
                reporter_name: server.primary_name,
                state: ReporterCoverageState::Unavailable,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            });
            continue;
        };
        match redeemer.fetch_existing_network_topology(pin).await {
            ExistingTopologyFetch::Snapshot(snap)
                if snap.reporter_fingerprint == server.fingerprint =>
            {
                let count = snap.relationships.len() as u32;
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    state: ReporterCoverageState::Reporting,
                    disclosed_relationship_count: count,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(0),
                    expires_in_ms: None,
                });
                let history_gap = snap.relationships.iter().any(|r| r.history_truncated);
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(0),
                    relationships: snap.relationships,
                    history_gap,
                });
            }
            ExistingTopologyFetch::Snapshot(_) | ExistingTopologyFetch::Unavailable => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::Unavailable,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
            ExistingTopologyFetch::NoExistingConnection => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::NoExistingConnection,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
            ExistingTopologyFetch::AccessRestricted => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::AccessRestricted,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
            ExistingTopologyFetch::ReporterNeedsUpdate => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::ReporterNeedsUpdate,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
            ExistingTopologyFetch::LocalNeedsUpdate => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::LocalNeedsUpdate,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
        }
    }

    let revision = NEXT_REMOTE_TOPOLOGY_REVISION.fetch_add(1, Ordering::AcqRel);
    Json(RemoteNetworkTopologySnapshot {
        server_epoch: server_remote_topology_epoch(),
        revision,
        coverage,
        reports,
    })
    .into_response()
}

enum WorkerMessage {
    Bound {
        reporter_fingerprint: String,
        generation: u64,
        connection_id: String,
        supports_heartbeats: bool,
    },
    Snapshot {
        reporter_fingerprint: String,
        generation: u64,
        event: NetworkTopologyEvent,
        wire_bytes: usize,
        is_initial: bool,
    },
    Heartbeat {
        reporter_fingerprint: String,
        generation: u64,
        delayed: bool,
        wire_bytes: usize,
    },
    GapDetected {
        reporter_fingerprint: String,
        generation: u64,
    },
    Withdrawn {
        reporter_fingerprint: String,
        generation: u64,
        reason: NetworkTopologyWithdrawalReason,
    },
    /// Sent IMMEDIATELY when an active stream ends, before any coverage
    /// refinement round-trip (`#1296`).
    StreamEnded {
        reporter_fingerprint: String,
        generation: u64,
    },
    /// Sent after refining why an ended stream closed (e.g. mid-stream
    /// `network:read` revocation -> `AccessRestricted`).
    CoverageRefined {
        reporter_fingerprint: String,
        generation: u64,
        state: ReporterCoverageState,
    },
    /// Sent when opening a new stream fails before any snapshot was received.
    OpenFailed {
        reporter_fingerprint: String,
        generation: u64,
        state: ReporterCoverageState,
    },
}

struct ActiveReporterWorker {
    generation: u64,
    bound_connection_id: Option<String>,
    supports_heartbeats: bool,
    handle: JoinHandle<()>,
}

impl Drop for ActiveReporterWorker {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct RetainedReport {
    snapshot: NetworkTopologySnapshot,
    last_snapshot_at: Instant,
    last_progress_at: Instant,
    stale: bool,
    supports_heartbeats: bool,
    reporter_delayed: bool,
    viewer_delayed: bool,
}

impl RetainedReport {
    fn withdraw_live_claims(&mut self) {
        for rel in &mut self.snapshot.relationships {
            rel.connections.clear();
        }
    }
}

/// Bounded viewer-side store for remotely obtained connectivity history
/// (`#1252`, `#1299`).
///
/// Enforces:
/// - 15-minute retention from each event's original occurrence time (never
///   reset on reconnect)
/// - at most 32 events per `(reporter_fingerprint, direction, peer_fingerprint)`
/// - at most 512 events total across all reporters
/// - deduplication by `(reporter_fingerprint, direction, peer_fingerprint, event_id)`
/// - immediate purge for withdrawn reporters or withdrawn relationships
/// - unrecoverable gap tracking on eviction, truncation, or stream gaps
#[derive(Clone, Debug)]
struct RetainedRemoteEvent {
    reporter_fingerprint: String,
    direction: DisclosedDirection,
    peer_fingerprint: String,
    event: DisclosedHistoryEvent,
    received_at: Instant,
    original_elapsed_ms: u64,
    order: u64,
}

impl RetainedRemoteEvent {
    fn effective_elapsed_ms(&self, now: Instant) -> u64 {
        let delta_ms = now
            .saturating_duration_since(self.received_at)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        self.original_elapsed_ms.saturating_add(delta_ms)
    }

    fn expires_at(&self, ttl_ms: u64) -> Instant {
        let remaining_ms = ttl_ms.saturating_sub(self.original_elapsed_ms);
        self.received_at + Duration::from_millis(remaining_ms)
    }
}

struct ViewerRemoteHistory {
    ttl_ms: u64,
    max_per_remote: usize,
    max_total: usize,
    next_order: u64,
    entries: Vec<RetainedRemoteEvent>,
    gapped_reporters: HashSet<String>,
}

impl ViewerRemoteHistory {
    fn new(ttl: Duration, max_per_remote: usize, max_total: usize) -> Self {
        Self {
            ttl_ms: ttl.as_millis().min(u128::from(u64::MAX)) as u64,
            max_per_remote: max_per_remote.max(1),
            max_total: max_total.max(1),
            next_order: 1,
            entries: Vec::new(),
            gapped_reporters: HashSet::new(),
        }
    }

    fn mark_gap(&mut self, reporter_fingerprint: &str) {
        self.gapped_reporters
            .insert(reporter_fingerprint.to_owned());
    }

    fn has_gap(&self, reporter_fingerprint: &str) -> bool {
        self.gapped_reporters.contains(reporter_fingerprint)
    }

    fn purge_reporter(&mut self, reporter_fingerprint: &str) {
        self.entries
            .retain(|entry| entry.reporter_fingerprint != reporter_fingerprint);
        self.gapped_reporters.remove(reporter_fingerprint);
    }

    fn retain_reporters(&mut self, active_fps: &HashSet<&str>) {
        self.entries
            .retain(|entry| active_fps.contains(entry.reporter_fingerprint.as_str()));
        self.gapped_reporters
            .retain(|fp| active_fps.contains(fp.as_str()));
    }

    fn clear_all(&mut self) {
        self.entries.clear();
        self.gapped_reporters.clear();
    }

    /// Prunes entries whose original age has exceeded `ttl_ms`. Returns `true`
    /// if any entry was removed.
    fn prune_expired(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        let ttl_ms = self.ttl_ms;
        self.entries
            .retain(|entry| entry.effective_elapsed_ms(now) <= ttl_ms);
        self.entries.len() != before
    }

    fn next_expiry_deadline(&self) -> Option<Instant> {
        let ttl_ms = self.ttl_ms;
        self.entries
            .iter()
            .map(|entry| entry.expires_at(ttl_ms))
            .min()
    }

    /// Reconciles one fresh filtered snapshot from `reporter_fingerprint`:
    /// - immediately purges history for any relationship no longer disclosed
    /// - deduplicates by `event_id` while preserving original age & expiry
    /// - enforces 15 min, 32/remote, and 512-total bounds (marking gaps on cap
    ///   eviction or reporter-signalled truncation)
    fn reconcile_snapshot(
        &mut self,
        reporter_fingerprint: &str,
        snapshot: &NetworkTopologySnapshot,
        now: Instant,
    ) {
        self.prune_expired(now);

        let disclosed_keys: HashSet<(DisclosedDirection, &str)> = snapshot
            .relationships
            .iter()
            .map(|r| (r.direction, r.peer_fingerprint.as_str()))
            .collect();

        // Purge history for any relationship that lost consent or disappeared.
        self.entries.retain(|entry| {
            entry.reporter_fingerprint != reporter_fingerprint
                || disclosed_keys.contains(&(entry.direction, entry.peer_fingerprint.as_str()))
        });

        for rel in &snapshot.relationships {
            if rel.history_truncated {
                self.gapped_reporters
                    .insert(reporter_fingerprint.to_owned());
            }
            for ev in &rel.recent_changes {
                if ev.elapsed_ms > self.ttl_ms {
                    continue;
                }
                if let Some(existing) = self.entries.iter_mut().find(|entry| {
                    entry.reporter_fingerprint == reporter_fingerprint
                        && entry.direction == rel.direction
                        && entry.peer_fingerprint == rel.peer_fingerprint
                        && entry.event.event_id == ev.event_id
                }) {
                    if ev.repeat_count > existing.event.repeat_count {
                        existing.event = ev.clone();
                        existing.received_at = now;
                        existing.original_elapsed_ms = ev.elapsed_ms;
                    } else {
                        // Same event seen again (e.g. after reconnect): keep
                        // original age and expiry deadline intact, updating
                        // only subscription-local opaque connection refs.
                        existing.event.connection_id = ev.connection_id.clone();
                        existing.event.replacement_connection_id =
                            ev.replacement_connection_id.clone();
                    }
                } else {
                    let order = self.next_order;
                    self.next_order = self.next_order.saturating_add(1);
                    self.entries.push(RetainedRemoteEvent {
                        reporter_fingerprint: reporter_fingerprint.to_owned(),
                        direction: rel.direction,
                        peer_fingerprint: rel.peer_fingerprint.clone(),
                        event: ev.clone(),
                        received_at: now,
                        original_elapsed_ms: ev.elapsed_ms,
                        order,
                    });
                }
            }
        }

        self.enforce_bounds(now);
    }

    fn enforce_bounds(&mut self, now: Instant) {
        // 1. Per-remote cap (32 per `(reporter, direction, peer)`).
        let mut per_remote_indices: HashMap<(String, DisclosedDirection, String), Vec<usize>> =
            HashMap::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            per_remote_indices
                .entry((
                    entry.reporter_fingerprint.clone(),
                    entry.direction,
                    entry.peer_fingerprint.clone(),
                ))
                .or_default()
                .push(idx);
        }
        let mut to_drop = HashSet::new();
        for ((reporter_fp, _, _), mut indices) in per_remote_indices {
            if indices.len() > self.max_per_remote {
                // Sort newest-first (smallest elapsed_ms, highest order).
                indices.sort_by(|&a, &b| {
                    let ea = &self.entries[a];
                    let eb = &self.entries[b];
                    ea.effective_elapsed_ms(now)
                        .cmp(&eb.effective_elapsed_ms(now))
                        .then_with(|| eb.order.cmp(&ea.order))
                });
                for &drop_idx in &indices[self.max_per_remote..] {
                    to_drop.insert(drop_idx);
                }
                self.gapped_reporters.insert(reporter_fp);
            }
        }
        if !to_drop.is_empty() {
            let mut idx = 0usize;
            self.entries.retain(|_| {
                let keep = !to_drop.contains(&idx);
                idx += 1;
                keep
            });
        }

        // 2. Global cap (512 total across all remotes).
        if self.entries.len() > self.max_total {
            self.entries.sort_by(|a, b| {
                a.effective_elapsed_ms(now)
                    .cmp(&b.effective_elapsed_ms(now))
                    .then_with(|| b.order.cmp(&a.order))
            });
            for dropped in self.entries.drain(self.max_total..) {
                self.gapped_reporters.insert(dropped.reporter_fingerprint);
            }
        }
    }

    fn events_for(
        &self,
        reporter_fingerprint: &str,
        direction: DisclosedDirection,
        peer_fingerprint: &str,
        now: Instant,
    ) -> Vec<DisclosedHistoryEvent> {
        let mut matched: Vec<(&RetainedRemoteEvent, u64)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                if entry.reporter_fingerprint == reporter_fingerprint
                    && entry.direction == direction
                    && entry.peer_fingerprint == peer_fingerprint
                {
                    let age = entry.effective_elapsed_ms(now);
                    if age <= self.ttl_ms {
                        return Some((entry, age));
                    }
                }
                None
            })
            .collect();
        matched.sort_by(|(a, age_a), (b, age_b)| {
            age_a
                .cmp(age_b)
                .then_with(|| b.order.cmp(&a.order))
                .then_with(|| a.event.event_id.cmp(&b.event.event_id))
        });
        matched
            .into_iter()
            .map(|(entry, age)| {
                let mut ev = entry.event.clone();
                ev.elapsed_ms = age;
                ev
            })
            .collect()
    }
}

struct PendingViewerUpdate {
    snapshot: NetworkTopologySnapshot,
    reporter_delayed: bool,
    wire_bytes: usize,
    priority: TopologyUpdatePriority,
    received_at: Instant,
}

struct RemoteTopologyAggregator {
    state: AppState,
    local_fingerprint: Option<String>,
    next_generation: u64,
    workers: HashMap<String, ActiveReporterWorker>,
    reports: HashMap<String, RetainedReport>,
    remote_history: ViewerRemoteHistory,
    worker_states: HashMap<String, ReporterCoverageState>,
    /// Generation of the most recently ended stream per reporter so late
    /// `CoverageRefined` messages from superseded generations are rejected.
    ended_generations: HashMap<String, u64>,
    viewer_bucket: TokenBucket,
    pending_viewer_updates: HashMap<String, PendingViewerUpdate>,
    pending_viewer_order: VecDeque<String>,
    pending_viewer_flush_at: Option<Instant>,
    tx: mpsc::UnboundedSender<WorkerMessage>,
}

impl RemoteTopologyAggregator {
    fn new(state: AppState, tx: mpsc::UnboundedSender<WorkerMessage>) -> Self {
        let now = Instant::now();
        let local_fingerprint = state.serving.redeemer().own_fingerprint().ok();
        let viewer_bucket = TokenBucket::new(
            state.timings.remote_topology_viewer_bytes_per_sec,
            state.timings.remote_topology_viewer_burst_bytes,
            now,
        );
        let remote_history = ViewerRemoteHistory::new(
            state.timings.remote_topology_history_ttl,
            MAX_HISTORY_EVENTS_PER_REMOTE,
            MAX_HISTORY_EVENTS_TOTAL,
        );
        Self {
            state,
            local_fingerprint,
            next_generation: 1,
            workers: HashMap::new(),
            reports: HashMap::new(),
            remote_history,
            worker_states: HashMap::new(),
            ended_generations: HashMap::new(),
            viewer_bucket,
            pending_viewer_updates: HashMap::new(),
            pending_viewer_order: VecDeque::new(),
            pending_viewer_flush_at: None,
            tx,
        }
    }

    /// Detects local identity replacement and immediately purges all workers,
    /// retained reports, pending updates, and remote history so delayed events
    /// from the prior identity lifetime are rejected (`#1252`, `#1299`).
    fn check_local_identity_change(&mut self) -> bool {
        let current = self.state.serving.redeemer().own_fingerprint().ok();
        if current != self.local_fingerprint {
            self.local_fingerprint = current;
            self.workers.clear();
            self.reports.clear();
            self.remote_history.clear_all();
            self.worker_states.clear();
            self.ended_generations.clear();
            self.pending_viewer_updates.clear();
            self.pending_viewer_order.clear();
            self.pending_viewer_flush_at = None;
            return true;
        }
        false
    }

    fn clear_pending_for(&mut self, fp: &str) {
        self.pending_viewer_updates.remove(fp);
        self.pending_viewer_order.retain(|item| item != fp);
        if self.pending_viewer_updates.is_empty() {
            self.pending_viewer_flush_at = None;
        }
    }

    /// Marks a reporter's retained observation stale and immediately withdraws
    /// its live connection claims (keeping relationships marked stale until
    /// `expire_after` from `last_progress_at`). Returns `true` if state changed.
    fn mark_stale_and_withdraw_live_claims(&mut self, fp: &str, now: Instant) -> bool {
        self.clear_pending_for(fp);
        let expire_after = self.state.timings.remote_topology_expire_after;
        if let Some(report) = self.reports.get_mut(fp) {
            if now.saturating_duration_since(report.last_progress_at) >= expire_after {
                self.reports.remove(fp);
                self.remote_history.purge_reporter(fp);
                self.worker_states
                    .insert(fp.to_owned(), ReporterCoverageState::Unavailable);
                return true;
            }
            let had_live = report
                .snapshot
                .relationships
                .iter()
                .any(|r| !r.connections.is_empty());
            let changed = !report.stale || had_live;
            report.stale = true;
            report.viewer_delayed = false;
            report.withdraw_live_claims();
            self.remote_history.mark_gap(fp);
            self.worker_states
                .insert(fp.to_owned(), ReporterCoverageState::Stale);
            return changed;
        }
        false
    }

    fn spawn_worker(&mut self, server: &DistinctOutgoingServer, stagger_delay: Duration) {
        let Some(pin) = server.pin else {
            return;
        };
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let fp = server.fingerprint.clone();
        let redeemer = self.state.serving.redeemer().clone();
        let tx = self.tx.clone();
        if !self.reports.contains_key(&fp) && !stagger_delay.is_zero() {
            self.worker_states
                .insert(fp.clone(), ReporterCoverageState::Delayed);
        }
        let handle = tokio::spawn(async move {
            if !stagger_delay.is_zero() {
                tokio::time::sleep(stagger_delay).await;
            }
            match redeemer.open_existing_network_topology_events(pin).await {
                ExistingTopologyStreamOpen::Stream(mut stream) => {
                    let supports_heartbeats = stream
                        .reporter_protocol_version()
                        .is_none_or(|v| v >= NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE);
                    let _ = tx.send(WorkerMessage::Bound {
                        reporter_fingerprint: fp.clone(),
                        generation,
                        connection_id: stream.connection_id().to_owned(),
                        supports_heartbeats,
                    });
                    let mut last_seq = 0u64;
                    let mut saw_initial = false;
                    while let Some(item) = stream.next_item().await {
                        match item {
                            NetworkTopologyStreamItem::Snapshot { event, wire_bytes } => {
                                if event.snapshot.reporter_fingerprint != fp {
                                    continue;
                                }
                                if saw_initial && event.seq <= last_seq {
                                    continue;
                                }
                                saw_initial = true;
                                last_seq = event.seq;
                                if tx
                                    .send(WorkerMessage::Snapshot {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        event,
                                        wire_bytes,
                                        is_initial: true,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            NetworkTopologyStreamItem::Changed { event, wire_bytes } => {
                                if event.snapshot.reporter_fingerprint != fp {
                                    continue;
                                }
                                if event.seq <= last_seq {
                                    // Reject superseded/duplicate reply.
                                    continue;
                                }
                                if last_seq > 0 && event.seq != last_seq.saturating_add(1) {
                                    // Sequence gap: withdraw live claims and
                                    // trigger resnapshot on an available carrier.
                                    let _ = tx.send(WorkerMessage::GapDetected {
                                        reporter_fingerprint: fp,
                                        generation,
                                    });
                                    return;
                                }
                                let is_initial = !saw_initial;
                                saw_initial = true;
                                last_seq = event.seq;
                                if tx
                                    .send(WorkerMessage::Snapshot {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        event,
                                        wire_bytes,
                                        is_initial,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            NetworkTopologyStreamItem::Heartbeat {
                                heartbeat,
                                wire_bytes,
                            } => {
                                if heartbeat.seq < last_seq {
                                    continue;
                                }
                                if last_seq > 0 && heartbeat.seq > last_seq {
                                    // Forward gap discovered via heartbeat.
                                    let _ = tx.send(WorkerMessage::GapDetected {
                                        reporter_fingerprint: fp,
                                        generation,
                                    });
                                    return;
                                }
                                if tx
                                    .send(WorkerMessage::Heartbeat {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        delayed: heartbeat.delayed,
                                        wire_bytes,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            NetworkTopologyStreamItem::Withdrawn(withdrawn) => {
                                let _ = tx.send(WorkerMessage::Withdrawn {
                                    reporter_fingerprint: fp,
                                    generation,
                                    reason: withdrawn.reason,
                                });
                                return;
                            }
                        }
                    }
                    // Immediately notify the hub BEFORE refining coverage so
                    // live claims / affected remote data are cleared at once
                    // without waiting on a probe (`#1296`).
                    drop(stream);
                    let _ = tx.send(WorkerMessage::StreamEnded {
                        reporter_fingerprint: fp.clone(),
                        generation,
                    });
                    let ended_state = match redeemer.fetch_existing_network_topology(pin).await {
                        ExistingTopologyFetch::AccessRestricted => {
                            ReporterCoverageState::AccessRestricted
                        }
                        ExistingTopologyFetch::ReporterNeedsUpdate => {
                            ReporterCoverageState::ReporterNeedsUpdate
                        }
                        ExistingTopologyFetch::LocalNeedsUpdate => {
                            ReporterCoverageState::LocalNeedsUpdate
                        }
                        ExistingTopologyFetch::NoExistingConnection => {
                            ReporterCoverageState::NoExistingConnection
                        }
                        ExistingTopologyFetch::Snapshot(_) | ExistingTopologyFetch::Unavailable => {
                            ReporterCoverageState::Unavailable
                        }
                    };
                    let _ = tx.send(WorkerMessage::CoverageRefined {
                        reporter_fingerprint: fp,
                        generation,
                        state: ended_state,
                    });
                }
                ExistingTopologyStreamOpen::NoExistingConnection => {
                    let _ = tx.send(WorkerMessage::OpenFailed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::NoExistingConnection,
                    });
                }
                ExistingTopologyStreamOpen::AccessRestricted => {
                    let _ = tx.send(WorkerMessage::OpenFailed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::AccessRestricted,
                    });
                }
                ExistingTopologyStreamOpen::ReporterNeedsUpdate => {
                    let _ = tx.send(WorkerMessage::OpenFailed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::ReporterNeedsUpdate,
                    });
                }
                ExistingTopologyStreamOpen::LocalNeedsUpdate => {
                    let _ = tx.send(WorkerMessage::OpenFailed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::LocalNeedsUpdate,
                    });
                }
                ExistingTopologyStreamOpen::Unavailable => {
                    let _ = tx.send(WorkerMessage::OpenFailed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::Unavailable,
                    });
                }
            }
        });
        self.workers.insert(
            server.fingerprint.clone(),
            ActiveReporterWorker {
                generation,
                bound_connection_id: None,
                supports_heartbeats: true,
                handle,
            },
        );
    }

    fn reconcile(&mut self) -> RemoteNetworkTopologySnapshot {
        let now = Instant::now();
        self.check_local_identity_change();
        let servers = distinct_outgoing_servers(&self.state);
        let active_fps: HashSet<&str> = servers.iter().map(|s| s.fingerprint.as_str()).collect();

        // Purge any reporter that was removed or replaced with a new identity.
        self.workers
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.reports
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.remote_history.retain_reporters(&active_fps);
        self.worker_states
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.ended_generations
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.pending_viewer_updates
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.pending_viewer_order
            .retain(|fp| active_fps.contains(fp.as_str()));

        let stagger_step = self.state.timings.remote_topology_stagger_step;
        let max_stagger = self.state.timings.remote_topology_max_stagger_delay;
        let mut newly_spawned: u32 = 0;

        for server in &servers {
            let can_subscribe = server.static_block.is_none()
                && server.has_existing_connection()
                && server.pin.is_some();

            if !can_subscribe {
                self.clear_pending_for(&server.fingerprint);
                if let Some(blocked) = server.static_block {
                    // Known withdrawal / pause / revoke / incompatibility:
                    // cancel worker and purge report + history immediately.
                    self.workers.remove(&server.fingerprint);
                    self.reports.remove(&server.fingerprint);
                    self.remote_history.purge_reporter(&server.fingerprint);
                    self.worker_states
                        .insert(server.fingerprint.clone(), blocked);
                } else if !server.has_existing_connection() {
                    // Carrier closed: withdraw live claims and mark retained
                    // observations stale (expiring by 60 s from last valid
                    // progress). Let any active worker drain its final buffered
                    // frame (such as `event: withdrawn`) and exit naturally
                    // rather than aborting it mid-drain.
                    if !self.mark_stale_and_withdraw_live_claims(&server.fingerprint, now) {
                        self.worker_states.insert(
                            server.fingerprint.clone(),
                            ReporterCoverageState::NoExistingConnection,
                        );
                    }
                }
                continue;
            }

            // If the carrier carrying this worker's SSE stream has retired or
            // started draining, release the subscription immediately so map
            // observation never prolongs a retiring carrier (`#1295`, `#1296`).
            if let Some(worker) = self.workers.get(&server.fingerprint)
                && let Some(bound_id) = worker.bound_connection_id.as_deref()
                && !server.active_connection_ids.contains(bound_id)
            {
                self.workers.remove(&server.fingerprint);
                self.mark_stale_and_withdraw_live_claims(&server.fingerprint, now);
            }

            // Eligible with an existing connection: ensure one shared worker.
            let should_spawn = !self.workers.contains_key(&server.fingerprint)
                && !matches!(
                    self.worker_states.get(&server.fingerprint),
                    Some(
                        ReporterCoverageState::AccessRestricted
                            | ReporterCoverageState::ReporterNeedsUpdate
                            | ReporterCoverageState::LocalNeedsUpdate
                    )
                );
            if should_spawn {
                let stagger = stagger_step.saturating_mul(newly_spawned).min(max_stagger);
                newly_spawned = newly_spawned.saturating_add(1);
                self.spawn_worker(server, stagger);
            }
        }

        self.build_snapshot(&servers, now)
    }

    fn apply_worker_message(
        &mut self,
        msg: WorkerMessage,
    ) -> Option<RemoteNetworkTopologySnapshot> {
        let now = Instant::now();
        if self.check_local_identity_change() {
            let servers = distinct_outgoing_servers(&self.state);
            return Some(self.build_snapshot(&servers, now));
        }
        let servers_snapshot = distinct_outgoing_servers(&self.state);
        match msg {
            WorkerMessage::Bound {
                reporter_fingerprint,
                generation,
                connection_id,
                supports_heartbeats,
            } => {
                if !servers_snapshot
                    .iter()
                    .any(|s| s.fingerprint == reporter_fingerprint)
                {
                    return None;
                }
                let worker = self.workers.get_mut(&reporter_fingerprint)?;
                if worker.generation != generation {
                    return None;
                }
                worker.bound_connection_id = Some(connection_id);
                worker.supports_heartbeats = supports_heartbeats;
                return None;
            }
            WorkerMessage::Snapshot {
                reporter_fingerprint,
                generation,
                event,
                wire_bytes,
                is_initial,
            } => {
                if !servers_snapshot
                    .iter()
                    .any(|s| s.fingerprint == reporter_fingerprint && s.static_block.is_none())
                {
                    return None;
                }
                let (active_gen, supports_heartbeats) = {
                    let worker = self.workers.get(&reporter_fingerprint)?;
                    (worker.generation, worker.supports_heartbeats)
                };
                if active_gen != generation {
                    return None;
                }
                let was_stale = self
                    .reports
                    .get(&reporter_fingerprint)
                    .is_some_and(|r| r.stale);
                if is_initial || was_stale {
                    // Initial snapshots (and recovery snapshots after
                    // staleness) are excluded from the 32 KiB/s viewer
                    // sustained budget and apply immediately.
                    self.clear_pending_for(&reporter_fingerprint);
                    self.remote_history.reconcile_snapshot(
                        &reporter_fingerprint,
                        &event.snapshot,
                        now,
                    );
                    self.reports.insert(
                        reporter_fingerprint.clone(),
                        RetainedReport {
                            snapshot: event.snapshot,
                            last_snapshot_at: now,
                            last_progress_at: now,
                            stale: false,
                            supports_heartbeats,
                            reporter_delayed: event.delayed,
                            viewer_delayed: false,
                        },
                    );
                    self.worker_states
                        .insert(reporter_fingerprint, ReporterCoverageState::Reporting);
                } else {
                    let priority = self
                        .reports
                        .get(&reporter_fingerprint)
                        .map(|existing| {
                            classify_topology_change(&existing.snapshot, &event.snapshot)
                        })
                        .unwrap_or(TopologyUpdatePriority::Handoff);
                    if let Some(wait) = self.viewer_bucket.try_consume(wire_bytes, priority, now) {
                        // Coalesce routine update per reporter and mark
                        // viewer-delayed so the UI surfaces capacity delays.
                        // Never clear `stale` here; stale reports already took
                        // the immediate recovery branch above.
                        if let Some(existing) = self.reports.get_mut(&reporter_fingerprint) {
                            existing.last_progress_at = now;
                            existing.reporter_delayed = event.delayed;
                            existing.viewer_delayed = true;
                        }
                        if !self
                            .pending_viewer_updates
                            .contains_key(&reporter_fingerprint)
                        {
                            self.pending_viewer_order
                                .push_back(reporter_fingerprint.clone());
                        }
                        self.pending_viewer_updates.insert(
                            reporter_fingerprint,
                            PendingViewerUpdate {
                                snapshot: event.snapshot,
                                reporter_delayed: event.delayed,
                                wire_bytes,
                                priority,
                                received_at: now,
                            },
                        );
                        let next_at = now + wait;
                        self.pending_viewer_flush_at = Some(
                            self.pending_viewer_flush_at
                                .map_or(next_at, |cur| cur.min(next_at)),
                        );
                    } else {
                        self.clear_pending_for(&reporter_fingerprint);
                        self.remote_history.reconcile_snapshot(
                            &reporter_fingerprint,
                            &event.snapshot,
                            now,
                        );
                        self.reports.insert(
                            reporter_fingerprint.clone(),
                            RetainedReport {
                                snapshot: event.snapshot,
                                last_snapshot_at: now,
                                last_progress_at: now,
                                stale: false,
                                supports_heartbeats,
                                reporter_delayed: event.delayed,
                                viewer_delayed: false,
                            },
                        );
                        self.worker_states
                            .insert(reporter_fingerprint, ReporterCoverageState::Reporting);
                    }
                }
            }
            WorkerMessage::Heartbeat {
                reporter_fingerprint,
                generation,
                delayed,
                wire_bytes,
            } => {
                let active_gen = self.workers.get(&reporter_fingerprint)?.generation;
                if active_gen != generation {
                    return None;
                }
                // Account tiny heartbeat bytes in the viewer bucket (never
                // delaying a heartbeat).
                let _ = self.viewer_bucket.try_consume(
                    wire_bytes,
                    TopologyUpdatePriority::Withdrawal,
                    now,
                );
                // Once staleness has withdrawn live connection claims, a
                // heartbeat alone MUST NEVER clear `stale` or restore
                // `Reporting` with empty connections; trigger a fresh snapshot
                // on an independently available carrier instead (`#1296`).
                if self
                    .reports
                    .get(&reporter_fingerprint)
                    .is_some_and(|r| r.stale)
                {
                    self.workers.remove(&reporter_fingerprint);
                    let servers = distinct_outgoing_servers(&self.state);
                    if let Some(server) = servers
                        .iter()
                        .find(|s| s.fingerprint == reporter_fingerprint)
                        && server.static_block.is_none()
                        && server.has_existing_connection()
                    {
                        self.spawn_worker(server, Duration::ZERO);
                    }
                    return None;
                }
                let mut changed = false;
                if let Some(report) = self.reports.get_mut(&reporter_fingerprint) {
                    report.last_progress_at = now;
                    report.supports_heartbeats = true;
                    if report.reporter_delayed != delayed {
                        report.reporter_delayed = delayed;
                        changed = true;
                    }
                }
                if !changed {
                    return None;
                }
            }
            WorkerMessage::GapDetected {
                reporter_fingerprint,
                generation,
            } => {
                let active_gen = self.workers.get(&reporter_fingerprint)?.generation;
                if active_gen != generation {
                    return None;
                }
                // Withdraw live claims immediately and mark stale on gap, then
                // resnapshot if an independently available carrier exists.
                self.workers.remove(&reporter_fingerprint);
                self.remote_history.mark_gap(&reporter_fingerprint);
                self.mark_stale_and_withdraw_live_claims(&reporter_fingerprint, now);
                let servers = distinct_outgoing_servers(&self.state);
                if let Some(server) = servers
                    .iter()
                    .find(|s| s.fingerprint == reporter_fingerprint)
                    && server.static_block.is_none()
                    && server.has_existing_connection()
                {
                    self.spawn_worker(server, Duration::ZERO);
                }
                return Some(self.build_snapshot(&servers, now));
            }
            WorkerMessage::Withdrawn {
                reporter_fingerprint,
                generation,
                reason,
            } => {
                // Only ignore if a strictly newer worker generation has
                // already taken over; never drop a withdrawal just because
                // `reconcile` already removed the draining carrier's worker.
                if let Some(worker) = self.workers.get(&reporter_fingerprint) {
                    if worker.generation != generation {
                        return None;
                    }
                    self.workers.remove(&reporter_fingerprint);
                } else if self
                    .ended_generations
                    .get(&reporter_fingerprint)
                    .is_some_and(|&ended| ended > generation)
                {
                    return None;
                }
                // Known withdrawal: purge immediately. Map known revocation to
                // `AccessRestricted` and unknown future reasons to
                // `Unavailable`.
                let state = match reason {
                    NetworkTopologyWithdrawalReason::AccessRevoked => {
                        ReporterCoverageState::AccessRestricted
                    }
                    NetworkTopologyWithdrawalReason::Unknown => ReporterCoverageState::Unavailable,
                };
                self.clear_pending_for(&reporter_fingerprint);
                self.reports.remove(&reporter_fingerprint);
                self.remote_history.purge_reporter(&reporter_fingerprint);
                self.worker_states.insert(reporter_fingerprint, state);
            }
            WorkerMessage::StreamEnded {
                reporter_fingerprint,
                generation,
            } => {
                let worker = self.workers.get_mut(&reporter_fingerprint)?;
                if worker.generation != generation {
                    return None;
                }
                // Keep the worker alive until `CoverageRefined` arrives so we
                // don't abort its in-flight `fetch_existing_network_topology`
                // check (`#1296`), while clearing its bound carrier ID.
                worker.bound_connection_id = None;
                self.ended_generations
                    .insert(reporter_fingerprint.clone(), generation);
                // Clear live connection claims & mark stale IMMEDIATELY before
                // coverage refinement finishes (`#1296`).
                if !self.mark_stale_and_withdraw_live_claims(&reporter_fingerprint, now) {
                    self.worker_states
                        .insert(reporter_fingerprint, ReporterCoverageState::Unavailable);
                }
            }
            WorkerMessage::CoverageRefined {
                reporter_fingerprint,
                generation,
                state,
            } => {
                // Ignore if a newer worker has already taken over or if this
                // does not match the ended generation.
                if let Some(worker) = self.workers.get(&reporter_fingerprint) {
                    if worker.generation != generation {
                        return None;
                    }
                    self.workers.remove(&reporter_fingerprint);
                } else if self.ended_generations.get(&reporter_fingerprint).copied()
                    != Some(generation)
                {
                    return None;
                }
                if matches!(
                    state,
                    ReporterCoverageState::AccessRestricted
                        | ReporterCoverageState::ReporterNeedsUpdate
                        | ReporterCoverageState::LocalNeedsUpdate
                ) {
                    // Known withdrawal / access restriction / incompatibility:
                    // purge the entire retained report and history immediately.
                    self.clear_pending_for(&reporter_fingerprint);
                    self.reports.remove(&reporter_fingerprint);
                    self.remote_history.purge_reporter(&reporter_fingerprint);
                    self.worker_states.insert(reporter_fingerprint, state);
                } else if !self.reports.contains_key(&reporter_fingerprint) {
                    self.worker_states.insert(reporter_fingerprint, state);
                }
            }
            WorkerMessage::OpenFailed {
                reporter_fingerprint,
                generation,
                state,
            } => {
                let active_gen = self.workers.get(&reporter_fingerprint)?.generation;
                if active_gen != generation {
                    return None;
                }
                self.workers.remove(&reporter_fingerprint);
                self.clear_pending_for(&reporter_fingerprint);
                if matches!(
                    state,
                    ReporterCoverageState::AccessRestricted
                        | ReporterCoverageState::ReporterNeedsUpdate
                        | ReporterCoverageState::LocalNeedsUpdate
                ) {
                    self.reports.remove(&reporter_fingerprint);
                    self.remote_history.purge_reporter(&reporter_fingerprint);
                    self.worker_states.insert(reporter_fingerprint, state);
                } else if !self.mark_stale_and_withdraw_live_claims(&reporter_fingerprint, now) {
                    self.worker_states.insert(reporter_fingerprint, state);
                }
            }
        }
        let servers = distinct_outgoing_servers(&self.state);
        Some(self.build_snapshot(&servers, now))
    }

    /// Drains any pending viewer-budget-delayed updates fairly round-robin
    /// (with higher priorities first) when tokens replenish.
    fn flush_pending_viewer_updates(&mut self) -> Option<RemoteNetworkTopologySnapshot> {
        let now = Instant::now();
        self.pending_viewer_flush_at = None;
        let mut applied_any = false;
        let mut min_wait: Option<Duration> = None;

        // Sort queued reporter fingerprints by highest priority first while
        // preserving round-robin order within the same priority tier.
        let mut order: Vec<String> = self.pending_viewer_order.drain(..).collect();
        order.sort_by(|a, b| {
            let pa = self
                .pending_viewer_updates
                .get(a)
                .map(|u| u.priority)
                .unwrap_or(TopologyUpdatePriority::Routine);
            let pb = self
                .pending_viewer_updates
                .get(b)
                .map(|u| u.priority)
                .unwrap_or(TopologyUpdatePriority::Routine);
            pb.cmp(&pa)
        });

        let mut remaining = VecDeque::new();
        for fp in order {
            let Some(update) = self.pending_viewer_updates.remove(&fp) else {
                continue;
            };
            if let Some(wait) =
                self.viewer_bucket
                    .try_consume(update.wire_bytes, update.priority, now)
            {
                min_wait = Some(min_wait.map_or(wait, |cur| cur.min(wait)));
                self.pending_viewer_updates.insert(fp.clone(), update);
                remaining.push_back(fp);
            } else {
                let supports_heartbeats = self
                    .workers
                    .get(&fp)
                    .map(|w| w.supports_heartbeats)
                    .unwrap_or(true);
                self.remote_history
                    .reconcile_snapshot(&fp, &update.snapshot, update.received_at);
                self.reports.insert(
                    fp.clone(),
                    RetainedReport {
                        snapshot: update.snapshot,
                        last_snapshot_at: update.received_at,
                        last_progress_at: update.received_at,
                        stale: false,
                        supports_heartbeats,
                        reporter_delayed: update.reporter_delayed,
                        viewer_delayed: false,
                    },
                );
                self.worker_states
                    .insert(fp, ReporterCoverageState::Reporting);
                applied_any = true;
            }
        }
        self.pending_viewer_order = remaining;
        if let Some(wait) = min_wait {
            self.pending_viewer_flush_at = Some(now + wait);
        }

        if applied_any {
            let servers = distinct_outgoing_servers(&self.state);
            Some(self.build_snapshot(&servers, now))
        } else {
            None
        }
    }

    /// Evaluates silence staleness (30 s default) and expiry (60 s default
    /// from last valid progress, including time before staleness) across all
    /// retained reports.
    ///
    /// Reporters on v157 (`!supports_heartbeats`) do not emit v158 reporting
    /// heartbeats, so healthy active v157 streams are never falsely marked
    /// stale or expired for silence; once a v157 stream actually drops
    /// (`report.stale == true`), normal expiry applies (`#1296`).
    fn evaluate_freshness(&mut self) -> Option<RemoteNetworkTopologySnapshot> {
        let now = Instant::now();
        let stale_after = self.state.timings.remote_topology_stale_after;
        let expire_after = self.state.timings.remote_topology_expire_after;

        let mut changed = self.remote_history.prune_expired(now);
        let mut expired_fps = Vec::new();

        for (fp, report) in &mut self.reports {
            // Skip silence staleness/expiry for healthy active v157 streams.
            if !report.supports_heartbeats && !report.stale && self.workers.contains_key(fp) {
                continue;
            }
            let elapsed = now.saturating_duration_since(report.last_progress_at);
            if elapsed >= expire_after {
                expired_fps.push(fp.clone());
                changed = true;
            } else if !report.stale && elapsed >= stale_after {
                report.stale = true;
                report.viewer_delayed = false;
                report.withdraw_live_claims();
                self.remote_history.mark_gap(fp);
                self.worker_states
                    .insert(fp.clone(), ReporterCoverageState::Stale);
                changed = true;
            }
        }

        for fp in expired_fps {
            self.reports.remove(&fp);
            self.remote_history.purge_reporter(&fp);
            self.clear_pending_for(&fp);
            self.worker_states
                .insert(fp, ReporterCoverageState::Unavailable);
        }

        if changed {
            let servers = distinct_outgoing_servers(&self.state);
            Some(self.build_snapshot(&servers, now))
        } else {
            None
        }
    }

    /// Computes the next freshness deadline (either staleness or expiry) across
    /// all retained reports so the hub sleeps precisely without busy-polling.
    fn next_freshness_deadline(&self) -> Option<Instant> {
        let stale_after = self.state.timings.remote_topology_stale_after;
        let expire_after = self.state.timings.remote_topology_expire_after;
        let mut earliest: Option<Instant> = self.remote_history.next_expiry_deadline();
        for (fp, report) in &self.reports {
            if !report.supports_heartbeats && !report.stale && self.workers.contains_key(fp) {
                continue;
            }
            let deadline = if !report.stale {
                (report.last_progress_at + stale_after).min(report.last_progress_at + expire_after)
            } else {
                report.last_progress_at + expire_after
            };
            earliest = Some(earliest.map_or(deadline, |cur| cur.min(deadline)));
        }
        earliest
    }

    fn build_snapshot(
        &self,
        servers: &[DistinctOutgoingServer],
        now: Instant,
    ) -> RemoteNetworkTopologySnapshot {
        let expire_after = self.state.timings.remote_topology_expire_after;
        let mut coverage = Vec::with_capacity(servers.len());
        let mut reports = Vec::new();
        for server in servers {
            if let Some(blocked) = server.static_block {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    state: blocked,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
                continue;
            }
            if let Some(retained) = self.reports.get(&server.fingerprint) {
                let count = retained.snapshot.relationships.len() as u32;
                let elapsed = now.saturating_duration_since(retained.last_progress_at);
                let age_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
                let delayed = retained.reporter_delayed || retained.viewer_delayed;
                let (state, expires_in_ms) = if retained.stale {
                    let rem = expire_after
                        .saturating_sub(elapsed)
                        .as_millis()
                        .min(u128::from(u64::MAX)) as u64;
                    (ReporterCoverageState::Stale, Some(rem))
                } else {
                    (ReporterCoverageState::Reporting, None)
                };
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    state,
                    disclosed_relationship_count: count,
                    stale: retained.stale,
                    delayed,
                    last_progress_age_ms: Some(age_ms),
                    expires_in_ms,
                });
                let snap_delta_ms = now
                    .saturating_duration_since(retained.last_snapshot_at)
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64;
                let mut relationships = retained.snapshot.relationships.clone();
                for rel in &mut relationships {
                    for conn in &mut rel.connections {
                        if let Some(p) = conn.primary.as_mut()
                            && let Some(lat) = p.latency.as_mut()
                        {
                            lat.advance_age_ms(snap_delta_ms);
                        }
                        for b in &mut conn.backups {
                            if let Some(lat) = b.latency.as_mut() {
                                lat.advance_age_ms(snap_delta_ms);
                            }
                        }
                    }
                    rel.recent_changes = self.remote_history.events_for(
                        &server.fingerprint,
                        rel.direction,
                        &rel.peer_fingerprint,
                        now,
                    );
                }
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    stale: retained.stale,
                    delayed,
                    last_progress_age_ms: Some(age_ms),
                    relationships,
                    history_gap: self.remote_history.has_gap(&server.fingerprint),
                });
            } else {
                let state = self
                    .worker_states
                    .get(&server.fingerprint)
                    .copied()
                    .unwrap_or(if server.has_existing_connection() {
                        ReporterCoverageState::Unavailable
                    } else {
                        ReporterCoverageState::NoExistingConnection
                    });
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    state,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: state == ReporterCoverageState::Delayed,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
        }
        let revision = NEXT_REMOTE_TOPOLOGY_REVISION.fetch_add(1, Ordering::AcqRel);
        RemoteNetworkTopologySnapshot {
            server_epoch: server_remote_topology_epoch(),
            revision,
            coverage,
            reports,
        }
    }
}

async fn run_shared_topology_hub(
    state: AppState,
    broadcast_tx: watch::Sender<RemoteNetworkTopologySnapshot>,
) {
    let Some(mut shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return;
    };

    let mut remote_changes = state.serving.redeemer().listing_changes();
    let mut outgoing_conn_changes = state.serving.redeemer().connectivity_changes();
    remote_changes.mark_unchanged();
    let _ = *outgoing_conn_changes.borrow_and_update();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut aggregator = RemoteTopologyAggregator::new(state, tx);
    let initial = aggregator.reconcile();
    let _ = broadcast_tx.send(initial);

    loop {
        let local_changed = async {
            tokio::select! {
                r = remote_changes.changed() => r.is_ok(),
                r = outgoing_conn_changes.changed() => r.is_ok(),
            }
        };
        let freshness_fut = async {
            match aggregator.next_freshness_deadline() {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        let viewer_flush_fut = async {
            match aggregator.pending_viewer_flush_at {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || shutdown.borrow().is_some() {
                    return;
                }
            }
            Some(msg) = rx.recv() => {
                if let Some(snapshot) = aggregator.apply_worker_message(msg) {
                    let _ = broadcast_tx.send(snapshot);
                }
            }
            () = viewer_flush_fut => {
                if let Some(snapshot) = aggregator.flush_pending_viewer_updates() {
                    let _ = broadcast_tx.send(snapshot);
                }
            }
            () = freshness_fut => {
                if let Some(snapshot) = aggregator.evaluate_freshness() {
                    let _ = broadcast_tx.send(snapshot);
                }
            }
            ok = local_changed => {
                if !ok {
                    return;
                }
                // Clear cached access/update refusal states when remotes or
                // connections change so resumed/updated servers can be picked
                // up automatically on their next existing carrier.
                aggregator.worker_states.retain(|_, st| {
                    matches!(*st, ReporterCoverageState::Reporting | ReporterCoverageState::Stale)
                });
                let snapshot = aggregator.reconcile();
                let _ = broadcast_tx.send(snapshot);
            }
        }
    }
}

/// Loopback-only SSE stream that attaches to this Server's shared
/// [`SharedRemoteTopologyHub`], sharing one subscription per available
/// authorised reporter across all open maps, purging immediately on withdrawal
/// or loss, and cancelling all remote subscriptions + clearing remote state as
/// soon as the last map closes (`#1295`, `#1296`).
async fn remote_network_topology_events(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };

    let sub = state.remote_topology_hub.subscribe(state.clone());
    let keepalive = KeepAlive::new().interval(state.timings.sse_keepalive_interval);

    struct LoopbackStreamState {
        sub: SharedHubSubscription,
        initial_sent: bool,
        last_sent_revision: u64,
        shutdown: watch::Receiver<Option<crate::protocol::ServerShutdown>>,
    }

    let stream_state = LoopbackStreamState {
        sub,
        initial_sent: false,
        last_sent_revision: 0,
        shutdown,
    };

    let stream = futures_util::stream::unfold(stream_state, |mut s| async move {
        if !s.initial_sent {
            // Wait until the hub publishes its first non-zero revision (if
            // this subscriber just started the hub).
            loop {
                let snap = s.sub.rx.borrow_and_update().clone();
                if snap.revision > 0 {
                    s.initial_sent = true;
                    s.last_sent_revision = snap.revision;
                    if let Ok(json) = serde_json::to_string(&snap) {
                        let event = Event::default()
                            .event(REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT)
                            .data(json);
                        return Some((Ok::<Event, std::convert::Infallible>(event), s));
                    }
                }
                tokio::select! {
                    biased;
                    changed = s.shutdown.changed() => {
                        if changed.is_err() || s.shutdown.borrow().is_some() {
                            return None;
                        }
                    }
                    res = s.sub.rx.changed() => {
                        if res.is_err() {
                            return None;
                        }
                    }
                }
            }
        }
        loop {
            tokio::select! {
                biased;
                changed = s.shutdown.changed() => {
                    if changed.is_err() || s.shutdown.borrow().is_some() {
                        return None;
                    }
                }
                res = s.sub.rx.changed() => {
                    if res.is_err() {
                        return None;
                    }
                    let snap = s.sub.rx.borrow_and_update().clone();
                    if snap.revision <= s.last_sent_revision {
                        continue;
                    }
                    s.last_sent_revision = snap.revision;
                    if let Ok(json) = serde_json::to_string(&snap) {
                        let event = Event::default()
                            .event(REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT)
                            .data(json);
                        return Some((Ok(event), s));
                    }
                }
            }
        }
    });

    Sse::new(stream).keep_alive(keepalive).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_bucket_enforces_sustained_budget_and_prioritises_withdrawals_then_handoffs() {
        let start = Instant::now();
        // 4 KiB/s reporter budget, 4 KiB burst.
        let mut bucket = TokenBucket::new(4096, 4096, start);

        // Initial 4 KiB routine update consumes the burst immediately.
        assert_eq!(
            bucket.try_consume(4096, TopologyUpdatePriority::Routine, start),
            None
        );

        // Next routine update must wait ~0.25 s for 1024 bytes at 4 KiB/s.
        let wait = bucket
            .try_consume(1024, TopologyUpdatePriority::Routine, start)
            .expect("routine update over 4 KiB/s budget must be delayed");
        assert!(wait >= Duration::from_millis(200));

        // Handoff is prioritised ahead of routine even while routine is delayed.
        assert_eq!(
            bucket.try_consume(1024, TopologyUpdatePriority::Handoff, start),
            None
        );

        // Withdrawal is never delayed even after burst + handoff reserve are spent.
        assert_eq!(
            bucket.try_consume(2048, TopologyUpdatePriority::Withdrawal, start),
            None
        );

        // After 1 second of refill, routine updates flow again within budget.
        let later = start + Duration::from_secs(2);
        assert_eq!(
            bucket.try_consume(1024, TopologyUpdatePriority::Routine, later),
            None
        );
    }

    #[test]
    fn subscription_id_translator_mints_sequential_opaque_ids_preserves_promotion_and_never_reuses()
    {
        let mut t = SubscriptionIdTranslator::default();
        // Process-local counters with huge gaps (e.g., hidden connections 1..6)
        // must map to strictly sequential "c1", "p1", "p2".
        assert_eq!(t.translate_conn("conn-out-7"), "c1");
        assert_eq!(t.translate_path("path-out-7-direct-1"), "p1");
        assert_eq!(t.translate_path("path-out-7-relay-2"), "p2");

        // Promotion keeps exact same opaque connection_id and path_id.
        assert_eq!(t.translate_conn("conn-out-7"), "c1");
        assert_eq!(t.translate_path("path-out-7-relay-2"), "p2");

        // Prune old connection when replaced; replacement gets "c2" (no gap, no reuse).
        t.retain_live(&HashSet::new(), &HashSet::new());
        assert_eq!(t.translate_conn("conn-out-42"), "c2");
        assert_eq!(t.translate_path("path-out-42-h2-9"), "p3");
    }

    #[test]
    fn viewer_remote_history_deduplicates_across_reconnects_and_preserves_original_expiry() {
        let ttl = Duration::from_secs(15 * 60);
        let mut store = ViewerRemoteHistory::new(ttl, 32, 512);
        let t0 = Instant::now();

        let make_snap = |elapsed_ms: u64, conn_id: &str| NetworkTopologySnapshot {
            reporter_fingerprint: "studio".to_owned(),
            reporter_name: Some("Studio".to_owned()),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: "nas".to_owned(),
                peer_name: "NAS".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: Vec::new(),
                recent_changes: vec![DisclosedHistoryEvent {
                    event_id: "evt-handoff-1".to_owned(),
                    connection_id: Some(conn_id.to_owned()),
                    transition: DisclosedTransitionKind::PathChanged,
                    previous_path: Some(DisclosedPathKind::DirectQuic),
                    path: Some(DisclosedPathKind::RelayQuic),
                    carrier: Some(DisclosedRelayLegCarrier::Udp),
                    reason: DisclosedDiagnosticReason::None,
                    replacement_connection_id: None,
                    repeat_count: 1,
                    elapsed_ms,
                }],
                history_truncated: false,
            }],
        };

        // Initial snapshot: event occurred 3 minutes ago (180_000 ms).
        store.reconcile_snapshot("studio", &make_snap(180_000, "c1"), t0);
        let after_first = store.events_for("studio", DisclosedDirection::Outgoing, "nas", t0);
        assert_eq!(after_first.len(), 1);
        assert_eq!(after_first[0].elapsed_ms, 180_000);

        // Reconnect #1 after 2 minutes: reporter sends same event_id with new subscription conn_id.
        let t1 = t0 + Duration::from_secs(120);
        store.reconcile_snapshot("studio", &make_snap(300_000, "c1-reconn1"), t1);
        // Reconnect #2 after another 2 minutes (even if reporter sent a smaller elapsed_ms,
        // viewer preserves original age and expiry deadline!).
        let t2 = t0 + Duration::from_secs(240);
        store.reconcile_snapshot("studio", &make_snap(10_000, "c1-reconn2"), t2);

        let after_reconn = store.events_for("studio", DisclosedDirection::Outgoing, "nas", t2);
        assert_eq!(after_reconn.len(), 1, "must deduplicate across reconnects");
        assert_eq!(
            after_reconn[0].elapsed_ms,
            180_000 + 240_000,
            "original age must be preserved across reconnects"
        );
        assert_eq!(
            after_reconn[0].connection_id.as_deref(),
            Some("c1-reconn2"),
            "subscription-local connection_id updates on reconnect"
        );

        // At t0 + 12 minutes (total age 15 minutes), still present; 1 ms later, expired!
        let at_expiry = t0 + Duration::from_secs(12 * 60);
        assert_eq!(
            store
                .events_for("studio", DisclosedDirection::Outgoing, "nas", at_expiry)
                .len(),
            1
        );
        let past_expiry = at_expiry + Duration::from_millis(1);
        assert!(store.prune_expired(past_expiry));
        assert!(
            store
                .events_for("studio", DisclosedDirection::Outgoing, "nas", past_expiry)
                .is_empty(),
            "must expire at original 15-minute deadline"
        );
    }

    #[test]
    fn viewer_remote_history_enforces_32_per_remote_and_512_total_and_marks_gaps() {
        let mut store = ViewerRemoteHistory::new(Duration::from_secs(15 * 60), 32, 512);
        let now = Instant::now();

        // 40 events for one remote -> capped to 32 and gap marked.
        let events: Vec<DisclosedHistoryEvent> = (0..40)
            .map(|i| DisclosedHistoryEvent {
                event_id: format!("e-{i}"),
                transition: DisclosedTransitionKind::PathChanged,
                elapsed_ms: i * 1_000,
                repeat_count: 1,
                ..Default::default()
            })
            .collect();
        let snap = NetworkTopologySnapshot {
            reporter_fingerprint: "r0".to_owned(),
            reporter_name: Some("R0".to_owned()),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: "p0".to_owned(),
                peer_name: "P0".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: Vec::new(),
                recent_changes: events,
                history_truncated: false,
            }],
        };
        store.reconcile_snapshot("r0", &snap, now);
        assert_eq!(
            store
                .events_for("r0", DisclosedDirection::Outgoing, "p0", now)
                .len(),
            32
        );
        assert!(store.has_gap("r0"));

        // 20 remotes * 32 events = 640 events -> capped at 512 total.
        let mut rels = Vec::new();
        for r in 0..20 {
            let evs: Vec<DisclosedHistoryEvent> = (0..32)
                .map(|i| DisclosedHistoryEvent {
                    event_id: format!("r{r}-e{i}"),
                    transition: DisclosedTransitionKind::Connected,
                    elapsed_ms: (r as u64) * 100 + i,
                    repeat_count: 1,
                    ..Default::default()
                })
                .collect();
            rels.push(DisclosedRelationship {
                direction: DisclosedDirection::Outgoing,
                peer_fingerprint: format!("peer-{r}"),
                peer_name: format!("Peer {r}"),
                connectivity: DisclosedConnectivity::Connected,
                connections: Vec::new(),
                recent_changes: evs,
                history_truncated: false,
            });
        }
        let big_snap = NetworkTopologySnapshot {
            reporter_fingerprint: "r1".to_owned(),
            reporter_name: Some("R1".to_owned()),
            relationships: rels,
        };
        store.reconcile_snapshot("r1", &big_snap, now);
        assert_eq!(store.entries.len(), 512);
        assert!(store.has_gap("r1"));

        // Purging r1 clears all its entries and its gap flag.
        store.purge_reporter("r1");
        assert!(!store.has_gap("r1"));
        assert!(
            store
                .events_for("r1", DisclosedDirection::Outgoing, "peer-0", now)
                .is_empty()
        );
    }
}
