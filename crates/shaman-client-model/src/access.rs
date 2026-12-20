//! Shared access readings and typed local requests. Each UI owns its drafts.
use crate::connectivity::RemoteConnectionState;
use crate::events::ManagedEvent;
use shaman_protocol::{Peer, Remote, UpdatePeerRequest};
use shaman_text::shown_text::short_fingerprint;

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

/// Public standing only. The invitation text and login challenges belong
/// to the workflow that requested them.
#[derive(Clone, Debug, Default)]
pub struct AccessFlow {
    pub interactive_busy: bool,
    pub invite: shaman_protocol::InviteStanding,
    pub offers: shaman_protocol::PairBackOffers,
    pub relays: Option<shaman_protocol::RelayListing>,
    pub ready: bool,
    peers_received: bool,
    remotes_received: bool,
}

impl AccessFlow {
    /// Return true when a new attachment invalidates private work. Empty
    /// lists count, but neither list from a previous attachment counts.
    pub(crate) fn hear(&mut self, event: &ManagedEvent) -> bool {
        match event {
            ManagedEvent::Connecting
            | ManagedEvent::Recovering(_)
            | ManagedEvent::ServerShutdown(_)
            | ManagedEvent::Fatal(_)
            | ManagedEvent::Connected(_) => {
                *self = Self::default();
                return true;
            }
            ManagedEvent::Peers(_) => self.peers_received = true,
            ManagedEvent::Remotes(_) => self.remotes_received = true,
            ManagedEvent::InteractiveBusy(busy) => self.interactive_busy = *busy,
            ManagedEvent::PairBack(offers) => self.offers.clone_from(offers),
            ManagedEvent::InviteStanding(invite) => self.invite.clone_from(invite),
            ManagedEvent::Relays(listing) => self.relays = Some(listing.public_progress()),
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
    pub fn outstanding(&self) -> Vec<(String, String)> {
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
            lines.push((
                format!("held-{}", offer.id),
                if offer.answer.is_some() {
                    format!("Pairing back with {}", offer.peer)
                } else {
                    format!(
                        "{} · {} offered to pair back. Answer in /connect in the TUI.",
                        offer.peer,
                        short_fingerprint(&offer.fingerprint)
                    )
                },
            ));
        }
        for offer in &self.offers.made {
            lines.push((
                format!("made-{}", offer.id),
                if offer.withdrawn {
                    format!("Withdrawing offer to {}", offer.remote)
                } else {
                    format!(
                        "Offered to pair back with {}. Withdraw in /connect in the TUI.",
                        offer.remote
                    )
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
        if self
            .offers
            .held
            .iter()
            .any(|offer| offer.fingerprint == self.fingerprint)
        {
            effects.push_str(" The offer to pair back ends.");
        }
        effects
    }

    pub fn outbound(&self) -> String {
        if self.remotes.is_empty() {
            return match self
                .offers
                .held
                .iter()
                .find(|o| o.fingerprint == self.fingerprint)
            {
                Some(o) if o.answer.is_some() => "Pairing back pending · no access",
                Some(_) => "Offer pending · no access",
                None => "Not paired",
            }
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
        // Made offers identify the existing local remote by its local name.
        match self
            .offers
            .made
            .iter()
            .find(|o| self.remotes.iter().any(|r| r.name == o.remote))
        {
            Some(o) if o.withdrawn => "Withdrawing offer · no access",
            Some(_) => "Offer sent · no access",
            None => "Not paired",
        }
        .into()
    }
}
