//! Authenticated local app streams share one follower. Only live pairings
//! participate. No catalog scope change or session switch resets demand.
use super::{Redeemer, StrongClient};
use shaman_protocol::RelayListing;
use tokio::sync::watch;

#[derive(Default)]
pub(super) struct Apps {
    count: usize,
    following: Option<tokio::task::JoinHandle<()>>,
    // A narrower catalog may drop the last session or listing subscription.
    // Keep its live client until the app leaves or the connection goes away.
    live: Vec<StrongClient>,
}

struct App(Redeemer);

impl Redeemer {
    /// Hold this guard for the lifetime of a desktop or terminal app stream.
    pub fn open_app(&self, mut logins: watch::Receiver<RelayListing>) -> impl Drop + use<> {
        let mut apps = self.apps.lock().unwrap();
        apps.count += 1;
        if apps.count == 1 {
            let mut connections = self.connectivity_changes();
            let mut offers = self.told_changes();
            let mut records = self.listing_changes();
            let mut installed = self.packet_changes();
            let owner = self.clone();
            apps.following = Some(tokio::spawn(async move {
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
                    let mut apps = owner.apps.lock().unwrap();
                    if apps.count == 0 {
                        return;
                    }
                    owner.refresh_apps(&mut apps);
                }
            }));
            self.refresh_apps(&mut apps);
        }
        App(self.clone())
    }

    fn refresh_apps(&self, apps: &mut Apps) {
        let ways = self.relays.get();
        let mut live = Vec::new();
        for remote in self.records() {
            if remote.uncommitted {
                continue;
            }
            let Some(client) = self.client_of(&remote.remote.name) else {
                continue;
            };
            if !client.pins(remote.server_pin, remote.generation) {
                continue;
            }
            let interested = apps.count != 0 && client.has_live_carrier();
            if let Some(ways) = ways {
                self.apply_packet_demand(
                    &client,
                    &remote,
                    ways,
                    super::PacketInterest::Local(interested),
                );
            } else {
                self.apply_direct_quic_upgrade_demand(
                    &client,
                    &remote,
                    super::PacketInterest::Local(interested),
                );
            }
            if interested
                && remote
                    .remote
                    .ways
                    .iter()
                    .any(|way| matches!(way, shaman_protocol::Way::Relay(_)))
            {
                live.push(client);
            }
        }
        apps.live = live;
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let mut apps = self.0.apps.lock().unwrap();
        apps.count -= 1;
        if apps.count == 0 {
            if let Some(task) = apps.following.take() {
                task.abort();
            }
            self.0.refresh_apps(&mut apps);
        }
    }
}
