//! How this Server's Peers come and go: which hold a connection to it now, and
//! when each was last heard from.
//!
//! Which are connected is known only while the Server runs. When one was last
//! seen moves here, beside the records, with everything it asks. It is stored
//! in them with whatever next changes them, a while after it first moves at
//! the latest, and as the Server stops. A Peer coming or going is told as any
//! change of the Peers is; one merely heard from again is not.

use std::collections::{BTreeMap, HashMap};

use shaman_identity::Fingerprint;

use super::{Arc, PeerRecords, StdMutex, StoredPeer, watch};
use crate::protocol::{Peer, PeerActivePath, RelayLegCarrier, ServingPathKind, SessionTimestamp};

type Path = (ServingPathKind, Option<RelayLegCarrier>);
type Connections = HashMap<String, BTreeMap<Path, u32>>;

#[derive(Clone)]
pub(super) struct PeerActivity {
    /// Active connection counts per serving path for each key, by its
    /// fingerprint, enrolled or yet to: a connection a key enrolls over goes
    /// on as its Peer's, and overlapping connections (e.g. direct QUIC +
    /// direct TCP) are preserved distinctly.
    connections: Arc<StdMutex<Connections>>,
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
            seen: Arc::default(),
            unstored: Arc::new(watch::Sender::new(false)),
        }
    }
}

/// A connection the Peer of one key holds over `path`, for as long as this is.
pub(super) struct PeerConnection {
    peers: PeerRecords,
    id: String,
    path: Path,
}

impl PeerConnection {
    /// Move exactly one open connection without reporting a disconnect or
    /// changing the last time the peer made a request.
    pub(super) fn moved_to(&mut self, kind: ServingPathKind, udp: Option<bool>) {
        let path = (
            kind,
            udp.map(|used| {
                if used {
                    RelayLegCarrier::Udp
                } else {
                    RelayLegCarrier::WebSocket
                }
            }),
        );
        if self.path == path {
            return;
        }
        {
            let mut connections = self.peers.connections();
            let Some(paths) = connections.get_mut(&self.id) else {
                return;
            };
            let Some(previous) = paths.get_mut(&self.path) else {
                return;
            };
            *previous -= 1;
            if *previous == 0 {
                paths.remove(&self.path);
            }
            *paths.entry(path).or_default() += 1;
            self.path = path;
        }
        self.peers.tell_of(&self.id);
    }
}

impl Drop for PeerConnection {
    fn drop(&mut self) {
        let changed = {
            let mut connections = self.peers.connections();
            if let Some(paths) = connections.get_mut(&self.id) {
                let mut path_changed = false;
                if let Some(count) = paths.get_mut(&self.path) {
                    *count = count.saturating_sub(1);
                    path_changed = true;
                    if *count == 0 {
                        paths.remove(&self.path);
                    }
                }
                if paths.is_empty() {
                    connections.remove(&self.id);
                }
                path_changed
            } else {
                false
            }
        };
        self.peers.note_seen(&self.id);
        if changed {
            self.peers.tell_of(&self.id);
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

    /// Takes that the holder of `pin` connected over `path`, until what this
    /// answers is let go.
    pub(super) fn connected_on(&self, pin: Fingerprint, path: ServingPathKind) -> PeerConnection {
        let path = (
            path,
            (path == ServingPathKind::RelayHttp2WebSocket).then_some(RelayLegCarrier::WebSocket),
        );
        let id = pin.to_hex();
        {
            let mut connections = self.connections();
            let paths = connections.entry(id.clone()).or_default();
            let count = paths.entry(path).or_default();
            *count = count.saturating_add(1);
        }
        self.note_seen(&id);
        self.tell_of(&id);
        PeerConnection {
            peers: self.clone(),
            id,
            path,
        }
    }

    /// Whether the Peer `id` holds a connection to this Server now.
    pub(super) fn is_connected(&self, id: &str) -> bool {
        self.connections()
            .get(id)
            .is_some_and(|paths| !paths.is_empty())
    }

    /// Current serving path(s) for Peer `id`, distinguishing overlapping
    /// connections across paths and connection counts.
    pub(super) fn active_paths(&self, id: &str) -> Vec<PeerActivePath> {
        let connections = self.connections();
        let Some(paths) = connections.get(id) else {
            return Vec::new();
        };
        paths
            .iter()
            .filter(|&(_, &count)| count > 0)
            .map(|(&(kind, local), &count)| {
                let mut active = PeerActivePath::new(kind, count);
                active.this_device_carrier = local;
                active
            })
            .collect()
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
