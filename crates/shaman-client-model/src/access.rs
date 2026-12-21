//! Shared access readings and typed local requests. Each UI owns its drafts.
use crate::connectivity::RemoteConnectionState;
use crate::events::ManagedEvent;
use shaman_protocol::{Peer, Remote, UpdatePeerRequest};
use shaman_text::shown_text::short_fingerprint;

/// Which part of the local pairing list the reader asked to see.
#[derive(Clone, Copy, Debug)]
pub enum AccessTarget<'a> {
    Machines,
    Inbound,
    Session(&'a shaman_protocol::Outlook),
}

pub const DISCARD_QUESTION: &str = "Discard unsaved remote access changes?";
pub const DISCARD_EFFECTS: &str = "Discard your changes to continue, or cancel to keep editing.";

/// What a client asks of this machine's Server about its Peers, each under the request number its answer names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeerAsk<R> {
    /// `PATCH /v1/pairing/peers/{id}`: what the Peer may do here, changed whole or not at all.
    Update {
        request_id: R,
        peer_id: String,
        request: UpdatePeerRequest,
    },
    /// `PUT /v1/pairing/peers/{id}/network-sharing`: sets this machine's local
    /// sharing choice for an incoming directed pairing without touching its
    /// Grant or resuming a paused Peer (#1291).
    SetNetworkSharing {
        request_id: R,
        peer_id: String,
        share: bool,
    },
    /// `DELETE /v1/pairing/peers/{id}`.
    Remove { request_id: R, peer_id: String },
    /// `DELETE /v1/pairing/peers`, which discards whatever Invite stands too.
    RemoveEvery { request_id: R },
}

/// Whether what was asked about the Peers was done. What it changed arrives with the Peers the Server tells next.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeerAnswer<R, E> {
    Updated {
        request_id: R,
        result: Result<(), E>,
    },
    NetworkSharingSet {
        request_id: R,
        peer_id: String,
        result: Result<(), E>,
    },
    Removed {
        request_id: R,
        result: Result<(), E>,
    },
}

/// Where the reader is when directed to the terminal's pairing controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfferRoute {
    Terminal,
    Desktop,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingOffer {
    Held,
    Accepted,
    Made,
    Withdrawing,
}

impl PendingOffer {
    pub fn summary(self) -> &'static str {
        match self {
            Self::Held => "Offer pending · no access",
            Self::Accepted => "Pairing back pending · no access",
            Self::Made => "Offer sent · no access",
            Self::Withdrawing => "Withdrawing offer · no access",
        }
    }

    pub fn guidance(self, route: OfferRoute) -> String {
        let action = match self {
            Self::Held => "Answer",
            Self::Made => "Withdraw",
            Self::Accepted | Self::Withdrawing => "Check progress",
        };
        let destination = match route {
            OfferRoute::Terminal => "/connect",
            OfferRoute::Desktop => "/connect in the TUI",
        };
        format!("{action} in {destination}.")
    }

    fn held(offer: &shaman_protocol::HeldOffer) -> Self {
        if offer.answer.is_some() {
            Self::Accepted
        } else {
            Self::Held
        }
    }

    fn made(offer: &shaman_protocol::MadeOffer) -> Self {
        if offer.withdrawn {
            Self::Withdrawing
        } else {
            Self::Made
        }
    }
}

/// Public standing only. The invitation text and login challenges belong
/// to the workflow that requested them.
#[derive(Clone, Debug, Default)]
pub struct AccessFlow {
    pub interactive_busy: bool,
    pub invite: shaman_protocol::InviteStanding,
    pub offers: shaman_protocol::PairBackOffers,
    pub relays: Option<shaman_protocol::RelayListing>,
    pub editor: crate::remote_edit::Editor,
    next_check: u64,
    checks: Vec<Check>,
    incoming: Option<Box<shaman_protocol::LocalConnectivitySnapshot>>,
    pub entries: crate::relays::Entries,
    pub ready: bool,
    run: Option<uuid::Uuid>,
    peers_received: bool,
    remotes_received: bool,
}

#[derive(Clone, Debug)]
struct Check {
    id: u64,
    name: String,
    fingerprint: String,
    ways: Vec<shaman_protocol::Way>,
}

impl AccessFlow {
    pub fn is_checking(&self, name: &str) -> bool {
        self.checking().any(|n| n == name)
    }

    pub fn incoming(
        &self,
        peer: &str,
    ) -> (
        &[shaman_protocol::LiveConnectionRecord],
        &[shaman_protocol::RedactedHistoryEntry],
    ) {
        let Some(snapshot) = self.incoming.as_deref() else {
            return (&[], &[]);
        };
        let history = snapshot
            .incoming_history
            .iter()
            .find(|p| p.peer_id == peer)
            .map_or(&[][..], |p| p.history.as_slice());
        (&snapshot.connections, history)
    }

    pub(crate) fn observe_incoming(
        &mut self,
        snapshot: Box<shaman_protocol::LocalConnectivitySnapshot>,
    ) {
        if self.incoming.as_ref().is_some_and(|old| {
            old.server_epoch == snapshot.server_epoch && old.revision > snapshot.revision
        }) {
            return;
        }
        self.incoming = Some(snapshot);
    }

    pub fn checking(&self) -> impl Iterator<Item = &str> {
        self.checks.iter().map(|c| c.name.as_str())
    }

    pub fn check_target(&self, id: u64) -> Option<&str> {
        self.checks
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.as_str())
    }

    pub(crate) fn begin_check(&mut self, remote: &Remote) -> Option<u64> {
        if self
            .checks
            .iter()
            .any(|c| c.fingerprint == remote.fingerprint)
        {
            return None;
        }
        self.next_check = self.next_check.wrapping_add(1);
        self.checks.push(Check {
            id: self.next_check,
            name: remote.name.clone(),
            fingerprint: remote.fingerprint.clone(),
            ways: remote.ways.clone(),
        });
        Some(self.next_check)
    }
    pub(crate) fn finish_check(&mut self, name: &str) {
        self.checks.retain(|c| c.name != name);
    }

    /// Return true when a new attachment invalidates private work. Empty
    /// lists count, but neither list from a previous attachment counts.
    pub(crate) fn hear(&mut self, event: &ManagedEvent) -> bool {
        match event {
            ManagedEvent::Connecting
            | ManagedEvent::Recovering(_)
            | ManagedEvent::ServerShutdown(_)
            | ManagedEvent::Fatal(_)
            | ManagedEvent::Connected(_) => {
                if let ManagedEvent::Connected(health) = event {
                    if self.run.is_some_and(|run| run != health.instance_id) {
                        self.editor = Default::default();
                    }
                    self.run = Some(health.instance_id);
                }
                self.editor.close();
                self.entries.reset();
                *self = Self {
                    next_check: self.next_check,
                    run: self.run,
                    editor: std::mem::take(&mut self.editor),
                    entries: std::mem::take(&mut self.entries),
                    ..Self::default()
                };
                return true;
            }
            ManagedEvent::Peers(_) => self.peers_received = true,
            ManagedEvent::Remotes(remotes) => {
                self.checks.retain_mut(|check| {
                    let Some(remote) = remotes
                        .iter()
                        .find(|r| r.fingerprint == check.fingerprint && r.ways == check.ways)
                    else {
                        return false;
                    };
                    check.name.clone_from(&remote.name);
                    true
                });
                self.editor.observe(remotes);
                self.entries.machines_changed(remotes);
                self.remotes_received = true;
            }
            ManagedEvent::InteractiveBusy(busy) => self.interactive_busy = *busy,
            ManagedEvent::PairBack(offers) => self.offers.clone_from(offers),
            ManagedEvent::InviteStanding(invite) => self.invite.clone_from(invite),
            ManagedEvent::Relays(listing) => self.receive_relays(listing),
            // Identity ends the ordered attach burst.
            ManagedEvent::IdentityStanding(_) => {
                self.ready = self.peers_received && self.remotes_received
            }
            _ => {}
        }
        false
    }

    /// Outstanding work visible on both clients, independent of which
    /// client owns the input or can act on the offer.
    pub fn outstanding(&self, route: OfferRoute) -> Vec<(String, String)> {
        let mut lines = Vec::new();
        if self.invite.serial != 0 && self.invite.state == shaman_protocol::InviteState::Standing {
            lines.push(("invite".into(), "An invite is ready to use".to_owned()));
        }
        if self.interactive_busy {
            lines.push((
                "interactive".into(),
                "Interactive pairing in progress".to_owned(),
            ));
        }
        for offer in &self.offers.held {
            let guidance = PendingOffer::held(offer).guidance(route);
            let pin = short_fingerprint(&offer.fingerprint);
            lines.push((
                format!("held-{}", offer.id),
                if offer.answer.is_some() {
                    format!("Pairing back with {} · {pin}. {guidance}", offer.peer)
                } else {
                    format!("{} · {pin} offered to pair back. {guidance}", offer.peer)
                },
            ));
        }
        for offer in &self.offers.made {
            let guidance = PendingOffer::made(offer).guidance(route);
            lines.push((
                format!("made-{}", offer.id),
                if offer.withdrawn {
                    format!("Withdrawing offer to {}. {guidance}", offer.remote)
                } else {
                    format!("Offered to pair back with {}. {guidance}", offer.remote)
                },
            ));
        }
        if let Some(listing) = &self.relays {
            for relay in &listing.relays {
                if let Some(login) = relay
                    .login
                    .as_ref()
                    .filter(|login| !login.outcome.is_settled())
                {
                    lines.push((
                        format!("login-{}", login.attempt),
                        format!("Login in progress at {}", relay.address),
                    ));
                }
            }
        }
        lines
    }
}

/// One local perspective on an established identity. Until the server enforces
/// uniqueness, keep every outbound alias available for inspection.
pub struct MachineAccess<'a> {
    pub fingerprint: &'a str,
    display_pin: String,
    pub peer: Option<&'a Peer>,
    pub remotes: Vec<&'a Remote>,
    offers: &'a shaman_protocol::PairBackOffers,
}

impl AccessFlow {
    /// Only established records supply keys. Offers decorate a direction,
    /// never create a row or supply evidence for joining two records.
    pub fn machines<'a>(
        &'a self,
        peers: &'a [Peer],
        remotes: &'a [Remote],
    ) -> Vec<MachineAccess<'a>> {
        let mut rows = Vec::new();
        let mut indices = std::collections::HashMap::new();
        for fingerprint in peers
            .iter()
            .map(|p| p.fingerprint.as_str())
            .chain(remotes.iter().map(|r| r.fingerprint.as_str()))
        {
            indices.entry(fingerprint).or_insert_with(|| {
                rows.push(MachineAccess {
                    fingerprint,
                    display_pin: short_fingerprint(fingerprint).to_owned(),
                    peer: None,
                    remotes: vec![],
                    offers: &self.offers,
                });
                rows.len() - 1
            });
        }
        // Keep a visible distinction even when two short fingerprints collide.
        let mut prefixes = std::collections::HashMap::new();
        for row in &rows {
            *prefixes
                .entry(short_fingerprint(row.fingerprint))
                .or_insert(0usize) += 1;
        }
        for row in &mut rows {
            if prefixes[short_fingerprint(row.fingerprint)] > 1 {
                row.display_pin = row.fingerprint.to_owned();
            }
        }
        for peer in peers {
            rows[indices[peer.fingerprint.as_str()]].peer = Some(peer);
        }
        for remote in remotes {
            rows[indices[remote.fingerprint.as_str()]]
                .remotes
                .push(remote);
        }
        rows
    }
}

impl MachineAccess<'_> {
    pub fn name(&self) -> &str {
        self.remotes
            .first()
            .map(|r| r.name.as_str())
            .or_else(|| self.peer.map(|p| p.name.as_str()))
            .expect("a machine has a pairing")
    }

    pub fn label(&self) -> String {
        format!("{} · {}", self.name(), self.display_pin)
    }

    pub fn removal_effects(&self, here: &str) -> String {
        let Some(peer) = self.peer else {
            return String::new();
        };
        let mut effects = format!(
            "{} · {} loses access to {here}.",
            peer.name, self.display_pin
        );
        for remote in &self.remotes {
            effects.push_str(&format!(" {here} stays paired with {}.", remote.name));
        }
        if self.pending_outbound().is_some() {
            effects.push_str(" The offer to pair back ends.");
        }
        effects
    }

    pub fn remove_all_effects(here: &str) -> String {
        format!("All inbound access to {here} ends. Outbound pairings stay in place.")
    }

    pub fn pending_outbound(&self) -> Option<PendingOffer> {
        self.offers
            .held
            .iter()
            .find(|offer| offer.fingerprint == self.fingerprint)
            .map(PendingOffer::held)
    }

    pub fn pending_inbound(&self) -> Option<PendingOffer> {
        // Made offers identify an existing remote by its local name.
        self.offers
            .made
            .iter()
            .find(|offer| self.remotes.iter().any(|r| r.name == offer.remote))
            .map(PendingOffer::made)
    }

    pub fn outbound(&self) -> String {
        if self.remotes.is_empty() {
            return self
                .pending_outbound()
                .map_or("Not paired", PendingOffer::summary)
                .into();
        }
        self.remotes
            .iter()
            .map(|remote| {
                let grant = remote.grant().map_or_else(
                    || "Grant unknown".into(),
                    |g| format!("Last known: {}", g.summary()),
                );
                let status = RemoteConnectionState::from_status(remote.status).label();
                if self.remotes.len() > 1 {
                    format!("{} · {grant} · {status}", remote.name)
                } else {
                    format!("{grant} · {status}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn inbound(&self) -> String {
        if let Some(peer) = self.peer {
            let grant = peer
                .grant
                .grant()
                .map_or_else(|| "Grant unknown".into(), |g| g.summary());
            let connection = if peer.connected {
                "Connected"
            } else {
                "Disconnected"
            };
            let update = if peer.behind {
                " · Update Shaman there"
            } else {
                ""
            };
            return format!("{grant} · {connection}{update}");
        }
        self.pending_inbound()
            .map_or("Not paired", PendingOffer::summary)
            .into()
    }
}
