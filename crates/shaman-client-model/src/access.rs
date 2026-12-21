//! Shared access readings and typed local requests. Each UI owns its drafts.
use crate::connectivity::RemoteConnectionState;
use crate::events::ManagedEvent;
use crate::paired_peers::RemovalWords;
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
    Remove {
        request_id: R,
        paired_at: Option<shaman_protocol::SessionTimestamp>,
        peer_id: String,
    },
    /// `DELETE /v1/pairing/peers`, which discards whatever Invite stands too.
    RemoveEvery {
        request_id: R,
        review: Box<shaman_protocol::InboundReview>,
    },
    RemoveRemote {
        request_id: R,
        target: RemoteTarget,
    },
    EndInvite {
        request_id: R,
        serial: u64,
    },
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
    RemoteRemoved {
        request_id: R,
        result: Result<shaman_protocol::RemoteRemoval, E>,
    },
    Removed {
        request_id: R,
        result: Result<(), E>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteTarget {
    pub name: String,
    pub fingerprint: String,
}

impl From<&Remote> for RemoteTarget {
    fn from(remote: &Remote) -> Self {
        Self {
            name: remote.name.clone(),
            fingerprint: remote.fingerprint.clone(),
        }
    }
}

impl RemoteTarget {
    pub fn words(&self) -> crate::paired_peers::RemovalWords {
        crate::paired_peers::RemovalWords {
            question: format!("Remove “{}” as a remote?", self.name),
            effects: "If withdrawal is not confirmed, access and delegated work may remain there.",
            confirm: "Remove remote",
        }
    }

    fn effects(
        &self,
        here: &str,
        peer: Option<&Peer>,
        offered: bool,
        distro: Option<&str>,
    ) -> String {
        let mut words = format!(
            "{here} loses access to {} · {}. Delegated work through it fails. Ordinary sessions remain.",
            self.name,
            short_fingerprint(&self.fingerprint)
        );
        if let Some(peer) = peer {
            words.push_str(&format!(" {} keeps access to {here}.", peer.name));
        }
        if let Some(distro) = distro {
            words.push(' ');
            words.push_str(&crate::wsl::removal_effects(distro));
        }
        if offered {
            words.push_str(" The offer to pair back ends.");
        }
        words
    }
}

pub fn removal_outcome(removal: &shaman_protocol::RemoteRemoval) -> String {
    let name = &removal.name;
    if removal.acknowledged {
        format!("Removed {name}. Withdrawal confirmed.")
    } else {
        format!(
            "Removed {name} from this machine. {name} may still allow this machine access. Remove it from {name}’s peers to be sure. An offer or delegated work may remain there."
        )
    }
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
    Paused(&'static str),
    Made,
    Withdrawing,
}

impl PendingOffer {
    pub fn summary(self) -> &'static str {
        match self {
            Self::Paused(_) => "Pairing back paused",
            Self::Held => "Offer pending · no access",
            Self::Accepted => "Pairing back pending · no access",
            Self::Made => "Offer sent · no access",
            Self::Withdrawing => "Withdrawing offer · no access",
        }
    }

    pub fn guidance(self, route: OfferRoute) -> String {
        let destination = match route {
            OfferRoute::Terminal => "/connect",
            OfferRoute::Desktop => "Manage",
        };
        let action = match self {
            Self::Paused(reason) => return format!("{reason} Cancel acceptance in {destination}."),
            Self::Held => "Answer",
            Self::Made => "Withdraw",
            Self::Accepted | Self::Withdrawing => "Check progress",
        };
        format!("{action} in {destination}.")
    }

    fn held(offer: &shaman_protocol::HeldOffer) -> Self {
        if let Some(answer) = &offer.answer {
            answer.pause_reason().map_or(Self::Accepted, Self::Paused)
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
    pub running: Option<bool>,
    pub removal_report: Option<String>,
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
    pub(crate) run: Option<uuid::Uuid>,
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
    pub(crate) fn clear_on_identity_change(&mut self) {
        self.entries.reset();
        self.entries.notice = "Identity changed. Start a fresh login.".into();
        self.editor.close();
        self.offers = Default::default();
        self.invite = Default::default();
        self.interactive_busy = false;
    }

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
            ManagedEvent::InviteStanding(invite) if invite.serial < self.invite.serial => {
                self.invite.bound.clone_from(&invite.bound);
            }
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
        if self.invite.is_standing() {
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
                if offer.is_paused() {
                    format!(
                        "Pairing back with {} · {pin} is paused. {guidance}",
                        offer.peer
                    )
                } else if offer.answer.is_some() {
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

    pub fn held_offer(&self) -> Option<&shaman_protocol::HeldOffer> {
        self.offers
            .held
            .iter()
            .find(|offer| offer.fingerprint == self.fingerprint)
    }
    pub fn pending_outbound(&self) -> Option<PendingOffer> {
        self.held_offer().map(PendingOffer::held)
    }

    pub fn pending_inbound(&self) -> Option<PendingOffer> {
        self.made_offer().map(PendingOffer::made)
    }
    pub fn made_offer(&self) -> Option<&shaman_protocol::MadeOffer> {
        // Made offers identify an existing remote by its local name.
        self.offers
            .made
            .iter()
            .find(|offer| self.remotes.iter().any(|r| r.name == offer.remote))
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

/// What a removal is of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemovalTarget {
    /// The Peer of this id.
    One(String, Option<shaman_protocol::SessionTimestamp>),
    Remote(RemoteTarget),
    Invite(u64),
    Every(Box<shaman_protocol::InboundReview>),
}

impl RemovalTarget {
    pub fn ask<R>(&self, request_id: R) -> PeerAsk<R> {
        match self {
            Self::Remote(target) => PeerAsk::RemoveRemote {
                request_id,
                target: target.clone(),
            },
            Self::Invite(serial) => PeerAsk::EndInvite {
                request_id,
                serial: *serial,
            },
            Self::One(peer_id, paired_at) => PeerAsk::Remove {
                paired_at: *paired_at,
                request_id,
                peer_id: peer_id.clone(),
            },
            Self::Every(review) => PeerAsk::RemoveEvery {
                request_id,
                review: review.clone(),
            },
        }
    }

    pub fn words(&self, peers: &[Peer]) -> Option<RemovalWords> {
        match self {
            Self::Remote(target) => Some(target.words()),
            Self::Invite(_) => Some(RemovalWords::invite()),
            Self::One(id, _) => peers
                .iter()
                .find(|peer| peer.id == *id)
                .map(RemovalWords::of),
            Self::Every(review) => RemovalWords::every(review.peers.len()),
        }
    }
}

impl crate::client::ClientModel {
    pub fn inbound_review(&self) -> Box<shaman_protocol::InboundReview> {
        let access = self.access_reading();
        Box::new(shaman_protocol::InboundReview::capture(
            self.peers(),
            &access.offers,
            &access.invite,
        ))
    }

    pub fn removal_current(&self, target: &RemovalTarget) -> bool {
        let reading = self.access_reading();
        reading.ready
            && match target {
                RemovalTarget::Remote(target) => self
                    .remotes()
                    .listed()
                    .iter()
                    .any(|r| r.name == target.name && r.fingerprint == target.fingerprint),
                RemovalTarget::Invite(serial) => {
                    reading.invite.serial == *serial && reading.invite.is_standing()
                }
                RemovalTarget::One(id, stamp) => self
                    .peers()
                    .iter()
                    .any(|p| p.id == *id && p.paired_at == *stamp),
                RemovalTarget::Every(review) => {
                    !review.is_empty() && **review == *self.inbound_review()
                }
            }
    }

    pub fn removal_effects(
        &self,
        target: &RemovalTarget,
        here: &str,
        words: &RemovalWords,
    ) -> String {
        let effects = match target {
            RemovalTarget::One(id, _) => self
                .machines()
                .into_iter()
                .find(|m| m.peer.is_some_and(|p| p.id == *id))
                .map(|m| m.removal_effects(here))
                .unwrap_or_default(),
            RemovalTarget::Remote(target) => target.effects(
                here,
                self.peers()
                    .iter()
                    .find(|p| p.fingerprint == target.fingerprint),
                self.access_reading()
                    .offers
                    .made
                    .iter()
                    .any(|offer| offer.remote == target.name),
                self.wsl().distro_for_remote(&target.name),
            ),
            RemovalTarget::Invite(_) => String::new(),
            RemovalTarget::Every(review) => {
                let mut lines = vec![MachineAccess::remove_all_effects(here)];
                for peer in &review.peers {
                    lines.push(format!(
                        "{} · {} loses access and its delegated work is deleted.",
                        peer.name,
                        short_fingerprint(&peer.id)
                    ));
                }
                for work in &review.offers.work {
                    lines.push(format!(
                        "Delete {} ({}) and its tree for {}.",
                        work.name,
                        work.session,
                        short_fingerprint(&work.owner)
                    ));
                }
                if review.invite.is_some() {
                    lines.push("The standing invite ends.".into());
                }
                for invite in &review.bound {
                    lines.push(format!(
                        "Invite bound to {} ends.",
                        short_fingerprint(&invite.fingerprint)
                    ));
                }
                for o in &review.offers.held {
                    lines.push(format!("Offer from {} ends.", o.peer));
                }
                for o in &review.offers.made {
                    lines.push(format!(
                        "Offer to {} is withdrawn even if accepted offline.",
                        o.remote
                    ));
                }
                lines.push("Serving settings stay unchanged.".into());
                lines.join(" ")
            }
        };
        if effects.is_empty() {
            words.effects.to_owned()
        } else {
            format!("{effects} {}", words.effects)
        }
    }
}

/// The id pins immutable terms. A name edit never authorises new terms.
pub fn accept_or_rename_offer(
    offer: &shaman_protocol::HeldOffer,
    input: &str,
    sharing: bool,
    known: &[String],
) -> Result<shaman_protocol::AnswerOfferRequest, String> {
    use shaman_protocol::AnswerOfferRequest as Answer;
    use shaman_protocol::RemoteNameError;
    shaman_protocol::validate_remote_name(input).map_err(|error| match error {
        RemoteNameError::Blank => "Remote name cannot be empty",
        RemoteNameError::OuterWhitespace => "Remove spaces at the start or end.",
        RemoteNameError::Reserved => "Everywhere is reserved. Choose another name.",
    })?;
    let name = input.to_owned();
    if known.contains(&name) {
        return Err(format!("A remote named `{name}` already exists"));
    }
    match &offer.answer {
        None => Ok(Answer::Accept {
            name,
            network_sharing: offer.supports_network_sharing_review.then_some(sharing),
        }),
        Some(answer) if !offer.is_name_locked() => Ok(Answer::Rename {
            expected: answer.name.clone(),
            name,
        }),
        _ => Err("This name is locked.".into()),
    }
}
pub fn ending_offer(peer: &str) -> String {
    format!(
        "{peer} keeps its access to this machine. To connect to {peer} later, you’ll need a new invite."
    )
}
pub fn check_pairing(
    offer: &shaman_protocol::HeldOffer,
) -> Option<shaman_protocol::AnswerOfferRequest> {
    offer
        .answer
        .as_ref()?
        .held_up
        .as_ref()?
        .uncertain()
        .then_some(shaman_protocol::AnswerOfferRequest::Check)
}

pub const WITHDRAWN: &str =
    "Offer withdrawn. The other machine may learn later. Completed access stays until removed.";
pub fn withdraw_effects(remote: &str) -> String {
    format!(
        "This machine keeps access to {}. The other machine may learn later. Completed access stays until removed. Offering access again needs a new invite.",
        said_name(remote)
    )
}

use shaman_protocol::{HeldOffer, MadeOffer, OfferHeldUp, RedemptionFailure, SessionTimestamp};
use shaman_text::shown_text::shown;
/// `name` as a machine's name is said here.
pub fn said_name(name: &str) -> String {
    let name = shown(name, 40);
    if name.is_empty() {
        "that machine".to_owned()
    } else {
        name
    }
}

/// Why a redemption failed, in this machine's own words: `peer` is the one name
/// in them that came from elsewhere, and that as can be shown.
fn failure_said(why: RedemptionFailure, peer: &str) -> Option<String> {
    Some(match why {
        RedemptionFailure::NotReached => format!("no way {peer} offers answered"),
        RedemptionFailure::RelayLoginNeeded => {
            format!(
                "{peer} offers only a relay this machine is not logged in at; open Relays in Settings or /relay"
            )
        }
        RedemptionFailure::RelayAccountsDiffer => {
            format!("a relay {peer} offers holds the two machines under different accounts")
        }
        RedemptionFailure::RelayFull => {
            format!("a relay {peer} offers carries no more for this account just now")
        }
        RedemptionFailure::WrongKey => return None,
        RedemptionFailure::NameTaken => {
            "a remote goes by that name now; choose Change name or press Enter to give it another"
                .to_owned()
        }
        RedemptionFailure::Malformed => format!("{peer} sent nothing this machine could read"),
        RedemptionFailure::TooManyWays => {
            format!("{peer} offered more ways than this machine tries")
        }
        RedemptionFailure::TimedOut | RedemptionFailure::OutcomeUnknown => return None,
        RedemptionFailure::Refused => format!("{peer} refused it"),
    })
}

/// What is said of an offer this Server holds, its row selected.
pub fn held_detail(offer: &HeldOffer) -> Vec<String> {
    let peer = said_name(&offer.peer);
    let Some(answer) = &offer.answer else {
        return vec![format!(
            "Accepting lets this machine reach {peer} as a remote. It gives {peer} nothing here \
             it does not already have"
        )];
    };
    if answer.redeeming {
        return vec![format!(
            "Pairing as {}. The name is locked.",
            said_name(&answer.name)
        )];
    }
    let paused = || {
        let reason = answer
            .pause_reason()
            .expect("paused offer has recovery guidance");
        vec![format!(
            "Paused. {reason} Cancel acceptance to end this offer. Original access stays."
        )]
    };
    let waiting = format!(
        "Accepted as {}. Waiting on {peer}: it pairs once someone on that machine opens remote management or /connect \
         or looks at this one",
        said_name(&answer.name)
    );
    let Some(why) = &answer.held_up else {
        return vec![waiting];
    };
    let detail = match why {
        OfferHeldUp::TermsChanged
        | OfferHeldUp::CapabilitiesChanged
        | OfferHeldUp::CeilingChanged
        | OfferHeldUp::BothTermsChanged => return paused(),
        OfferHeldUp::ServingOff => format!("{peer} is not serving, so it has no way to offer yet"),
        OfferHeldUp::NoWay => format!("{peer} serves, and has no way to offer yet"),
        OfferHeldUp::RedemptionFailed { why } => {
            let Some(message) = failure_said(*why, &peer) else {
                return paused();
            };
            format!("The last try failed, and is tried again by itself: {message}")
        }
        OfferHeldUp::NotRedeemed => "The last try failed; it is tried again by itself".to_owned(),
        OfferHeldUp::CannotAssemble { reason } => {
            format!("Could not assemble an invite for this offer: {reason}")
        }
    };
    vec![waiting, detail]
}

/// What is said of an offer this Server made, the Remote's row selected.
pub fn made_detail(offer: &MadeOffer, now: SessionTimestamp) -> Vec<String> {
    let remote = said_name(&offer.remote);
    let made = offer_age(offer.made_at, now);
    if offer.withdrawn {
        return vec![format!(
            "Offer withdrawn, so nothing is issued for it. {remote} hears when this machine next \
             connects there. Offered {made}. Completed access stays until removed."
        )];
    }
    let standing =
        format!("Offered {made} to let {remote} reach this machine; it stands until answered");
    let held_up = offer.held_up.as_ref().map(|why| match why {
        OfferHeldUp::TermsChanged | OfferHeldUp::CapabilitiesChanged | OfferHeldUp::CeilingChanged | OfferHeldUp::BothTermsChanged => why.pause_reason().unwrap().to_owned(),
        OfferHeldUp::ServingOff => format!(
            "{remote} accepted. This machine is not serving, so nothing is issued; open Remote access in Settings or issue an \
             invite from /serve. Pairing resumes when serving starts"
        ),
        OfferHeldUp::NoWay => format!(
            "{remote} accepted. This machine has no way to offer, so nothing is issued; once \
             you configure a listener or relay in Remote access or /serve, it pairs by itself"
        ),
        OfferHeldUp::RedemptionFailed { .. } | OfferHeldUp::NotRedeemed => {
            format!("{remote} accepted, and could not redeem what this machine offered; it is tried again by itself")
        }
        OfferHeldUp::CannotAssemble { reason } => {
            format!("{remote} accepted, and this machine could not assemble an invite: {reason}. Check addresses and relays in Remote access or /serve")
        }
    });
    std::iter::once(standing).chain(held_up).collect()
}

pub fn decline_offer(offer: &shaman_protocol::HeldOffer) -> shaman_protocol::AnswerOfferRequest {
    use shaman_protocol::AnswerOfferRequest as Answer;
    match &offer.answer {
        Some(answer) => Answer::Cancel {
            expected: answer.name.clone(),
        },
        None => Answer::Decline,
    }
}
pub fn pending_notice(offer: &shaman_protocol::HeldOffer, id: uuid::Uuid) -> bool {
    offer.id == id && offer.answer.is_none()
}

/// Local to one attachment. A claim update can clear the notice flag before
/// its reply arrives. Only an answer or removal invalidates an in-flight claim.
#[derive(Clone, Debug, Default)]
pub struct OfferNotices {
    pending: Vec<uuid::Uuid>,
    claiming: std::collections::HashSet<uuid::Uuid>,
    heard: std::collections::HashSet<uuid::Uuid>,
}
impl OfferNotices {
    pub fn observe(&mut self, held: &[shaman_protocol::HeldOffer]) {
        let standing = |id: &uuid::Uuid| held.iter().any(|o| pending_notice(o, *id));
        self.claiming.retain(standing);
        self.heard.retain(standing);
        self.pending
            .retain(|id| held.iter().any(|o| o.notice && pending_notice(o, *id)));
        for o in held {
            if o.notice && o.answer.is_none() && self.heard.insert(o.id) {
                self.pending.push(o.id);
            }
        }
    }
    pub fn next_claim(&self) -> Option<uuid::Uuid> {
        self.pending.first().copied()
    }
    pub fn take_claims(&mut self) -> Vec<uuid::Uuid> {
        let ids = std::mem::take(&mut self.pending);
        self.claiming.extend(ids.iter().copied());
        ids
    }
    pub fn claimed<'a>(
        &mut self,
        id: uuid::Uuid,
        won: bool,
        held: &'a [shaman_protocol::HeldOffer],
    ) -> Option<&'a shaman_protocol::HeldOffer> {
        if !self.claiming.remove(&id) || !won {
            return None;
        }
        held.iter().find(|o| pending_notice(o, id))
    }
}
/// How long ago `at` was, as long as an offer has stood.
pub fn offer_age(
    at: shaman_protocol::SessionTimestamp,
    now: shaman_protocol::SessionTimestamp,
) -> String {
    let seconds = now.0.saturating_sub(at.0) / 1_000;
    match seconds {
        0..=59 => "just now".to_owned(),
        60..=3_599 => format!("{}m ago", seconds / 60),
        3_600..=86_399 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}
