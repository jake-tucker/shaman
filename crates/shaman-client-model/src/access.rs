//! Shared access readings and typed local requests. Each UI owns its drafts.
use crate::events::ManagedEvent;
use shaman_protocol::UpdatePeerRequest;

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
                    format!("{} offered to pair back", offer.peer)
                },
            ));
        }
        for offer in &self.offers.made {
            lines.push((
                format!("made-{}", offer.id),
                if offer.withdrawn {
                    format!("Withdrawing offer to {}", offer.remote)
                } else {
                    format!("Offered to pair back with {}", offer.remote)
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
