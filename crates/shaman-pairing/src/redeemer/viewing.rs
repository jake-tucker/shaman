//! Live local readers share one demand follower per authenticated client.
//! The response body owns each reader until it ends or is dropped.

use super::{PairingKey, Redeemer, RemoteBody, RemoteBodyKind, StoredRemote, StrongClient};
use shaman_protocol::RelayListing;
use std::sync::Arc;
use tokio::sync::watch;

impl RemoteBody {
    /// Hold viewing demand for this stream on the pairing that answered it.
    /// A phone reports its visibility separately and never opts in here.
    pub fn viewed_through(&mut self, redeemer: &Redeemer, logins: watch::Receiver<RelayListing>) {
        if let RemoteBodyKind::Coming(coming) = &mut self.0
            && coming.viewer.is_none()
            && let Some(client) = &coming.interest
        {
            let remote = redeemer
                .remotes
                .read()
                .unwrap()
                .iter()
                .find(|stored| client.pins(stored.server_pin, stored.generation))
                .cloned();
            if let Some(remote) = remote {
                coming.viewer = Some(SessionViewer::new(
                    redeemer.clone(),
                    client.clone(),
                    remote,
                    logins,
                ));
            }
        }
    }
}

/// Count readers on the exact client that answered, even across a rename
/// or a new pairing with the same name and fingerprint.
#[derive(Default)]
pub(crate) struct SessionViewers {
    count: usize,
    following: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Clone)]
struct ViewedPairing {
    redeemer: Redeemer,
    client: StrongClient,
    original: Arc<StoredRemote>,
}

impl ViewedPairing {
    fn update(&self, viewing: bool) {
        let remote = self
            .redeemer
            .remotes
            .read()
            .unwrap()
            .iter()
            .find(|stored| PairingKey::of(stored) == PairingKey::of(&self.original))
            .cloned();
        if let Some(ways) = self.redeemer.relays.get() {
            let viewing = viewing && remote.is_some();
            let remote = remote.as_ref().unwrap_or(&self.original);
            self.redeemer
                .apply_packet_viewing(&self.client, remote, ways, true, viewing, false);
        }
    }

    fn follow(&self, mut logins: watch::Receiver<RelayListing>) -> tokio::task::JoinHandle<()> {
        let mut installed = self.client.carrier_installed.subscribe();
        let mut connections = self.redeemer.connectivity_changes();
        let mut offers = self.redeemer.told_changes();
        let mut records = self.redeemer.listing_changes();
        let pairing = self.clone();
        tokio::spawn(async move {
            loop {
                let changed = tokio::select! {
                    result = installed.changed() => result,
                    result = logins.changed() => result,
                    result = connections.changed() => result,
                    result = offers.changed() => result,
                    result = records.changed() => result,
                };
                if changed.is_err() {
                    return;
                }
                // Serialize refresh with the final reader leaving, even when
                // cancellation arrived while this task was already running.
                let readers = pairing.client.session_viewers.lock().unwrap();
                if readers.count == 0 {
                    return;
                }
                pairing.update(true);
            }
        })
    }
}

pub(super) struct SessionViewer(ViewedPairing);

impl SessionViewer {
    fn new(
        redeemer: Redeemer,
        client: StrongClient,
        remote: StoredRemote,
        logins: watch::Receiver<RelayListing>,
    ) -> Self {
        let pairing = ViewedPairing {
            redeemer,
            client,
            original: Arc::new(remote),
        };
        {
            let mut readers = pairing.client.session_viewers.lock().unwrap();
            readers.count += 1;
            if readers.count == 1 {
                readers.following = Some(pairing.follow(logins));
            }
            pairing.update(true);
        }
        Self(pairing)
    }
}

impl Drop for SessionViewer {
    fn drop(&mut self) {
        let mut readers = self.0.client.session_viewers.lock().unwrap();
        readers.count -= 1;
        if readers.count == 0 {
            if let Some(task) = readers.following.take() {
                task.abort();
            }
            self.0.update(false);
        }
    }
}
