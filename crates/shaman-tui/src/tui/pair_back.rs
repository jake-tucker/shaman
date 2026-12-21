//! What a reader meets of an offer to pair back, on either side of it
//! (ADR-0066): on Configure Remote, the option and how it stands, with what
//! would put it right in the manner of `/serve`'s rows; and in `/connect`, the
//! offers as rows beside the Remotes, one being accepted, and how each stands.
//!
//! The Connect overlay holds these as it holds [`super::found_machines`], and
//! says when each is shown. A Peer's name is another machine's word, so it
//! reaches a reader as what can be shown; why a redemption failed is from a
//! closed set, in this machine's own words.

use std::cell::Cell;

use crate::{
    protocol::{HeldOffer, ListenerState, MadeOffer, PairBackOffers, Remote, SessionTimestamp},
    relay_said::RelayWithheld,
    shown_text::short_fingerprint,
};

use super::{
    relay_overlay::{ListNote, RelayOutcome},
    serve_overlay::{NO_RELAY, NO_WAY, NO_WAY_UNTIL_LISTENING, ServeWays, WayAction},
};

/// What a reader can do where this machine cannot be offered yet. Each opens
/// the machine a little, so each stays a choice made on its own, and said first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum OfferFix {
    /// Serving is off: turns it on.
    TurnServingOn,
    /// A Relay is held that could be offered, once this is done at it.
    AtRelay { address: String, action: WayAction },
}

impl OfferFix {
    /// What the keys say it does.
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::TurnServingOn => "turn serving on",
            Self::AtRelay { action, .. } => action.label(),
        }
    }

    /// What must be said on its row before its key is taken.
    pub(super) fn statement(&self) -> Option<&'static str> {
        match self {
            Self::TurnServingOn => Some(SERVING_OPENS),
            Self::AtRelay {
                action: WayAction::ServeThrough,
                ..
            } => Some(crate::relay_said::REACHABLE),
            Self::AtRelay { .. } => None,
        }
    }
}

/// What turning Serving on opens, said before its key is taken.
const SERVING_OPENS: &str = "Turning serving on has this machine accept the servers paired with it";

/// What is said where the listener listens on a loopback address, which other
/// machines cannot reach, and nothing else could be offered.
const LOOPBACK_ONLY: &str = "This machine has no way to offer: its serving listener is bound to \
                             loopback, which other machines cannot reach, and it serves through \
                             no relay";

/// What the option's row says of it withheld, where that fits the row.
const NOT_SERVING: &str = "not serving";
const NO_WAY_TO_OFFER: &str = "no way to offer";

/// What the option says with the keys on it where the frame has no room for what
/// its key opens, which the key then does not act on.
pub(super) const TOO_SMALL: &str =
    "This terminal is too small to show what that opens; enlarge it to do it";

/// How the option to pair back stands on Configure Remote.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PairBackOption {
    Hidden,
    Offerable,
    /// It cannot be chosen: in a word on its row, in full with the keys on it,
    /// and what would put that right, if anything.
    Withheld {
        can_add: bool,
        brief: &'static str,
        why: String,
        fix: Option<OfferFix>,
    },
}

impl PairBackOption {
    pub(super) fn of(
        status: shaman_client_model::invite::ReverseAccess,
        ways: ServeWays<'_>,
    ) -> Self {
        use shaman_client_model::invite::ReverseAccess;
        if status == ReverseAccess::Existing {
            return Self::Hidden;
        }
        if status == ReverseAccess::ServingOff {
            return Self::Withheld {
                can_add: true,
                brief: NOT_SERVING,
                why: "This machine is not serving, so it has no way to offer".to_owned(),
                fix: Some(OfferFix::TurnServingOn),
            };
        }
        if status == ReverseAccess::Overflow {
            return Self::Withheld {
                can_add: false,
                brief: NO_WAY_TO_OFFER,
                why: "Too many direct addresses to deliver the offer. You can still pair one way."
                    .into(),
                fix: None,
            };
        }
        if status == ReverseAccess::Available {
            return Self::Offerable;
        }
        let held = ways.relays.held_relays();
        // The first Relay something can be done at to have it offered.
        let at_a_relay = held.iter().find_map(|relay| {
            let withheld = RelayWithheld::of(relay)?;
            let login_under_way = ways.relays.under_way(&relay.address).is_some();
            let action = WayAction::of(Some(withheld), login_under_way)?;
            Some((relay.address.clone(), withheld, action))
        });
        match at_a_relay {
            Some((address, withheld, action)) => Self::Withheld {
                can_add: true,
                brief: NO_WAY_TO_OFFER,
                why: format!(
                    "This machine has no way to offer: {address} is {}",
                    withheld.brief()
                ),
                fix: Some(OfferFix::AtRelay { address, action }),
            },
            None => Self::Withheld {
                can_add: true,
                brief: NO_WAY_TO_OFFER,
                why: match (ways.listener, held.is_empty()) {
                    (ListenerState::Open { .. }, _) => LOOPBACK_ONLY.to_owned(),
                    (ListenerState::Failed { .. }, _) => NO_WAY_UNTIL_LISTENING.to_owned(),
                    (_, true) => format!("{NO_WAY}. {NO_RELAY}"),
                    (_, false) => NO_WAY.to_owned(),
                },
                fix: None,
            },
        }
    }
}

/// The offers to pair back as the Connect overlay holds them, whatever it shows
/// just now, and what the last frame said of the option.
#[derive(Clone, Debug, Default)]
pub(super) struct OfferBook {
    offers: PairBackOffers,
    statement_drawn: Cell<bool>,
}

impl OfferBook {
    pub(super) fn take(&mut self, offers: PairBackOffers) {
        self.offers = offers;
    }

    /// Gives up what was last said of them, as the Server is connected to again.
    pub(super) fn forget(&mut self) {
        self.offers = PairBackOffers::default();
    }

    pub(super) fn held(&self, id: uuid::Uuid) -> Option<&HeldOffer> {
        self.offers.held.iter().find(|offer| offer.id == id)
    }

    /// The offer the Remote `name` was made, where one stands.
    pub(super) fn made_to(&self, name: &str) -> Option<&MadeOffer> {
        self.offers.made.iter().find(|offer| offer.remote == name)
    }

    /// The rows the picker walks, among `remotes`.
    pub(super) fn rows<'a>(&'a self, remotes: &'a [Remote]) -> PickerRows<'a> {
        PickerRows {
            remotes,
            offers: &self.offers.held,
        }
    }

    /// Gives up what the last frame drew, as a frame begins.
    pub(super) fn forget_frame(&self) {
        self.statement_drawn.set(false);
    }

    /// Notes that this frame drew all the option must say before its key acts.
    pub(super) fn drew_statement(&self) {
        self.statement_drawn.set(true);
    }

    /// Whether the last frame drew all the option must say before its key acts.
    pub(super) fn statement_drawn(&self) -> bool {
        self.statement_drawn.get()
    }
}

/// The Connect picker's rows: this machine, each Remote, and each offer held.
#[derive(Clone, Copy, Debug)]
pub(super) struct PickerRows<'a> {
    remotes: &'a [Remote],
    offers: &'a [HeldOffer],
}

/// One of the picker's rows.
#[derive(Clone, Copy, Debug)]
pub(super) enum PickerRow<'a> {
    Local,
    Remote(&'a Remote),
    Offer(&'a HeldOffer),
}

impl<'a> PickerRows<'a> {
    /// The index of the last row: there is always this machine's.
    pub(super) fn last(&self) -> usize {
        self.remotes.len() + self.offers.len()
    }

    pub(super) fn at(&self, index: usize) -> Option<PickerRow<'a>> {
        let Some(index) = index.checked_sub(1) else {
            return Some(PickerRow::Local);
        };
        match self.remotes.get(index) {
            Some(remote) => Some(PickerRow::Remote(remote)),
            None => self
                .offers
                .get(index - self.remotes.len())
                .map(PickerRow::Offer),
        }
    }

    /// The offers among them, each with its index.
    pub(super) fn offers(&self) -> impl Iterator<Item = (usize, &'a HeldOffer)> {
        let first = self.remotes.len() + 1;
        self.offers
            .iter()
            .enumerate()
            .map(move |(index, offer)| (first + index, offer))
    }
}

/// The option as chosen on a draft of a Remote.
#[derive(Clone, Debug, Default)]
pub(super) struct PairBackChoice {
    pub(super) offer: shaman_client_model::invite::OfferChoice,
    /// Whether that machine reaches this one already, by its key.
    reaches_here: bool,
    /// What was last handed back of what was done for it.
    notes: Vec<ListNote>,
}

impl PairBackChoice {
    /// Off by default, since a Pairing lets the other machine run commands here.
    pub(super) fn off_for(reaches_here: bool) -> Self {
        Self {
            reaches_here,
            ..Self::default()
        }
    }

    pub(super) fn chosen(&self) -> bool {
        self.offer.selected()
    }

    pub(super) fn reaches_here(&self) -> bool {
        self.reaches_here
    }

    pub(super) fn notes(&self) -> &[ListNote] {
        &self.notes
    }

    /// Chooses or leaves it: it can be left however it stands, and `offerable`
    /// bounds choosing it.
    pub(super) fn toggle(&mut self, offerable: bool) {
        self.offer.toggle(offerable);
    }

    /// Takes what the Relay list did for it, to say so.
    pub(super) fn take_relay_outcome(&mut self, outcome: RelayOutcome) {
        self.notes = outcome.notes;
    }

    /// Says a change it asked for was refused.
    pub(super) fn refused(&mut self, error: &str) {
        self.notes = vec![ListNote {
            text: error.to_owned(),
            failed: true,
        }];
    }

    /// Puts down what was handed back, answering whether there was anything.
    pub(super) fn put_down_notes(&mut self) -> bool {
        !std::mem::take(&mut self.notes).is_empty()
    }
}

/// An offer the Server holds being accepted, its Remote being named and its
/// reverse network-sharing choice reviewed (#1274, #1292).
#[derive(Clone, Debug)]
pub(super) struct Accepting {
    offer: HeldOffer,
    review: shaman_client_model::paired_peers::PairBackOfferReview,
    network_sharing: bool,
    name: String,
    error: Option<String>,
    /// Whether the Server has been asked, and has yet to answer.
    asked: bool,
    /// Where in the picker to go back to.
    selected: usize,
}

impl Accepting {
    /// Begins on `offer`, its row at `selected`, under the name it stands
    /// accepted by or is offered under, for the reader to change.
    pub(super) fn of(offer: HeldOffer, selected: usize) -> Self {
        let review = shaman_client_model::paired_peers::PairBackOfferReview::of(&offer);
        let network_sharing = offer
            .answer
            .as_ref()
            .and_then(|answer| answer.network_sharing)
            .unwrap_or(review.initial_local_share);
        let name = offer
            .answer
            .as_ref()
            .map_or_else(|| offer.offered_name.clone(), |answer| answer.name.clone());
        Self {
            offer,
            review,
            network_sharing,
            name,
            error: None,
            asked: false,
            selected,
        }
    }

    pub(super) fn offer(&self) -> &HeldOffer {
        &self.offer
    }

    pub(super) fn review(&self) -> &shaman_client_model::paired_peers::PairBackOfferReview {
        &self.review
    }

    pub(super) fn network_sharing(&self) -> bool {
        self.network_sharing
    }

    pub(super) fn toggle_network_sharing(&mut self) -> bool {
        if self.offer.answer.is_some() || !self.review.supports_review || self.asked {
            return false;
        }
        self.network_sharing = !self.network_sharing;
        true
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn asked(&self) -> bool {
        self.asked
    }

    pub(super) fn selected(&self) -> usize {
        self.selected
    }

    pub(super) fn insert(&mut self, text: &str) {
        self.name
            .extend(text.chars().filter(|character| !character.is_control()));
        self.error = None;
    }

    pub(super) fn delete_backward(&mut self) {
        self.name.pop();
        self.error = None;
    }

    /// Asks for it to be accepted under the name typed, where that can name a
    /// Remote among those `known`, carrying this machine's reviewed reverse
    /// sharing choice (`None` for legacy offers, which stay private).
    pub(super) fn ask(
        &mut self,
        known: &[String],
    ) -> Option<(uuid::Uuid, crate::protocol::AnswerOfferRequest)> {
        if self.asked {
            return None;
        }
        match shaman_client_model::access::accept_or_rename_offer(
            &self.offer,
            &self.name,
            self.network_sharing,
            known,
        ) {
            Ok(answer) => {
                self.asked = true;
                Some((self.offer.id, answer))
            }
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    /// Takes that the Server refused it for `error`, with the name to change.
    pub(super) fn refused(&mut self, error: String) {
        self.asked = false;
        self.error = Some(error);
    }
}

use shaman_client_model::access::offer_age as since;
pub(super) use shaman_client_model::access::said_name;
/// The row of an offer this Server holds: which machine it is, told apart from
/// any other using its name, and how long it has stood.
pub(super) fn held_row(offer: &HeldOffer, now: SessionTimestamp) -> String {
    format!(
        "{} ({}) offers to be reached · {}",
        said_name(&offer.peer),
        short_fingerprint(&offer.fingerprint),
        since(offer.made_at, now),
    )
}
