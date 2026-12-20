//! How this Server's Peers come and go: which hold a connection to it now, and
//! when each was last heard from.
//!
//! Which are connected is known only while the Server runs. When one was last
//! seen moves here, beside the records, with everything it asks. It is stored
//! in them with whatever next changes them, a while after it first moves at
//! the latest, and as the Server stops. A Peer coming or going is told as any
//! change of the Peers is; one merely heard from again is not.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use shaman_identity::Fingerprint;

use super::{Arc, PeerRecords, StdMutex, StoredPeer, watch};
use crate::protocol::{
    BackupEvidence, BackupPathObservation, BackupPathState, BoundSubscription, ConnectionDirection,
    ConnectionWorkState, ConnectivityHistory, ConnectivityHistoryEvent, ConnectivityTransitionKind,
    IncomingPeerHistorySnapshot, LiveConnectionRecord, LiveConnectionWithSocket,
    MissingConnectionEvidence, PathInstance, PathLatencyReading, PathLossReading, Peer,
    PeerActivePath, RelayLegCarrier, ServingPathKind, SessionTimestamp, SubscriptionKind,
};

pub(super) type IncomingPathPerfReader =
    Arc<dyn Fn(Option<u64>) -> Option<shaman_pairing::CustomPathPerformance> + Send + Sync>;
pub(super) type IncomingPerfResetter = Arc<dyn Fn(Option<u64>) + Send + Sync>;

static NEXT_INCOMING_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INCOMING_PATH_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INCOMING_SUBSCRIPTION_ID: AtomicU64 = AtomicU64::new(1);

type PathKey = (ServingPathKind, Option<RelayLegCarrier>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct IncomingBackupPath {
    pub(super) route_instance: u64,
    pub(super) kind: ServingPathKind,
    pub(super) this_device_carrier: Option<RelayLegCarrier>,
}

#[derive(Clone)]
struct LiveIncomingConnection {
    connection_id: u64,
    correlation_id: Option<String>,
    path_id: u64,
    observation_seq: u64,
    route_instance: Option<u64>,
    kind: ServingPathKind,
    this_device_carrier: Option<RelayLegCarrier>,
    /// Actual live remote `SocketAddr` observed on this incoming connection's
    /// current outer socket (`None` for WSL or synthetic/unknown sockets; `#1288`).
    remote_addr: Option<std::net::SocketAddr>,
    /// Actual live local `SocketAddr` observed on this incoming connection's
    /// current outer socket (`None` for WSL, wildcard, or synthetic/unknown sockets; `#1289`).
    local_addr: Option<std::net::SocketAddr>,
    backups: Vec<IncomingBackupPath>,
    backup_evidence: BackupEvidence,
    last_response_at: std::time::Instant,
    invalidated_at: Option<std::time::Instant>,
    draining: bool,
    subscriptions: Vec<BoundSubscription>,
    perf_reader: Option<IncomingPathPerfReader>,
    perf_resetter: Option<IncomingPerfResetter>,
}

impl LiveIncomingConnection {
    fn to_record(
        &self,
        peer_fingerprint: &str,
        peer_id: &str,
        now: std::time::Instant,
    ) -> LiveConnectionRecord {
        let mut missing_evidence = Vec::new();
        if self.kind == ServingPathKind::RelayQuic && self.this_device_carrier.is_none() {
            missing_evidence.push(MissingConnectionEvidence::ThisDeviceRelayCarrier);
        }
        if self.kind.is_relay() {
            missing_evidence.push(MissingConnectionEvidence::RemoteRelayCarrier);
        }
        if self.backup_evidence == BackupEvidence::Incomplete {
            missing_evidence.push(MissingConnectionEvidence::Backups);
        }
        let last_response_age_ms = Some(
            now.saturating_duration_since(self.last_response_at)
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
        );
        let invalidated_at = self.invalidated_at;
        let resolve_latency = |path_kind: ServingPathKind,
                               smoothed_rtt: Option<(std::time::Duration, std::time::Instant)>|
         -> PathLatencyReading {
            if !matches!(
                path_kind,
                ServingPathKind::DirectQuic | ServingPathKind::RelayQuic
            ) {
                return PathLatencyReading::Unavailable;
            }
            match smoothed_rtt {
                Some((rtt, sample_at)) if invalidated_at.is_none_or(|inv| sample_at >= inv) => {
                    PathLatencyReading::Measured {
                        smoothed_ms: rtt.as_millis().min(u128::from(u64::MAX)) as u64,
                        sample_age_ms: now
                            .saturating_duration_since(sample_at)
                            .as_millis()
                            .min(u128::from(u64::MAX))
                            as u64,
                    }
                }
                _ => PathLatencyReading::AwaitingMeasurement,
            }
        };
        let primary_perf = self
            .perf_reader
            .as_ref()
            .and_then(|reader| reader(self.route_instance));
        let primary_invalidated = invalidated_at.is_some_and(|inv| self.last_response_at < inv);
        let primary_latency = if primary_invalidated {
            resolve_latency(self.kind, None)
        } else {
            resolve_latency(self.kind, primary_perf.and_then(|p| p.smoothed_rtt))
        };
        let primary_loss = if !matches!(
            self.kind,
            ServingPathKind::DirectQuic | ServingPathKind::RelayQuic
        ) || primary_invalidated
        {
            PathLossReading::Unavailable
        } else {
            primary_perf
                .and_then(|p| p.loss_window)
                .map(|(sent, lost)| PathLossReading::from_quic_window(sent, lost))
                .unwrap_or(PathLossReading::Unavailable)
        };
        let primary_traffic_counters = if primary_invalidated {
            None
        } else {
            primary_perf.and_then(|p| p.traffic_counters)
        };
        let primary = if self.kind == ServingPathKind::Unknown {
            missing_evidence.push(MissingConnectionEvidence::PrimaryPath);
            None
        } else {
            let path_id = match self.route_instance {
                Some(route_id) => format!("path-in-{}-r{route_id}", self.path_id),
                None => format!("path-in-{}", self.path_id),
            };
            Some(PathInstance {
                path_id,
                kind: self.kind,
                this_device_carrier: self.this_device_carrier,
                remote_carrier: None,
                last_response_age_ms,
                latency: primary_latency,
                loss: primary_loss,
                traffic_counters: primary_traffic_counters,
                tailscale_match: None,
            })
        };
        let backups = self
            .backups
            .iter()
            .filter(|b| Some(b.route_instance) != self.route_instance)
            .map(|b| {
                let b_perf = self
                    .perf_reader
                    .as_ref()
                    .and_then(|reader| reader(Some(b.route_instance)));
                BackupPathObservation {
                    path_id: format!("path-in-{}-r{}", self.path_id, b.route_instance),
                    kind: b.kind,
                    this_device_carrier: b.this_device_carrier,
                    remote_carrier: None,
                    state: BackupPathState::Ready,
                    last_validation_age_ms: None,
                    latency: resolve_latency(b.kind, b_perf.and_then(|p| p.smoothed_rtt)),
                }
            })
            .collect();
        let work_state = if self.draining {
            ConnectionWorkState::Draining
        } else if !self.subscriptions.is_empty() {
            ConnectionWorkState::CarryingWork
        } else {
            ConnectionWorkState::Idle
        };
        LiveConnectionRecord {
            connection_id: format!("conn-in-{}", self.connection_id),
            correlation_id: self.correlation_id.clone(),
            direction: ConnectionDirection::Incoming,
            peer_fingerprint: peer_fingerprint.to_owned(),
            remote_alias: None,
            peer_id: Some(peer_id.to_owned()),
            primary,
            backups,
            backup_evidence: self.backup_evidence,
            work_state,
            subscriptions: self.subscriptions.clone(),
            missing_evidence,
        }
    }
}

type Connections = HashMap<String, BTreeMap<u64, LiveIncomingConnection>>;

#[derive(Clone)]
pub(super) struct PeerActivity {
    /// Individual live incoming connections per peer fingerprint, tracked from
    /// establishment to actual closure before any aggregation (`#1278`).
    connections: Arc<StdMutex<Connections>>,
    /// Moves on whenever any incoming connection establishes, changes path,
    /// drains, binds/unbinds a subscription, or closes.
    connectivity_changes: Arc<watch::Sender<u64>>,
    /// Shared bounded in-memory connectivity history (15 min TTL, 32/remote,
    /// 512 total across outgoing and incoming; `#1281`).
    history: Arc<StdMutex<ConnectivityHistory>>,
    /// Injectable monotonic millisecond clock matching `Redeemer`'s history
    /// clock (`#1281`).
    history_clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// When each Peer, by its id, was last heard from since this Server
    /// started.
    seen: Arc<StdMutex<HashMap<String, SessionTimestamp>>>,
    /// Whether any Peer was seen since that was last stored.
    unstored: Arc<watch::Sender<bool>>,
}

impl PeerActivity {
    pub(super) fn with_history(
        history: Arc<StdMutex<ConnectivityHistory>>,
        history_clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            connections: Arc::default(),
            connectivity_changes: Arc::new(watch::Sender::new(0)),
            history,
            history_clock,
            seen: Arc::default(),
            unstored: Arc::new(watch::Sender::new(false)),
        }
    }
}

impl Default for PeerActivity {
    fn default() -> Self {
        let epoch = std::time::Instant::now();
        Self::with_history(
            Arc::default(),
            Arc::new(move || epoch.elapsed().as_millis().min(u128::from(u64::MAX)) as u64),
        )
    }
}

/// Cloneable handle for one live incoming connection, used by per-connection
/// middleware to bind actual subscription lifetimes without owning the
/// connection guard.
#[derive(Clone)]
pub(super) struct IncomingConnectionHandle {
    peers: PeerRecords,
    id: String,
    connection_id: u64,
}

impl IncomingConnectionHandle {
    /// Records actual inbound evidence received from the peer on this incoming
    /// connection (never outgoing response headers or server-emitted SSE
    /// keepalive frames). Note: hyper's internal HTTP/2 keepalive PING ACKs are
    /// not exposed via a callback, so quiet HTTP/2 connections age honestly
    /// until actual inbound peer traffic arrives (`#1280`).
    pub(super) fn note_activity(&self) {
        self.note_activity_at(std::time::Instant::now());
    }

    pub(super) fn note_activity_at(&self, now: std::time::Instant) {
        let mut connections = self.peers.connections();
        if let Some(peer_conns) = connections.get_mut(&self.id)
            && let Some(conn) = peer_conns.get_mut(&self.connection_id)
            && now >= conn.last_response_at
        {
            conn.last_response_at = now;
        }
    }

    pub(super) fn mark_draining(&self) {
        let changed = {
            let mut connections = self.peers.connections();
            connections
                .get_mut(&self.id)
                .and_then(|peer_conns| peer_conns.get_mut(&self.connection_id))
                .is_some_and(|conn| !std::mem::replace(&mut conn.draining, true))
        };
        if changed {
            self.peers.tell_connectivity();
        }
    }

    pub(super) fn bind_subscription(
        &self,
        kind: SubscriptionKind,
        session_id: Option<String>,
    ) -> IncomingSubscriptionGuard {
        let sub_num = NEXT_INCOMING_SUBSCRIPTION_ID.fetch_add(1, Ordering::Relaxed);
        let subscription_id = format!("sub-in-{sub_num}");
        let mut added = false;
        {
            let mut connections = self.peers.connections();
            if let Some(peer_conns) = connections.get_mut(&self.id)
                && let Some(conn) = peer_conns.get_mut(&self.connection_id)
            {
                conn.subscriptions.push(BoundSubscription {
                    subscription_id: subscription_id.clone(),
                    kind,
                    session_id,
                });
                added = true;
            }
        }
        if added {
            self.peers.tell_connectivity();
        }
        IncomingSubscriptionGuard {
            peers: self.peers.clone(),
            id: self.id.clone(),
            connection_id: self.connection_id,
            subscription_id,
        }
    }
}

/// Unbinds one subscription from its incoming connection when the response
/// stream finishes or is dropped.
pub(super) struct IncomingSubscriptionGuard {
    peers: PeerRecords,
    id: String,
    connection_id: u64,
    subscription_id: String,
}

impl Drop for IncomingSubscriptionGuard {
    fn drop(&mut self) {
        let mut removed = false;
        {
            let mut connections = self.peers.connections();
            if let Some(peer_conns) = connections.get_mut(&self.id)
                && let Some(conn) = peer_conns.get_mut(&self.connection_id)
            {
                let before = conn.subscriptions.len();
                conn.subscriptions
                    .retain(|s| s.subscription_id != self.subscription_id);
                removed = conn.subscriptions.len() != before;
            }
        }
        if removed {
            self.peers.tell_connectivity();
        }
    }
}

/// A connection the Peer of one key holds over a path, for as long as this is.
pub(super) struct PeerConnection {
    peers: PeerRecords,
    id: String,
    connection_id: u64,
}

impl PeerConnection {
    pub(super) fn handle(&self) -> IncomingConnectionHandle {
        IncomingConnectionHandle {
            peers: self.peers.clone(),
            id: self.id.clone(),
            connection_id: self.connection_id,
        }
    }

    /// Marks this incoming connection as draining (finishing existing work
    /// while no longer accepting new work) until actual closure.
    pub(super) fn mark_draining(&self) {
        self.handle().mark_draining();
    }

    /// Attaches a passive per-path performance reader and measurement resetter
    /// for an incoming QUIC connection (`#1252`, `#1282`).
    pub(super) fn attach_perf_reader(
        &self,
        reader: IncomingPathPerfReader,
        resetter: IncomingPerfResetter,
    ) {
        let mut connections = self.peers.connections();
        if let Some(peer_conns) = connections.get_mut(&self.id)
            && let Some(conn) = peer_conns.get_mut(&self.connection_id)
        {
            conn.perf_reader = Some(reader);
            conn.perf_resetter = Some(resetter);
        }
    }

    /// Atomically updates this incoming connection's primary path and validated
    /// standby backups (`#1279`). Rejects delayed updates whose `observation_seq`
    /// is older than the last applied sequence.
    #[cfg(test)]
    pub(super) fn update_paths(
        &mut self,
        observation_seq: u64,
        kind: ServingPathKind,
        udp: Option<bool>,
        route_instance: Option<u64>,
        backups: Vec<IncomingBackupPath>,
        backup_evidence: BackupEvidence,
    ) -> bool {
        self.update_paths_with_socket(
            observation_seq,
            kind,
            udp,
            route_instance,
            backups,
            backup_evidence,
            None,
        )
    }

    /// Like [`Self::update_paths`], also updating the primary path's actual
    /// live remote `SocketAddr` when known (`#1288`). On a primary path change
    /// with `remote_addr == None`, clears the pre-handoff socket address so
    /// stale Tailscale correlation never carries across a handoff; when
    /// `remote_addr == Some(addr)` (and not WSL), records the new path's live
    /// socket address.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_paths_with_socket(
        &mut self,
        observation_seq: u64,
        kind: ServingPathKind,
        udp: Option<bool>,
        route_instance: Option<u64>,
        backups: Vec<IncomingBackupPath>,
        backup_evidence: BackupEvidence,
        remote_addr: Option<std::net::SocketAddr>,
    ) -> bool {
        self.update_paths_with_sockets(
            observation_seq,
            kind,
            udp,
            route_instance,
            backups,
            backup_evidence,
            remote_addr,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_paths_with_sockets(
        &mut self,
        observation_seq: u64,
        kind: ServingPathKind,
        udp: Option<bool>,
        route_instance: Option<u64>,
        backups: Vec<IncomingBackupPath>,
        backup_evidence: BackupEvidence,
        remote_addr: Option<std::net::SocketAddr>,
        local_addr: Option<std::net::SocketAddr>,
    ) -> bool {
        let (next_remote_addr, next_local_addr) = if kind == ServingPathKind::DirectWsl {
            (None, None)
        } else {
            (
                remote_addr,
                local_addr.filter(|addr| !addr.ip().is_unspecified()),
            )
        };
        let local = udp.map(|used| {
            if used {
                RelayLegCarrier::Udp
            } else {
                RelayLegCarrier::WebSocket
            }
        });
        let mut history_events: Vec<ConnectivityHistoryEvent> = Vec::new();
        let conn_id_str = format!("conn-in-{}", self.connection_id);
        let changed = {
            let mut connections = self.peers.connections();
            let Some(peer_conns) = connections.get_mut(&self.id) else {
                return false;
            };
            let Some(conn) = peer_conns.get_mut(&self.connection_id) else {
                return false;
            };
            if observation_seq < conn.observation_seq {
                // Reject delayed/out-of-order path updates.
                return false;
            }
            let primary_changed = conn.kind != kind || conn.route_instance != route_instance;
            let resolved_remote_addr = if next_remote_addr.is_some() {
                next_remote_addr
            } else if primary_changed {
                None
            } else {
                conn.remote_addr
            };
            let resolved_local_addr = if next_local_addr.is_some() {
                next_local_addr
            } else if primary_changed {
                None
            } else {
                conn.local_addr
            };
            let same = conn.kind == kind
                && conn.this_device_carrier == local
                && conn.route_instance == route_instance
                && conn.backups == backups
                && conn.backup_evidence == backup_evidence
                && conn.remote_addr == resolved_remote_addr
                && conn.local_addr == resolved_local_addr;
            conn.observation_seq = observation_seq;
            let mut resetter_to_call = None;
            let changed = if same {
                false
            } else {
                let prev_kind = conn.kind;
                let prev_carrier = conn.this_device_carrier;
                let prev_route = conn.route_instance;
                let prev_backups = conn.backups.clone();

                let primary_changed = prev_kind != kind || prev_route != route_instance;
                if primary_changed {
                    history_events.push(
                        ConnectivityHistoryEvent::incoming(ConnectivityTransitionKind::PathChanged)
                            .with_connection_id(conn_id_str.clone())
                            .with_previous_path(Some(prev_kind))
                            .with_path(Some(kind))
                            .with_carrier(local),
                    );
                } else if prev_carrier != local && local.is_some() {
                    history_events.push(
                        ConnectivityHistoryEvent::incoming(
                            ConnectivityTransitionKind::CarrierChanged,
                        )
                        .with_connection_id(conn_id_str.clone())
                        .with_path(Some(kind))
                        .with_carrier(local),
                    );
                }

                let prev_standbys: Vec<&IncomingBackupPath> = prev_backups
                    .iter()
                    .filter(|b| Some(b.route_instance) != prev_route)
                    .collect();
                let next_standbys: Vec<&IncomingBackupPath> = backups
                    .iter()
                    .filter(|b| Some(b.route_instance) != route_instance)
                    .collect();

                for b in &next_standbys {
                    if !prev_standbys
                        .iter()
                        .any(|p| p.route_instance == b.route_instance)
                    {
                        history_events.push(
                            ConnectivityHistoryEvent::incoming(
                                ConnectivityTransitionKind::BackupReady,
                            )
                            .with_connection_id(conn_id_str.clone())
                            .with_path(Some(b.kind))
                            .with_carrier(b.this_device_carrier),
                        );
                    }
                }
                for p in &prev_standbys {
                    let promoted = Some(p.route_instance) == route_instance;
                    if !promoted
                        && !next_standbys
                            .iter()
                            .any(|b| b.route_instance == p.route_instance)
                    {
                        history_events.push(
                            ConnectivityHistoryEvent::incoming(
                                ConnectivityTransitionKind::BackupLost,
                            )
                            .with_connection_id(conn_id_str.clone())
                            .with_path(Some(p.kind))
                            .with_carrier(p.this_device_carrier),
                        );
                    }
                }

                let carrier_changed = conn.kind == kind
                    && conn.route_instance == route_instance
                    && conn.this_device_carrier != local;
                if route_instance.is_none() && conn.kind != kind {
                    conn.path_id = NEXT_INCOMING_PATH_ID.fetch_add(1, Ordering::Relaxed);
                }
                if carrier_changed {
                    conn.invalidated_at = Some(std::time::Instant::now());
                    resetter_to_call = conn.perf_resetter.clone();
                }
                conn.remote_addr = resolved_remote_addr;
                conn.local_addr = resolved_local_addr;
                conn.kind = kind;
                conn.this_device_carrier = local;
                conn.route_instance = route_instance;
                conn.backups = backups;
                conn.backup_evidence = backup_evidence;
                true
            };
            (changed, resetter_to_call)
        };
        let (changed, resetter_to_call) = changed;
        if let Some(resetter) = resetter_to_call {
            resetter(route_instance);
        }
        if changed {
            for event in history_events {
                self.peers.record_incoming_event(&self.id, event);
            }
            self.peers.tell_of(&self.id);
            self.peers.tell_connectivity();
        }
        changed
    }

    /// Move exactly one open connection without reporting a disconnect or
    /// changing the last time the peer made a request. When `route_instance`
    /// is supplied (e.g. a multipath QUIC `RouteId`), moves between distinct
    /// paths of the same transport kind produce distinct path instance IDs.
    #[cfg(test)]
    pub(super) fn moved_to(
        &mut self,
        kind: ServingPathKind,
        udp: Option<bool>,
        route_instance: Option<u64>,
    ) {
        let next_seq = {
            let connections = self.peers.connections();
            connections
                .get(&self.id)
                .and_then(|peer_conns| peer_conns.get(&self.connection_id))
                .map_or(1, |c| c.observation_seq.saturating_add(1))
        };
        self.update_paths(
            next_seq,
            kind,
            udp,
            route_instance,
            Vec::new(),
            BackupEvidence::Complete,
        );
    }
}

impl Drop for PeerConnection {
    fn drop(&mut self) {
        let removed_kind = {
            let mut connections = self.peers.connections();
            if let Some(peer_conns) = connections.get_mut(&self.id) {
                let removed = peer_conns.remove(&self.connection_id).map(|c| c.kind);
                if peer_conns.is_empty() {
                    connections.remove(&self.id);
                }
                removed
            } else {
                None
            }
        };
        self.peers.note_seen(&self.id);
        if let Some(last_kind) = removed_kind {
            self.peers.record_incoming_event(
                &self.id,
                ConnectivityHistoryEvent::incoming(ConnectivityTransitionKind::Disconnected)
                    .with_connection_id(format!("conn-in-{}", self.connection_id))
                    .with_path(Some(last_kind)),
            );
            self.peers.tell_of(&self.id);
            self.peers.tell_connectivity();
        }
    }
}

impl PeerRecords {
    fn connections(&self) -> std::sync::MutexGuard<'_, Connections> {
        self.activity
            .connections
            .lock()
            .expect("Peer connection lock is not poisoned")
    }

    pub(super) fn tell_connectivity(&self) {
        self.activity
            .connectivity_changes
            .send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    pub(super) fn connectivity_changes(&self) -> watch::Receiver<u64> {
        self.activity.connectivity_changes.subscribe()
    }

    pub(super) fn record_incoming_event(&self, peer_id: &str, event: ConnectivityHistoryEvent) {
        // Never resurrect history for a peer that has already been removed.
        if !self.read().iter().any(|peer| peer.id == peer_id) {
            return;
        }
        let now_ms = (self.activity.history_clock)();
        self.activity
            .history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .record_event(peer_id, event, now_ms);
    }

    pub(super) fn clear_peer_history(&self, peer_id: &str) {
        self.activity
            .history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .clear_incoming_peer(peer_id);
        self.tell_connectivity();
    }

    pub(super) fn incoming_peer_history_snapshots(&self) -> Vec<IncomingPeerHistorySnapshot> {
        let enrolled: HashSet<String> = self.read().iter().map(|peer| peer.id.clone()).collect();
        let now_ms = (self.activity.history_clock)();
        self.activity
            .history
            .lock()
            .expect("connectivity history lock is not poisoned")
            .incoming_peer_snapshots(now_ms)
            .into_iter()
            .filter(|snap| enrolled.contains(&snap.peer_id))
            .collect()
    }

    /// Takes that the holder of `pin` connected over `path`, until what this
    /// answers is let go.
    #[cfg(test)]
    pub(super) fn connected_on(&self, pin: Fingerprint, path: ServingPathKind) -> PeerConnection {
        self.connected_on_sockets_with_correlation(pin, path, None, None, None)
    }

    /// Like [`Self::connected_on`], also recording the actual live remote
    /// `SocketAddr` observed on the incoming socket (never for WSL; `#1288`).
    #[cfg(test)]
    pub(super) fn connected_on_socket(
        &self,
        pin: Fingerprint,
        path: ServingPathKind,
        remote_addr: Option<std::net::SocketAddr>,
    ) -> PeerConnection {
        self.connected_on_sockets_with_correlation(pin, path, remote_addr, None, None)
    }

    /// Takes that the holder of `pin` connected over `path`, recording the
    /// live remote and local `SocketAddr` (`#1288`, `#1289`) and TLS-derived
    /// opaque correlation ID (`#1297`).
    pub(super) fn connected_on_sockets_with_correlation(
        &self,
        pin: Fingerprint,
        path: ServingPathKind,
        remote_addr: Option<std::net::SocketAddr>,
        local_addr: Option<std::net::SocketAddr>,
        correlation_id: Option<String>,
    ) -> PeerConnection {
        let (remote_addr, local_addr) = if path == ServingPathKind::DirectWsl {
            (None, None)
        } else {
            (
                remote_addr,
                local_addr.filter(|addr| !addr.ip().is_unspecified()),
            )
        };
        let this_device_carrier =
            (path == ServingPathKind::RelayHttp2WebSocket).then_some(RelayLegCarrier::WebSocket);
        let id = pin.to_hex();
        let connection_id = NEXT_INCOMING_CONNECTION_ID.fetch_add(1, Ordering::Relaxed);
        let path_id = NEXT_INCOMING_PATH_ID.fetch_add(1, Ordering::Relaxed);
        {
            let mut connections = self.connections();
            connections.entry(id.clone()).or_default().insert(
                connection_id,
                LiveIncomingConnection {
                    connection_id,
                    correlation_id,
                    path_id,
                    observation_seq: 0,
                    route_instance: None,
                    kind: path,
                    this_device_carrier,
                    remote_addr,
                    local_addr,
                    backups: Vec::new(),
                    backup_evidence: BackupEvidence::Complete,
                    last_response_at: std::time::Instant::now(),
                    invalidated_at: None,
                    draining: false,
                    subscriptions: Vec::new(),
                    perf_reader: None,
                    perf_resetter: None,
                },
            );
        }
        self.record_incoming_event(
            &id,
            ConnectivityHistoryEvent::incoming(ConnectivityTransitionKind::Connected)
                .with_connection_id(format!("conn-in-{connection_id}"))
                .with_path(Some(path))
                .with_carrier(this_device_carrier),
        );
        self.note_seen(&id);
        self.tell_of(&id);
        self.tell_connectivity();
        PeerConnection {
            peers: self.clone(),
            id,
            connection_id,
        }
    }

    /// Whether the Peer `id` holds a connection to this Server now.
    pub(super) fn is_connected(&self, id: &str) -> bool {
        self.connections()
            .get(id)
            .is_some_and(|conns| !conns.is_empty())
    }

    /// Current serving path(s) for Peer `id`, distinguishing overlapping
    /// connections across paths and connection counts.
    pub(super) fn active_paths(&self, id: &str) -> Vec<PeerActivePath> {
        let connections = self.connections();
        let Some(peer_conns) = connections.get(id) else {
            return Vec::new();
        };
        let mut grouped: BTreeMap<PathKey, u32> = BTreeMap::new();
        for conn in peer_conns.values() {
            *grouped
                .entry((conn.kind, conn.this_device_carrier))
                .or_default() += 1;
        }
        grouped
            .into_iter()
            .filter(|&(_, count)| count > 0)
            .map(|((kind, local), count)| {
                let mut active = PeerActivePath::new(kind, count);
                active.this_device_carrier = local;
                active
            })
            .collect()
    }

    /// Withdraws current measurements across all live incoming connections on
    /// system wake or network change until fresh post-invalidation samples
    /// arrive (`#1252`, `#1282`).
    pub(super) fn invalidate_measurements(&self) {
        self.invalidate_measurements_at(std::time::Instant::now());
    }

    pub(super) fn invalidate_measurements_at(&self, now: std::time::Instant) {
        let mut resetters = Vec::new();
        let mut any = false;
        {
            let mut connections = self.connections();
            for peer_conns in connections.values_mut() {
                for conn in peer_conns.values_mut() {
                    if conn.invalidated_at.is_none_or(|prev| now >= prev) {
                        conn.invalidated_at = Some(now);
                        any = true;
                    }
                    if let Some(resetter) = &conn.perf_resetter {
                        resetters.push(Arc::clone(resetter));
                    }
                }
            }
        }
        for resetter in resetters {
            resetter(None);
        }
        if any {
            self.tell_connectivity();
        }
    }

    /// Individual live incoming connections across all enrolled peers (`#1278`).
    pub(super) fn live_connections(&self) -> Vec<LiveConnectionRecord> {
        self.live_connections_at(std::time::Instant::now())
    }

    pub(super) fn live_connections_at(&self, now: std::time::Instant) -> Vec<LiveConnectionRecord> {
        self.live_connections_with_sockets_at(now)
            .into_iter()
            .map(|entry| entry.record)
            .collect()
    }

    pub(super) fn live_connections_with_sockets(&self) -> Vec<LiveConnectionWithSocket> {
        self.live_connections_with_sockets_at(std::time::Instant::now())
    }

    pub(super) fn live_connections_with_sockets_at(
        &self,
        now: std::time::Instant,
    ) -> Vec<LiveConnectionWithSocket> {
        let enrolled: HashSet<String> = self.read().iter().map(|peer| peer.id.clone()).collect();
        let connections = self.connections();
        let mut records = Vec::new();
        for (peer_id, peer_conns) in connections.iter() {
            if !enrolled.contains(peer_id) {
                continue;
            }
            for conn in peer_conns.values() {
                records.push(LiveConnectionWithSocket {
                    record: conn.to_record(peer_id, peer_id, now),
                    remote_addr: conn.remote_addr,
                    local_addr: conn.local_addr,
                });
            }
        }
        records.sort_by(|a, b| a.record.connection_id.cmp(&b.record.connection_id));
        records
    }

    fn holds(&self, id: &str) -> bool {
        self.read().iter().any(|peer| peer.id == id)
    }

    /// Tells that the Peers moved, where `id` is one of them.
    fn tell_of(&self, id: &str) {
        if self.holds(id) {
            self.tell();
        }
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionTimestamp>> {
        self.activity
            .seen
            .lock()
            .expect("last seen Peer lock is not poisoned")
    }

    /// When `peer` was last heard from.
    pub(super) fn last_seen(&self, peer: &StoredPeer) -> Option<SessionTimestamp> {
        peer.last_seen_at.max(self.seen().get(&peer.id).copied())
    }

    /// Notes that the Peer `id`, where it is one, was heard from just now. It
    /// is told to nobody, and stored by [`Self::store_seen_every`].
    pub(super) fn note_seen(&self, id: &str) {
        if !self.holds(id) {
            return;
        }
        self.seen().insert(id.to_owned(), SessionTimestamp::now());
        self.last_seen_not_stored();
    }

    /// Notes that some Peer was seen since what is stored says it was.
    pub(super) fn last_seen_not_stored(&self) {
        self.activity
            .unstored
            .send_if_modified(|unstored| !std::mem::replace(unstored, true));
    }

    /// Brings when each of `peers`, about to be stored, was last seen up to
    /// now, and lets go of what is held of any other.
    pub(super) fn take_last_seen(&self, peers: &mut [StoredPeer]) {
        // Ahead of reading when each was, so one seen after that is stored yet.
        self.activity.unstored.send_replace(false);
        let mut seen = self.seen();
        seen.retain(|id, _| peers.iter().any(|peer| &peer.id == id));
        for peer in peers {
            peer.last_seen_at = peer.last_seen_at.max(seen.get(&peer.id).copied());
        }
    }

    /// Stores when each Peer was last seen, `interval` after the first seen
    /// since it last was: so however much they ask, once an `interval`.
    pub(super) async fn store_seen_every(&self, interval: tokio::time::Duration) {
        let mut unstored = self.activity.unstored.subscribe();
        loop {
            if unstored
                .wait_for(|unstored| *unstored)
                .await
                .map(drop)
                .is_err()
            {
                return;
            }
            tokio::time::sleep(interval).await;
            self.store_seen();
        }
    }

    /// Stores when each Peer was last seen as this Server stops, one still
    /// connected having been seen until now.
    pub(super) fn store_seen_at_stop(&self) {
        let connected = self.connections().keys().cloned().collect::<Vec<_>>();
        for id in connected {
            self.note_seen(&id);
        }
        self.store_seen();
    }

    fn store_seen(&self) {
        // Changing nothing stores that alone, where it moved.
        if let Err(failure) = self.change(|_| Ok(())) {
            tracing::warn!(
                "could not store when the Peers were last seen: {}",
                failure.message
            );
        }
    }
}

/// The Peers as this Server's own Clients are told of them, and what moves on
/// as any of them does.
#[derive(Clone)]
pub(crate) struct PeerListing(pub(super) PeerRecords);

impl PeerListing {
    pub(crate) fn list(&self) -> Vec<Peer> {
        self.0
            .read()
            .iter()
            .map(|peer| self.0.listed(peer))
            .collect()
    }

    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.0.changes.subscribe()
    }

    /// The Peers of a Server that has none, for a test of what else it tells.
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self(PeerRecords {
            file: std::path::PathBuf::new(),
            records: Arc::default(),
            changing: Arc::default(),
            behind: Arc::default(),
            activity: PeerActivity::default(),
            changes: Arc::new(watch::Sender::new(0)),
            ceilings: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{PeerCapability, PostureCeiling};

    fn peers_with_one(pin: Fingerprint) -> PeerRecords {
        let records = PeerListing::empty().0;
        let stored = StoredPeer {
            id: pin.to_hex(),
            pin,
            name: "Studio".to_owned(),
            offer: None,
            arrived_via_wsl: false,
            capabilities: vec![PeerCapability::SessionsRead],
            posture_ceiling: PostureCeiling::Routine,
            paired_at: None,
            last_seen_at: None,
            identity: None,
            grant_edits: 0,
            network_sharing: Default::default(),
        };
        records.records.write().unwrap().push(stored);
        records
    }

    #[test]
    fn incoming_draining_connection_appears_beside_replacement_until_closure() {
        let pin = Fingerprint::from_bytes([0x42; 32]);
        let peers = peers_with_one(pin);

        let conn1 = peers.connected_on(pin, ServingPathKind::DirectTcp);
        let sub = conn1
            .handle()
            .bind_subscription(SubscriptionKind::SessionEvents, Some("sess-1".to_owned()));
        let before = peers.live_connections();
        assert_eq!(before.len(), 1);
        let id1 = before[0].connection_id.clone();
        assert_eq!(before[0].work_state, ConnectionWorkState::CarryingWork);
        assert_eq!(before[0].subscriptions.len(), 1);

        // Mark conn1 draining and open a fresh replacement connection for the same peer.
        conn1.mark_draining();
        let conn2 = peers.connected_on(pin, ServingPathKind::DirectTcp);
        let overlapping = peers.live_connections();
        assert_eq!(overlapping.len(), 2);
        let draining = overlapping
            .iter()
            .find(|c| c.connection_id == id1)
            .expect("draining incoming connection visible");
        assert_eq!(draining.work_state, ConnectionWorkState::Draining);
        assert_eq!(draining.subscriptions.len(), 1);

        let replacement = overlapping
            .iter()
            .find(|c| c.connection_id != id1)
            .expect("replacement incoming connection visible");
        assert_eq!(replacement.work_state, ConnectionWorkState::Idle);
        assert_ne!(
            replacement.primary.as_ref().unwrap().path_id,
            draining.primary.as_ref().unwrap().path_id
        );

        // Actual closure removes the draining connection while leaving replacement live.
        drop(sub);
        drop(conn1);
        let after_close = peers.live_connections();
        assert_eq!(after_close.len(), 1);
        assert_eq!(after_close[0].connection_id, replacement.connection_id);
        drop(conn2);
        assert!(peers.live_connections().is_empty());
    }

    #[test]
    fn incoming_quic_same_kind_path_move_updates_path_instance_without_changing_connection_id() {
        let pin = Fingerprint::from_bytes([0x77; 32]);
        let peers = peers_with_one(pin);

        let mut conn = peers.connected_on(pin, ServingPathKind::DirectQuic);
        conn.moved_to(ServingPathKind::DirectQuic, None, Some(1));
        let first = peers.live_connections();
        assert_eq!(first.len(), 1);
        let conn_id = first[0].connection_id.clone();
        let path1 = first[0].primary.as_ref().unwrap().path_id.clone();

        // Moving to a different DirectQuic path instance (route 2) changes path_id while keeping connection_id.
        conn.moved_to(ServingPathKind::DirectQuic, None, Some(2));
        let second = peers.live_connections();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].connection_id, conn_id);
        let path2 = second[0].primary.as_ref().unwrap().path_id.clone();
        assert_ne!(
            path2, path1,
            "same-kind move to a distinct path instance must change path_id"
        );

        // Moving to RelayQuic route 3 with UDP, then switching only local leg carrier to WebSocket on route 3
        // keeps the same path_id and connection_id; moving to relay route 4 changes path_id.
        conn.moved_to(ServingPathKind::RelayQuic, Some(true), Some(3));
        let r3_udp = peers.live_connections();
        let path_r3 = r3_udp[0].primary.as_ref().unwrap().path_id.clone();
        assert_eq!(
            r3_udp[0].primary.as_ref().unwrap().this_device_carrier,
            Some(RelayLegCarrier::Udp)
        );
        conn.moved_to(ServingPathKind::RelayQuic, Some(false), Some(3));
        let r3_ws = peers.live_connections();
        assert_eq!(r3_ws[0].connection_id, conn_id);
        assert_eq!(
            r3_ws[0].primary.as_ref().unwrap().path_id,
            path_r3,
            "local relay leg carrier change on the same route keeps path_id intact"
        );
        assert_eq!(
            r3_ws[0].primary.as_ref().unwrap().this_device_carrier,
            Some(RelayLegCarrier::WebSocket)
        );
        conn.moved_to(ServingPathKind::RelayQuic, Some(true), Some(4));
        let r4 = peers.live_connections();
        assert_eq!(r4[0].connection_id, conn_id);
        assert_ne!(
            r4[0].primary.as_ref().unwrap().path_id,
            path_r3,
            "switching to a distinct relay route instance must change path_id"
        );
    }

    #[test]
    fn incoming_update_paths_promotes_backup_atomically_and_rejects_delayed_updates() {
        let pin = Fingerprint::from_bytes([0x88; 32]);
        let peers = peers_with_one(pin);

        let mut conn = peers.connected_on(pin, ServingPathKind::DirectQuic);
        // Seq 1: Direct primary (route 1) with validated RelayQuic UDP backup (route 2).
        assert!(conn.update_paths(
            1,
            ServingPathKind::DirectQuic,
            None,
            Some(1),
            vec![IncomingBackupPath {
                route_instance: 2,
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
            }],
            BackupEvidence::Complete,
        ));
        let before = peers.live_connections();
        assert_eq!(before.len(), 1);
        let conn_id = before[0].connection_id.clone();
        assert_eq!(before[0].backups.len(), 1);
        let backup_path_id = before[0].backups[0].path_id.clone();
        assert_eq!(before[0].backups[0].kind, ServingPathKind::RelayQuic);
        assert_eq!(
            before[0].backups[0].this_device_carrier,
            Some(RelayLegCarrier::Udp)
        );
        assert_eq!(before[0].backups[0].remote_carrier, None);

        // Seq 2: Promote route 2 atomically; backups become empty (old primary requires fresh validation).
        assert!(conn.update_paths(
            2,
            ServingPathKind::RelayQuic,
            Some(true),
            Some(2),
            Vec::new(),
            BackupEvidence::Complete,
        ));
        let promoted = peers.live_connections();
        assert_eq!(promoted[0].connection_id, conn_id);
        assert_eq!(
            promoted[0].primary.as_ref().unwrap().path_id,
            backup_path_id,
            "promoted backup carries its exact path_id into primary"
        );
        assert!(promoted[0].backups.is_empty());
        assert!(promoted[0].has_complete_no_backup());

        // Delayed seq 1 update MUST be rejected and must NOT revert primary or resurrect backup.
        assert!(!conn.update_paths(
            1,
            ServingPathKind::DirectQuic,
            None,
            Some(1),
            vec![IncomingBackupPath {
                route_instance: 2,
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
            }],
            BackupEvidence::Complete,
        ));
        let after_delayed = peers.live_connections();
        assert_eq!(
            after_delayed[0].primary.as_ref().unwrap().kind,
            ServingPathKind::RelayQuic
        );
        assert!(after_delayed[0].backups.is_empty());
    }

    #[test]
    fn incoming_measurements_withdraw_on_wake_and_relay_carrier_change() {
        use crate::protocol::{PathLatencyReading, PathLossReading, TransportByteCounters};
        use std::sync::atomic::AtomicUsize;
        use std::time::{Duration, Instant};

        let pin = Fingerprint::from_bytes([0x66; 32]);
        let peers = peers_with_one(pin);
        let mut conn = peers.connected_on(pin, ServingPathKind::RelayQuic);
        let handle = conn.handle();

        let t0 = Instant::now();
        let t_sample = t0 + Duration::from_secs(2);
        handle.note_activity_at(t_sample);

        let perf_state = Arc::new(StdMutex::new(shaman_pairing::CustomPathPerformance {
            smoothed_rtt: Some((Duration::from_millis(22), t_sample)),
            loss_window: Some((120, 3)),
            traffic_counters: Some(TransportByteCounters {
                bytes_sent: 50_000,
                bytes_received: 75_000,
                sampled_at_ms: 0,
            }),
        }));
        let resets = Arc::new(AtomicUsize::new(0));
        {
            let perf_read = Arc::clone(&perf_state);
            let perf_reset = Arc::clone(&perf_state);
            let resets_clone = Arc::clone(&resets);
            conn.attach_perf_reader(
                Arc::new(move |_| Some(*perf_read.lock().unwrap())),
                Arc::new(move |_| {
                    resets_clone.fetch_add(1, Ordering::AcqRel);
                    let mut p = perf_reset.lock().unwrap();
                    p.smoothed_rtt = None;
                    p.loss_window = Some((0, 0));
                }),
            );
        }
        assert!(conn.update_paths(
            1,
            ServingPathKind::RelayQuic,
            Some(true),
            Some(1),
            Vec::new(),
            BackupEvidence::Complete,
        ));

        // 1. Before invalidation: measured RTT, loss, and counters are visible.
        let before = peers.live_connections_at(t_sample + Duration::from_secs(3));
        let p_before = before[0].primary.as_ref().unwrap();
        assert_eq!(
            p_before.latency,
            PathLatencyReading::Measured {
                smoothed_ms: 22,
                sample_age_ms: 3_000,
            }
        );
        assert_eq!(
            p_before.loss,
            PathLossReading::Measured {
                lost_packets: 3,
                eligible_sent_packets: 120,
            }
        );
        assert!(p_before.traffic_counters.is_some());

        // 2. Wake/roam invalidation withdraws latency, loss, and counters and invokes resetter.
        let t_wake = t_sample + Duration::from_secs(5);
        peers.invalidate_measurements_at(t_wake);
        assert_eq!(resets.load(Ordering::Acquire), 1);
        let after_wake = peers.live_connections_at(t_wake + Duration::from_secs(1));
        let p_wake = after_wake[0].primary.as_ref().unwrap();
        assert_eq!(p_wake.latency, PathLatencyReading::AwaitingMeasurement);
        assert_eq!(p_wake.loss, PathLossReading::Unavailable);
        assert_eq!(p_wake.traffic_counters, None);

        // 3. Fresh post-wake activity & sample restore readings.
        let t_post = t_wake + Duration::from_secs(2);
        handle.note_activity_at(t_post);
        *perf_state.lock().unwrap() = shaman_pairing::CustomPathPerformance {
            smoothed_rtt: Some((Duration::from_millis(18), t_post)),
            loss_window: Some((100, 0)),
            traffic_counters: Some(TransportByteCounters {
                bytes_sent: 60_000,
                bytes_received: 85_000,
                sampled_at_ms: 0,
            }),
        };
        let restored = peers.live_connections_at(t_post + Duration::from_secs(2));
        let p_restored = restored[0].primary.as_ref().unwrap();
        assert_eq!(
            p_restored.latency,
            PathLatencyReading::Measured {
                smoothed_ms: 18,
                sample_age_ms: 2_000,
            }
        );
        assert_eq!(
            p_restored.loss,
            PathLossReading::Measured {
                lost_packets: 0,
                eligible_sent_packets: 100,
            }
        );

        // 4. Relay carrier change (UDP -> WebSocket) on the same route_instance resets measurements.
        assert!(conn.update_paths(
            2,
            ServingPathKind::RelayQuic,
            Some(false),
            Some(1),
            Vec::new(),
            BackupEvidence::Complete,
        ));
        assert_eq!(resets.load(Ordering::Acquire), 2);
    }

    #[test]
    fn incoming_direct_quic_socket_correlates_and_updates_across_handoff() {
        let pin = Fingerprint::from_bytes([0x44; 32]);
        let peers = peers_with_one(pin);

        let initial_addr: std::net::SocketAddr = "100.80.0.9:51234".parse().unwrap();
        let mut conn =
            peers.connected_on_socket(pin, ServingPathKind::DirectQuic, Some(initial_addr));
        let live = peers.live_connections_with_sockets();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].remote_addr, Some(initial_addr));

        // Non-primary update (backup added) preserves the current primary socket address.
        assert!(conn.update_paths_with_socket(
            1,
            ServingPathKind::DirectQuic,
            None,
            None,
            vec![IncomingBackupPath {
                route_instance: 2,
                kind: ServingPathKind::RelayQuic,
                this_device_carrier: Some(RelayLegCarrier::Udp),
            }],
            BackupEvidence::Complete,
            None,
        ));
        assert_eq!(
            peers.live_connections_with_sockets()[0].remote_addr,
            Some(initial_addr)
        );

        // Handoff to a new direct QUIC path with a new live socket address updates to the new socket.
        let new_addr: std::net::SocketAddr = "100.80.0.15:54321".parse().unwrap();
        assert!(conn.update_paths_with_socket(
            2,
            ServingPathKind::DirectQuic,
            None,
            Some(3),
            Vec::new(),
            BackupEvidence::Complete,
            Some(new_addr),
        ));
        assert_eq!(
            peers.live_connections_with_sockets()[0].remote_addr,
            Some(new_addr)
        );

        // Handoff to a relay path without an observed outer socket clears the pre-handoff socket.
        assert!(conn.update_paths_with_socket(
            3,
            ServingPathKind::RelayQuic,
            Some(true),
            Some(2),
            Vec::new(),
            BackupEvidence::Complete,
            None,
        ));
        assert_eq!(peers.live_connections_with_sockets()[0].remote_addr, None);
    }
}
