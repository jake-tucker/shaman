//! Authorised remote network topology disclosure (`GET /v1/network/topology`,
//! `GET /v1/network/topology/events`) and viewer-side loopback aggregation
//! (`GET /v1/pairing/network/remote-topology`,
//! `GET /v1/pairing/network/remote-topology/events`) (Spec #1276 Phase 3,
//! #1249, #1250, #1295).
//!
//! Security and privacy invariants enforced here:
//! - Reporter routes require live `PeerCapability::NetworkRead` (enforced by
//!   `serving::peer_access::PEER_ROUTES` and re-checked live in handlers).
//! - Reporter routes inspect ONLY this server's own direct pairings where both
//!   endpoints have confirmed mutual sharing (`is_confirmed_shared`) and the
//!   pairing is not paused. Idle relationships ARE included.
//! - Filtering happens BEFORE forming identifiers, counts, sequence numbers,
//!   notifications, or errors: private/unconfirmed/paused pairings never
//!   advance `seq` or emit SSE events.
//! - No chained requests, no arbitrary identity lookup, and no forwarding of
//!   other machines' observations.
//! - Viewer loopback routes NEVER dial, probe, start recovery, upgrade, set
//!   viewing demand, or prolong a carrier; they only use already-open standing
//!   outgoing connections and clear all remote state when the last map closes.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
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
use shaman_pairing::{ExistingTopologyFetch, ExistingTopologyStreamOpen};
use tokio::{sync::mpsc, task::JoinHandle};

use super::{AppState, is_authenticated, session_error_response};
use crate::{
    protocol::{
        ConnectionDirection, ConnectionWorkState, DisclosedConnectivity, DisclosedDirection,
        DisclosedRelationship, NETWORK_TOPOLOGY_CHANGED_EVENT, NETWORK_TOPOLOGY_EVENTS_PATH,
        NETWORK_TOPOLOGY_PATH, NETWORK_TOPOLOGY_SNAPSHOT_EVENT, NetworkTopologyEvent,
        NetworkTopologySnapshot, PeerCapability, REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT,
        REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH, REMOTE_NETWORK_TOPOLOGY_PATH,
        REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT, Remote, RemoteNetworkTopologySnapshot,
        RemoteStatus, RemoteTopologyReport, ReporterCoverage, ReporterCoverageState,
        SessionErrorCode,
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

/// Builds a filtered [`NetworkTopologySnapshot`] strictly from this Server's
/// own direct pairings where both endpoints have confirmed sharing agreement
/// and the pairing is not paused.
///
/// Private, unconfirmed, paused, or revoked pairings are filtered out BEFORE
/// constructing any counts, identifiers, or ordering. Remotely discovered
/// relationships are never read or forwarded.
pub(crate) fn build_filtered_topology_snapshot(state: &AppState) -> NetworkTopologySnapshot {
    let reporter_fingerprint = state
        .serving
        .redeemer()
        .own_fingerprint()
        .unwrap_or_default();
    let reporter_name = Some(shaman_pairing::machine_hostname());

    let live_outgoing = state.serving.redeemer().live_outgoing_connections();
    let live_incoming = state.serving.live_incoming_connections();

    let live_outgoing_fps: HashSet<&str> = live_outgoing
        .iter()
        .filter(|c| c.direction == ConnectionDirection::Outgoing)
        .map(|c| c.peer_fingerprint.as_str())
        .collect();
    let live_incoming_fps: HashSet<&str> = live_incoming
        .iter()
        .filter(|c| c.direction == ConnectionDirection::Incoming)
        .map(|c| c.peer_fingerprint.as_str())
        .collect();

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
        let conn = if live_outgoing_fps.contains(remote.fingerprint.as_str()) {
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
        let conn = if peer.connected || live_incoming_fps.contains(peer.fingerprint.as_str()) {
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

    let mut relationships = Vec::with_capacity(outgoing_by_fp.len() + incoming_by_fp.len());
    for (peer_fingerprint, (peer_name, connectivity)) in outgoing_by_fp {
        relationships.push(DisclosedRelationship {
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint,
            peer_name,
            connectivity,
        });
    }
    for (peer_fingerprint, (peer_name, connectivity)) in incoming_by_fp {
        relationships.push(DisclosedRelationship {
            direction: DisclosedDirection::Incoming,
            peer_fingerprint,
            peer_name,
            connectivity,
        });
    }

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
/// topology snapshots. Hidden pairings never emit notifications or advance
/// `seq`.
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

    let initial_snapshot = build_filtered_topology_snapshot(&state);
    let keepalive = KeepAlive::new().interval(state.timings.sse_keepalive_interval);

    struct StreamState {
        state: AppState,
        viewer_fingerprint: Option<String>,
        initial_pending: bool,
        last_sent: NetworkTopologySnapshot,
        seq: u64,
        remote_changes: tokio::sync::watch::Receiver<u64>,
        peer_changes: tokio::sync::watch::Receiver<u64>,
        outgoing_conn_changes: tokio::sync::watch::Receiver<u64>,
        incoming_conn_changes: tokio::sync::watch::Receiver<u64>,
        shutdown: tokio::sync::watch::Receiver<Option<crate::protocol::ServerShutdown>>,
    }

    let initial_state = StreamState {
        state,
        viewer_fingerprint,
        initial_pending: true,
        last_sent: initial_snapshot,
        seq: 1,
        remote_changes,
        peer_changes,
        outgoing_conn_changes,
        incoming_conn_changes,
        shutdown,
    };

    let stream = futures_util::stream::unfold(initial_state, |mut s| async move {
        if s.initial_pending {
            s.initial_pending = false;
            let payload = NetworkTopologyEvent {
                seq: s.seq,
                snapshot: s.last_sent.clone(),
            };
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
            tokio::select! {
                biased;
                changed = s.shutdown.changed() => {
                    if changed.is_err() || s.shutdown.borrow().is_some() {
                        return None;
                    }
                }
                ok = local_changed => {
                    if !ok {
                        return None;
                    }
                    if let Some(ref viewer_fp) = s.viewer_fingerprint
                        && !peer_has_live_network_read(&s.state, viewer_fp)
                    {
                        return None;
                    }
                    let next = build_filtered_topology_snapshot(&s.state);
                    // Filter BEFORE forming sequence numbers or notifications:
                    // if no visible disclosed relationship changed, emit nothing.
                    if next == s.last_sent {
                        continue;
                    }
                    s.seq = s.seq.saturating_add(1);
                    s.last_sent = next;
                    let payload = NetworkTopologyEvent {
                        seq: s.seq,
                        snapshot: s.last_sent.clone(),
                    };
                    if let Ok(json) = serde_json::to_string(&payload) {
                        let event = Event::default()
                            .event(NETWORK_TOPOLOGY_CHANGED_EVENT)
                            .data(json);
                        return Some((Ok(event), s));
                    }
                }
            }
        }
    });

    Sse::new(stream).keep_alive(keepalive).into_response()
}

// ---------------------------------------------------------------------------
// Viewer-side loopback aggregation & coverage (`/v1/pairing/network/*`)
// ---------------------------------------------------------------------------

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
            });
            continue;
        }
        let Some(pin) = server.pin else {
            coverage.push(ReporterCoverage {
                reporter_fingerprint: server.fingerprint,
                reporter_name: server.primary_name,
                state: ReporterCoverageState::Unavailable,
                disclosed_relationship_count: 0,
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
                });
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    relationships: snap.relationships,
                });
            }
            ExistingTopologyFetch::Snapshot(_) | ExistingTopologyFetch::Unavailable => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::Unavailable,
                    disclosed_relationship_count: 0,
                });
            }
            ExistingTopologyFetch::NoExistingConnection => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::NoExistingConnection,
                    disclosed_relationship_count: 0,
                });
            }
            ExistingTopologyFetch::AccessRestricted => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::AccessRestricted,
                    disclosed_relationship_count: 0,
                });
            }
            ExistingTopologyFetch::ReporterNeedsUpdate => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::ReporterNeedsUpdate,
                    disclosed_relationship_count: 0,
                });
            }
            ExistingTopologyFetch::LocalNeedsUpdate => {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint,
                    reporter_name: server.primary_name,
                    state: ReporterCoverageState::LocalNeedsUpdate,
                    disclosed_relationship_count: 0,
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
    },
    Snapshot {
        reporter_fingerprint: String,
        generation: u64,
        snapshot: NetworkTopologySnapshot,
    },
    Ended {
        reporter_fingerprint: String,
        generation: u64,
        state: ReporterCoverageState,
    },
}

struct ActiveReporterWorker {
    generation: u64,
    bound_connection_id: Option<String>,
    handle: JoinHandle<()>,
}

impl Drop for ActiveReporterWorker {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct RemoteTopologyAggregator {
    state: AppState,
    next_generation: u64,
    workers: HashMap<String, ActiveReporterWorker>,
    reports: HashMap<String, NetworkTopologySnapshot>,
    worker_states: HashMap<String, ReporterCoverageState>,
    tx: mpsc::UnboundedSender<WorkerMessage>,
}

impl RemoteTopologyAggregator {
    fn new(state: AppState, tx: mpsc::UnboundedSender<WorkerMessage>) -> Self {
        Self {
            state,
            next_generation: 1,
            workers: HashMap::new(),
            reports: HashMap::new(),
            worker_states: HashMap::new(),
            tx,
        }
    }

    fn reconcile(&mut self) -> RemoteNetworkTopologySnapshot {
        let servers = distinct_outgoing_servers(&self.state);
        let active_fps: HashSet<&str> = servers.iter().map(|s| s.fingerprint.as_str()).collect();

        // Purge any reporter that was removed from this viewer's remotes.
        self.workers
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.reports
            .retain(|fp, _| active_fps.contains(fp.as_str()));
        self.worker_states
            .retain(|fp, _| active_fps.contains(fp.as_str()));

        for server in &servers {
            let can_subscribe = server.static_block.is_none()
                && server.has_existing_connection()
                && server.pin.is_some();

            if !can_subscribe {
                // Immediately cancel any active subscription and purge its
                // report on pause, access loss, incompatibility, or carrier
                // closure/drain.
                self.workers.remove(&server.fingerprint);
                self.reports.remove(&server.fingerprint);
                if let Some(blocked) = server.static_block {
                    self.worker_states
                        .insert(server.fingerprint.clone(), blocked);
                } else if !server.has_existing_connection() {
                    self.worker_states.insert(
                        server.fingerprint.clone(),
                        ReporterCoverageState::NoExistingConnection,
                    );
                }
                continue;
            }

            // If the carrier carrying this worker's SSE stream has retired or
            // started draining, release the subscription immediately so map
            // observation never prolongs a retiring carrier (`#1295`).
            if let Some(worker) = self.workers.get(&server.fingerprint)
                && let Some(bound_id) = worker.bound_connection_id.as_deref()
                && !server.active_connection_ids.contains(bound_id)
            {
                self.workers.remove(&server.fingerprint);
                self.reports.remove(&server.fingerprint);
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
            if should_spawn && let Some(pin) = server.pin {
                let generation = self.next_generation;
                self.next_generation = self.next_generation.saturating_add(1);
                let fp = server.fingerprint.clone();
                let redeemer = self.state.serving.redeemer().clone();
                let tx = self.tx.clone();
                let handle = tokio::spawn(async move {
                    match redeemer.open_existing_network_topology_events(pin).await {
                        ExistingTopologyStreamOpen::Stream(mut stream) => {
                            let _ = tx.send(WorkerMessage::Bound {
                                reporter_fingerprint: fp.clone(),
                                generation,
                                connection_id: stream.connection_id().to_owned(),
                            });
                            let mut last_seq = 0u64;
                            while let Some(event) = stream.next_event().await {
                                // Reject delayed or non-monotonic events.
                                if event.seq <= last_seq {
                                    continue;
                                }
                                if event.snapshot.reporter_fingerprint != fp {
                                    continue;
                                }
                                last_seq = event.seq;
                                if tx
                                    .send(WorkerMessage::Snapshot {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        snapshot: event.snapshot,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            // Drop the ended stream before checking whether the
                            // still-open carrier now refuses `network:read`
                            // (mid-stream revocation or pause) — never dials.
                            drop(stream);
                            let ended_state =
                                match redeemer.fetch_existing_network_topology(pin).await {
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
                                    ExistingTopologyFetch::Snapshot(_)
                                    | ExistingTopologyFetch::Unavailable => {
                                        ReporterCoverageState::Unavailable
                                    }
                                };
                            let _ = tx.send(WorkerMessage::Ended {
                                reporter_fingerprint: fp,
                                generation,
                                state: ended_state,
                            });
                        }
                        ExistingTopologyStreamOpen::NoExistingConnection => {
                            let _ = tx.send(WorkerMessage::Ended {
                                reporter_fingerprint: fp,
                                generation,
                                state: ReporterCoverageState::NoExistingConnection,
                            });
                        }
                        ExistingTopologyStreamOpen::AccessRestricted => {
                            let _ = tx.send(WorkerMessage::Ended {
                                reporter_fingerprint: fp,
                                generation,
                                state: ReporterCoverageState::AccessRestricted,
                            });
                        }
                        ExistingTopologyStreamOpen::ReporterNeedsUpdate => {
                            let _ = tx.send(WorkerMessage::Ended {
                                reporter_fingerprint: fp,
                                generation,
                                state: ReporterCoverageState::ReporterNeedsUpdate,
                            });
                        }
                        ExistingTopologyStreamOpen::LocalNeedsUpdate => {
                            let _ = tx.send(WorkerMessage::Ended {
                                reporter_fingerprint: fp,
                                generation,
                                state: ReporterCoverageState::LocalNeedsUpdate,
                            });
                        }
                        ExistingTopologyStreamOpen::Unavailable => {
                            let _ = tx.send(WorkerMessage::Ended {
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
                        handle,
                    },
                );
            }
        }

        self.build_snapshot(&servers)
    }

    fn apply_worker_message(
        &mut self,
        msg: WorkerMessage,
    ) -> Option<RemoteNetworkTopologySnapshot> {
        match msg {
            WorkerMessage::Bound {
                reporter_fingerprint,
                generation,
                connection_id,
            } => {
                let worker = self.workers.get_mut(&reporter_fingerprint)?;
                if worker.generation != generation {
                    return None;
                }
                worker.bound_connection_id = Some(connection_id);
                return None;
            }
            WorkerMessage::Snapshot {
                reporter_fingerprint,
                generation,
                snapshot,
            } => {
                // Reject delayed replies from superseded workers.
                let active_gen = self.workers.get(&reporter_fingerprint)?.generation;
                if active_gen != generation {
                    return None;
                }
                self.reports.insert(reporter_fingerprint.clone(), snapshot);
                self.worker_states
                    .insert(reporter_fingerprint, ReporterCoverageState::Reporting);
            }
            WorkerMessage::Ended {
                reporter_fingerprint,
                generation,
                state,
            } => {
                let active_gen = self.workers.get(&reporter_fingerprint)?.generation;
                if active_gen != generation {
                    return None;
                }
                self.workers.remove(&reporter_fingerprint);
                // Immediately purge the reporter's contribution on stream end
                // or access loss.
                self.reports.remove(&reporter_fingerprint);
                self.worker_states.insert(reporter_fingerprint, state);
            }
        }
        let servers = distinct_outgoing_servers(&self.state);
        Some(self.build_snapshot(&servers))
    }

    fn build_snapshot(&self, servers: &[DistinctOutgoingServer]) -> RemoteNetworkTopologySnapshot {
        let mut coverage = Vec::with_capacity(servers.len());
        let mut reports = Vec::new();
        for server in servers {
            if let Some(blocked) = server.static_block {
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    state: blocked,
                    disclosed_relationship_count: 0,
                });
                continue;
            }
            if let Some(report) = self.reports.get(&server.fingerprint) {
                let count = report.relationships.len() as u32;
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    state: ReporterCoverageState::Reporting,
                    disclosed_relationship_count: count,
                });
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: server.fingerprint.clone(),
                    reporter_name: server.primary_name.clone(),
                    relationships: report.relationships.clone(),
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

/// Loopback-only SSE stream that subscribes to every authorised reporter over
/// existing outgoing connections while open, purges immediately on withdrawal
/// or loss, and cancels all remote subscriptions + clears remote state as soon
/// as the stream drops (last map close).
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

    let mut remote_changes = state.serving.redeemer().listing_changes();
    let mut outgoing_conn_changes = state.serving.redeemer().connectivity_changes();
    remote_changes.mark_unchanged();
    let _ = *outgoing_conn_changes.borrow_and_update();

    let (tx, rx) = mpsc::unbounded_channel();
    let mut aggregator = RemoteTopologyAggregator::new(state.clone(), tx);
    let initial = aggregator.reconcile();
    let keepalive = KeepAlive::new().interval(state.timings.sse_keepalive_interval);

    struct LoopbackStreamState {
        aggregator: RemoteTopologyAggregator,
        initial: Option<RemoteNetworkTopologySnapshot>,
        rx: mpsc::UnboundedReceiver<WorkerMessage>,
        remote_changes: tokio::sync::watch::Receiver<u64>,
        outgoing_conn_changes: tokio::sync::watch::Receiver<u64>,
        shutdown: tokio::sync::watch::Receiver<Option<crate::protocol::ServerShutdown>>,
    }

    let stream_state = LoopbackStreamState {
        aggregator,
        initial: Some(initial),
        rx,
        remote_changes,
        outgoing_conn_changes,
        shutdown,
    };

    let stream = futures_util::stream::unfold(stream_state, |mut s| async move {
        if let Some(snapshot) = s.initial.take()
            && let Ok(json) = serde_json::to_string(&snapshot)
        {
            let event = Event::default()
                .event(REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT)
                .data(json);
            return Some((Ok::<Event, std::convert::Infallible>(event), s));
        }
        loop {
            let local_changed = async {
                tokio::select! {
                    r = s.remote_changes.changed() => r.is_ok(),
                    r = s.outgoing_conn_changes.changed() => r.is_ok(),
                }
            };
            tokio::select! {
                biased;
                changed = s.shutdown.changed() => {
                    if changed.is_err() || s.shutdown.borrow().is_some() {
                        return None;
                    }
                }
                Some(msg) = s.rx.recv() => {
                    if let Some(snapshot) = s.aggregator.apply_worker_message(msg)
                        && let Ok(json) = serde_json::to_string(&snapshot)
                    {
                        let event = Event::default()
                            .event(REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT)
                            .data(json);
                        return Some((Ok(event), s));
                    }
                }
                ok = local_changed => {
                    if !ok {
                        return None;
                    }
                    // Clear cached access/update refusal states when remotes
                    // or connections change so resumed/updated servers can be
                    // picked up automatically on their next existing carrier.
                    s.aggregator.worker_states.retain(|_, st| {
                        *st == ReporterCoverageState::Reporting
                    });
                    let snapshot = s.aggregator.reconcile();
                    if let Ok(json) = serde_json::to_string(&snapshot) {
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
