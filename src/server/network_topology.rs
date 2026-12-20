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
        DisclosedDirection, DisclosedPath, DisclosedPathKind, DisclosedRelationship,
        DisclosedRelayLegCarrier, LiveConnectionRecord, NETWORK_TOPOLOGY_CHANGED_EVENT,
        NETWORK_TOPOLOGY_EVENTS_PATH, NETWORK_TOPOLOGY_HEARTBEAT_EVENT,
        NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE, NETWORK_TOPOLOGY_PATH,
        NETWORK_TOPOLOGY_SNAPSHOT_EVENT, NETWORK_TOPOLOGY_WITHDRAWN_EVENT, NetworkTopologyEvent,
        NetworkTopologyHeartbeat, NetworkTopologySnapshot, NetworkTopologyWithdrawalReason,
        NetworkTopologyWithdrawn, PeerCapability, REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT,
        REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH, REMOTE_NETWORK_TOPOLOGY_PATH,
        REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT, Remote, RemoteNetworkTopologySnapshot,
        RemoteStatus, RemoteTopologyReport, ReporterCoverage, ReporterCoverageState,
        SessionErrorCode, TopologyUpdatePriority, classify_topology_change,
    },
    serving::capability_refusal,
};

static NEXT_REMOTE_TOPOLOGY_REVISION: AtomicU64 = AtomicU64::new(1);
static SERVER_REMOTE_TOPOLOGY_EPOCH: OnceLock<u64> = OnceLock::new();

fn server_remote_topology_epoch() -> u64 {
    *SERVER_REMOTE_TOPOLOGY_EPOCH.get_or_init(|| {
        let raw = uuid::Uuid::new_v4().as_u128();
        let folded = (raw as u64) ^ ((raw >> 64) as u64);
        folded.max(1)
    })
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
        })
        .collect();
    backups.sort_by(|a, b| a.path_id.cmp(&b.path_id));
    DisclosedConnection {
        connection_id: translator.translate_conn(&record.connection_id),
        state,
        primary,
        backups,
        backup_evidence: DisclosedBackupEvidence::from(record.backup_evidence),
    }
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
    // directed relationship.
    let mut outgoing_by_fp: BTreeMap<String, (String, DisclosedConnectivity)> = BTreeMap::new();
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
        outgoing_by_fp
            .entry(remote.fingerprint.clone())
            .and_modify(|(name, existing_conn)| {
                if remote.name < *name {
                    *name = remote.name.clone();
                }
                if conn == DisclosedConnectivity::Connected {
                    *existing_conn = DisclosedConnectivity::Connected;
                } else if *existing_conn == DisclosedConnectivity::Unavailable
                    && conn == DisclosedConnectivity::Idle
                {
                    *existing_conn = DisclosedConnectivity::Idle;
                }
            })
            .or_insert((remote.name, conn));
    }

    // Incoming pairings (peer -> this server), deduplicated per full
    // fingerprint. Paused peers are always hidden from third-party reports.
    let mut incoming_by_fp: BTreeMap<String, (String, DisclosedConnectivity)> = BTreeMap::new();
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
        incoming_by_fp
            .entry(peer.fingerprint.clone())
            .and_modify(|(name, existing_conn)| {
                if peer.name < *name {
                    *name = peer.name.clone();
                }
                if conn == DisclosedConnectivity::Connected {
                    *existing_conn = DisclosedConnectivity::Connected;
                }
            })
            .or_insert((peer.name, conn));
    }

    let mut live_disclosed_conns: HashSet<&str> = HashSet::new();
    let mut live_disclosed_paths: HashSet<&str> = HashSet::new();
    let mut relationships = Vec::with_capacity(outgoing_by_fp.len() + incoming_by_fp.len());

    for (peer_fingerprint, (peer_name, connectivity)) in outgoing_by_fp {
        let mut connections = Vec::new();
        if let Some(raw_conns) = raw_outgoing_by_fp.get(peer_fingerprint.as_str()) {
            for raw in raw_conns {
                live_disclosed_conns.insert(raw.connection_id.as_str());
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
        relationships.push(DisclosedRelationship {
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint,
            peer_name,
            connectivity,
            connections,
        });
    }
    for (peer_fingerprint, (peer_name, connectivity)) in incoming_by_fp {
        let mut connections = Vec::new();
        if let Some(raw_conns) = raw_incoming_by_fp.get(peer_fingerprint.as_str()) {
            for raw in raw_conns {
                live_disclosed_conns.insert(raw.connection_id.as_str());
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
        relationships.push(DisclosedRelationship {
            direction: DisclosedDirection::Incoming,
            peer_fingerprint,
            peer_name,
            connectivity,
            connections,
        });
    }

    translator.retain_live(&live_disclosed_conns, &live_disclosed_paths);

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
        heartbeat_interval: Duration,
        next_heartbeat_at: Instant,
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
        heartbeat_interval,
        next_heartbeat_at: now + heartbeat_interval,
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
            s.next_heartbeat_at = Instant::now() + s.heartbeat_interval;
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

            enum Wake {
                Shutdown,
                LocalChanged(bool),
                FlushPending,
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
                Wake::LocalChanged(true) | Wake::FlushPending => {
                    // Re-check live `network:read` on every update AND again
                    // before sending any delayed/queued update (`#1250`).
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
                    // Filter BEFORE forming sequence numbers or notifications:
                    // if no visible disclosed relationship or connection changed,
                    // clear any pending flush and emit nothing.
                    if next == s.last_sent {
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
                        continue;
                    }
                    s.pending_flush_at = None;
                    s.seq = candidate.seq;
                    s.last_sent = next;
                    s.next_heartbeat_at = now + s.heartbeat_interval;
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
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(0),
                    relationships: snap.relationships,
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

struct PendingViewerUpdate {
    snapshot: NetworkTopologySnapshot,
    reporter_delayed: bool,
    wire_bytes: usize,
    priority: TopologyUpdatePriority,
    received_at: Instant,
}

struct RemoteTopologyAggregator {
    state: AppState,
    next_generation: u64,
    workers: HashMap<String, ActiveReporterWorker>,
    reports: HashMap<String, RetainedReport>,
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
        let viewer_bucket = TokenBucket::new(
            state.timings.remote_topology_viewer_bytes_per_sec,
            state.timings.remote_topology_viewer_burst_bytes,
            now,
        );
        Self {
            state,
            next_generation: 1,
            workers: HashMap::new(),
            reports: HashMap::new(),
            worker_states: HashMap::new(),
            ended_generations: HashMap::new(),
            viewer_bucket,
            pending_viewer_updates: HashMap::new(),
            pending_viewer_order: VecDeque::new(),
            pending_viewer_flush_at: None,
            tx,
        }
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
        let servers = distinct_outgoing_servers(&self.state);
        let active_fps: HashSet<&str> = servers.iter().map(|s| s.fingerprint.as_str()).collect();

        // Purge any reporter that was removed from this viewer's remotes.
        self.workers
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.reports
            .retain(|fp, _| active_fps.contains(fp.as_str()));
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
                    // cancel worker and purge immediately.
                    self.workers.remove(&server.fingerprint);
                    self.reports.remove(&server.fingerprint);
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
        match msg {
            WorkerMessage::Bound {
                reporter_fingerprint,
                generation,
                connection_id,
                supports_heartbeats,
            } => {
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
                    self.reports.insert(
                        reporter_fingerprint.clone(),
                        RetainedReport {
                            snapshot: event.snapshot,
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
                        self.reports.insert(
                            reporter_fingerprint.clone(),
                            RetainedReport {
                                snapshot: event.snapshot,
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
                    // purge the entire retained report immediately.
                    self.clear_pending_for(&reporter_fingerprint);
                    self.reports.remove(&reporter_fingerprint);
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
                self.reports.insert(
                    fp.clone(),
                    RetainedReport {
                        snapshot: update.snapshot,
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

        let mut changed = false;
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
                self.worker_states
                    .insert(fp.clone(), ReporterCoverageState::Stale);
                changed = true;
            }
        }

        for fp in expired_fps {
            self.reports.remove(&fp);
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
        let mut earliest: Option<Instant> = None;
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
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    stale: retained.stale,
                    delayed,
                    last_progress_age_ms: Some(age_ms),
                    relationships: retained.snapshot.relationships.clone(),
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
}
