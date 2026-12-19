//! How this Server's Peers come and go: which hold a connection to it now, and
//! when each was last heard from.
//!
//! Which are connected is known only while the Server runs. When one was last
//! seen moves here, beside the records, with everything it asks. It is stored
//! in them with whatever next changes them, a while after it first moves at
//! the latest, and as the Server stops. A Peer coming or going is told as any
//! change of the Peers is; one merely heard from again is not.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use shaman_identity::Fingerprint;

use super::{Arc, PeerRecords, StdMutex, StoredPeer, watch};
use crate::protocol::{
    BoundSubscription, ConnectionDirection, ConnectionWorkState, LiveConnectionRecord,
    MissingConnectionEvidence, PathInstance, Peer, PeerActivePath, RelayLegCarrier,
    ServingPathKind, SessionTimestamp, SubscriptionKind,
};

static NEXT_INCOMING_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INCOMING_PATH_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INCOMING_SUBSCRIPTION_ID: AtomicU64 = AtomicU64::new(1);

type PathKey = (ServingPathKind, Option<RelayLegCarrier>);

#[derive(Clone, Debug)]
struct LiveIncomingConnection {
    connection_id: u64,
    path_id: u64,
    kind: ServingPathKind,
    this_device_carrier: Option<RelayLegCarrier>,
    draining: bool,
    subscriptions: Vec<BoundSubscription>,
}

impl LiveIncomingConnection {
    fn to_record(&self, peer_fingerprint: &str, peer_id: &str) -> LiveConnectionRecord {
        let mut missing_evidence = Vec::new();
        if self.kind == ServingPathKind::RelayQuic && self.this_device_carrier.is_none() {
            missing_evidence.push(MissingConnectionEvidence::ThisDeviceRelayCarrier);
        }
        if self.kind.is_relay() {
            missing_evidence.push(MissingConnectionEvidence::RemoteRelayCarrier);
        }
        let primary = if self.kind == ServingPathKind::Unknown {
            missing_evidence.push(MissingConnectionEvidence::PrimaryPath);
            None
        } else {
            Some(PathInstance {
                path_id: format!("path-in-{}", self.path_id),
                kind: self.kind,
                this_device_carrier: self.this_device_carrier,
                remote_carrier: None,
            })
        };
        let work_state = if self.draining {
            ConnectionWorkState::Draining
        } else if !self.subscriptions.is_empty() {
            ConnectionWorkState::CarryingWork
        } else {
            ConnectionWorkState::Idle
        };
        LiveConnectionRecord {
            connection_id: format!("conn-in-{}", self.connection_id),
            direction: ConnectionDirection::Incoming,
            peer_fingerprint: peer_fingerprint.to_owned(),
            remote_alias: None,
            peer_id: Some(peer_id.to_owned()),
            primary,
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
    /// When each Peer, by its id, was last heard from since this Server
    /// started.
    seen: Arc<StdMutex<HashMap<String, SessionTimestamp>>>,
    /// Whether any Peer was seen since that was last stored.
    unstored: Arc<watch::Sender<bool>>,
}

impl Default for PeerActivity {
    fn default() -> Self {
        Self {
            connections: Arc::default(),
            connectivity_changes: Arc::new(watch::Sender::new(0)),
            seen: Arc::default(),
            unstored: Arc::new(watch::Sender::new(false)),
        }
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

    /// Move exactly one open connection without reporting a disconnect or
    /// changing the last time the peer made a request.
    pub(super) fn moved_to(&mut self, kind: ServingPathKind, udp: Option<bool>) {
        let local = udp.map(|used| {
            if used {
                RelayLegCarrier::Udp
            } else {
                RelayLegCarrier::WebSocket
            }
        });
        let changed = {
            let mut connections = self.peers.connections();
            let Some(peer_conns) = connections.get_mut(&self.id) else {
                return;
            };
            let Some(conn) = peer_conns.get_mut(&self.connection_id) else {
                return;
            };
            if conn.kind == kind && conn.this_device_carrier == local {
                false
            } else {
                if conn.kind != kind {
                    conn.path_id = NEXT_INCOMING_PATH_ID.fetch_add(1, Ordering::Relaxed);
                }
                conn.kind = kind;
                conn.this_device_carrier = local;
                true
            }
        };
        if changed {
            self.peers.tell_of(&self.id);
            self.peers.tell_connectivity();
        }
    }
}

impl Drop for PeerConnection {
    fn drop(&mut self) {
        let changed = {
            let mut connections = self.peers.connections();
            if let Some(peer_conns) = connections.get_mut(&self.id) {
                let removed = peer_conns.remove(&self.connection_id).is_some();
                if peer_conns.is_empty() {
                    connections.remove(&self.id);
                }
                removed
            } else {
                false
            }
        };
        self.peers.note_seen(&self.id);
        if changed {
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

    fn tell_connectivity(&self) {
        self.activity
            .connectivity_changes
            .send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    pub(super) fn connectivity_changes(&self) -> watch::Receiver<u64> {
        self.activity.connectivity_changes.subscribe()
    }

    /// Takes that the holder of `pin` connected over `path`, until what this
    /// answers is let go.
    pub(super) fn connected_on(&self, pin: Fingerprint, path: ServingPathKind) -> PeerConnection {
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
                    path_id,
                    kind: path,
                    this_device_carrier,
                    draining: false,
                    subscriptions: Vec::new(),
                },
            );
        }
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

    /// Individual live incoming connections across all enrolled peers (`#1278`).
    pub(super) fn live_connections(&self) -> Vec<LiveConnectionRecord> {
        let enrolled: HashMap<String, String> = self
            .read()
            .iter()
            .map(|peer| (peer.id.clone(), peer.id.clone()))
            .collect();
        let connections = self.connections();
        let mut records = Vec::new();
        for (peer_id, peer_conns) in connections.iter() {
            if !enrolled.contains_key(peer_id) {
                continue;
            }
            for conn in peer_conns.values() {
                records.push(conn.to_record(peer_id, peer_id));
            }
        }
        records.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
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
