//! How this Server's Peers come and go: which hold a connection to it now, and
//! when each was last heard from.
//!
//! Which are connected is known only while the Server runs. When one was last
//! seen moves in memory with everything it asks and is stored a while after,
//! however much it asks meanwhile, and as the Server stops. A Peer coming or
//! going is told as any change of the Peers is; one merely heard from again is
//! not.

use std::collections::HashMap;

use super::{Arc, PeerRecords, StdMutex, fingerprint, watch, write_private_json};
use crate::protocol::{Peer, SessionTimestamp};

#[derive(Clone)]
pub(super) struct PeerActivity {
    /// How many connections each key holds, by its fingerprint, enrolled or
    /// yet to: a connection a key enrolls over goes on as its Peer's.
    connections: Arc<StdMutex<HashMap<String, usize>>>,
    /// Whether any Peer was seen since that was last stored.
    unstored: Arc<watch::Sender<bool>>,
}

impl Default for PeerActivity {
    fn default() -> Self {
        Self {
            connections: Arc::default(),
            unstored: Arc::new(watch::Sender::new(false)),
        }
    }
}

/// A connection the Peer of one key holds, for as long as this is.
pub(super) struct PeerConnection {
    peers: PeerRecords,
    id: String,
}

impl Drop for PeerConnection {
    fn drop(&mut self) {
        let last = {
            let mut connections = self.peers.connections();
            let held = connections.get_mut(&self.id).map(|held| {
                *held -= 1;
                *held
            });
            if held == Some(0) {
                connections.remove(&self.id);
            }
            held == Some(0)
        };
        self.peers.note_seen(&self.id);
        if last {
            self.peers.tell_of(&self.id);
        }
    }
}

impl PeerRecords {
    fn connections(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.activity
            .connections
            .lock()
            .expect("Peer connection lock is not poisoned")
    }

    /// Takes that the holder of `public_key` connected, until what this
    /// answers is let go.
    pub(super) fn connected(&self, public_key: &[u8]) -> PeerConnection {
        let id = fingerprint(public_key);
        let first = {
            let mut connections = self.connections();
            let held = connections.entry(id.clone()).or_default();
            *held += 1;
            *held == 1
        };
        self.note_seen(&id);
        if first {
            self.tell_of(&id);
        }
        PeerConnection {
            peers: self.clone(),
            id,
        }
    }

    /// Whether the Peer `id` holds a connection to this Server now.
    pub(super) fn is_connected(&self, id: &str) -> bool {
        self.connections().contains_key(id)
    }

    /// Tells that the Peers moved, where `id` is one of them.
    fn tell_of(&self, id: &str) {
        if self.read().iter().any(|peer| peer.id == id) {
            self.tell();
        }
    }

    /// Notes that the Peer `id`, where it is one, was heard from just now. It
    /// is told to nobody, and stored by [`Self::store_seen_every`].
    pub(super) fn note_seen(&self, id: &str) {
        let seen = {
            let mut held = self.write();
            let peer = held.iter_mut().find(|peer| peer.id == id);
            peer.map(|peer| peer.last_seen_at = Some(SessionTimestamp::now()))
        };
        if seen.is_some() {
            self.activity
                .unstored
                .send_if_modified(|unstored| !std::mem::replace(unstored, true));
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
        // Held as a change of the records holds it, so the file is never
        // written older than one just stored.
        let held = self.write();
        if !self.activity.unstored.send_replace(false) {
            return;
        }
        if let Err(error) = write_private_json(&self.file, &*held) {
            self.activity.unstored.send_replace(true);
            tracing::warn!("could not store when the Peers were last seen: {error:#}");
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
            behind: Arc::default(),
            activity: PeerActivity::default(),
            changes: Arc::new(watch::Sender::new(0)),
        })
    }
}
