//! An offer to pair back, as a Server tells its own Clients of those it holds
//! and those it made, and what they ask of it (ADR-0066). None of it carries a
//! token, and none of it reaches a Peer: what a Peer hears of its own offer is
//! said over the Pairing, and is the Serving side's alone to say.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{SessionTimestamp, StatedGrant};

/// The event a Server pushes its offers on: as a Client connects where any stand,
/// as how a short code stands is, so a Client takes hearing nothing to mean none
/// do; and again whenever they change.
pub const PAIR_BACK_EVENT: &str = "pair_back";

/// Every offer to pair back a Server has to do with: those its Peers made it,
/// for its user to answer, and those it made its Remotes.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PairBackOffers {
    /// Delegated trees at risk when ending inbound access, local events only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work: Vec<InboundWork>,
    pub held: Vec<HeldOffer>,
    pub made: Vec<MadeOffer>,
}

/// An offer a Peer made this Server, at the end of the ceremony that formed
/// their Pairing: to let it reach that Peer as well.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HeldOffer {
    pub id: Uuid,
    /// The name the Peer is known by, which it chose and which can be shown.
    pub peer: String,
    /// The fingerprint of the Peer's key, which tells it apart from any other
    /// using its name.
    pub fingerprint: String,
    /// When this Server took it, by its own clock.
    pub made_at: SessionTimestamp,
    /// The name the Remote is offered under: free among this Server's Remotes
    /// and fit to be one, its reader's to change.
    pub offered_name: String,
    /// Whether a Client is asked to claim its Notice.
    pub notice: bool,
    /// What its reader answered, and how that stands.
    pub answer: Option<OfferAcceptance>,
    /// Whether the offering peer proposed `network:read` in the reverse
    /// pairing (`None` for legacy/unreviewed offers, which start private;
    /// #1274, #1292).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_network_read: Option<bool>,
    /// The offering peer's chosen sharing preference for the reverse pairing
    /// (`None` for legacy/unreviewed offers, which start private; #1274, #1292).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_network_sharing: Option<bool>,
    /// Whether this offer was created by a build supporting reviewed reverse
    /// network sharing choices (`false` for legacy offers).
    #[serde(default)]
    pub supports_network_sharing_review: bool,
}

/// An accepted offer, waiting on the machine that made it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OfferAcceptance {
    pub redeeming: bool,
    /// The name the reader gave the Remote.
    pub name: String,
    /// Why the Pairing has not formed since, where that is known.
    pub held_up: Option<OfferHeldUp>,
    /// The accepting user's reviewed local sharing preference for the reverse
    /// pairing (`None` for legacy/unreviewed acceptance, which stays private).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<bool>,
}

/// An offer this Server made a Remote, which stands until the Remote's user
/// answers it or this Server's withdraws it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MadeOffer {
    pub id: Uuid,
    /// The Remote it was made to, by this Server's name for it.
    pub remote: String,
    pub made_at: SessionTimestamp,
    /// Whether this Server's user withdrew it, the Remote yet to hear of that.
    pub withdrawn: bool,
    /// Why an acceptance has not formed the Pairing, where that is known.
    pub held_up: Option<OfferHeldUp>,
    /// The reverse grant chosen when this offer was made (`None` for legacy
    /// offers, which default to `Operate.unreviewed_grant()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<StatedGrant>,
    /// This server's chosen sharing preference for the reverse pairing (`None`
    /// for legacy offers, which stay private).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_sharing: Option<bool>,
}

/// Why an accepted offer has not come to be a Pairing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OfferHeldUp {
    /// The prepared reverse permissions differed from the saved approval.
    TermsChanged,
    CapabilitiesChanged,
    CeilingChanged,
    BothTermsChanged,
    /// The machine that made it is not Serving, so it offers nothing.
    ServingOff,
    /// The machine that made it Serves, and has no way to offer.
    NoWay,
    /// The accepting machine could not redeem what it was given. A closed set,
    /// so nothing the other machine chose reaches a reader here.
    RedemptionFailed {
        why: RedemptionFailure,
    },
    /// The machine accepting it did not redeem what this one gave it.
    NotRedeemed,
    /// This machine could not assemble an invite for the offer (for example,
    /// its direct addresses, configured hostnames, or relays exceed the invite
    /// limits).
    CannotAssemble {
        reason: String,
    },
}

/// Why an Invite sent for an offer could not be redeemed, in terms the Server
/// redeeming it judged for itself.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RedemptionFailure {
    /// No way it offers answered.
    NotReached,
    /// It offers only Relays this Server holds no Login at that stands.
    RelayLoginNeeded,
    /// A Relay it offers holds the two Servers under different Accounts.
    RelayAccountsDiffer,
    /// A Relay it offers carries no more for the Account.
    RelayFull,
    /// It proved, or its Invite named, another key than the one held for it.
    WrongKey,
    /// The name its reader gave the Remote cannot be used now.
    NameTaken,
    /// What it sent is no Invite this Server can read.
    Malformed,
    /// Its Invite offers more ways than this Server dials for one.
    TooManyWays,
    /// It did not finish pairing in time.
    TimedOut,
    /// Pairing confirmation may have reached the peer, and its answer was lost,
    /// so a fresh invite is needed to pair.
    OutcomeUnknown,
    /// It refused, for whatever it said.
    Refused,
}

/// A reader's answer to an offer their Server holds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AnswerOfferRequest {
    /// Let the machine that made it be reached, as a Remote named `name`.
    Accept {
        name: String,
        /// The accepting user's reviewed local sharing choice for the reverse
        /// pairing (`None` for unreviewed/legacy acceptance, which stays
        /// private; #1274, #1292).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network_sharing: Option<bool>,
    },
    Check,
    Decline,
    Rename {
        expected: String,
        name: String,
    },
    Cancel {
        expected: String,
    },
}

/// Claims of the Server the Notice of an offer, for the Client run `claimant`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OfferNoticeClaim {
    pub claimant: Uuid,
}

/// Whether the claim gave that Client the Notice, to raise.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OfferNoticeClaimed {
    pub claimed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InboundWork {
    pub owner: String,
    pub session: super::SessionId,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReviewedPeer {
    pub id: String,
    pub paired_at: Option<SessionTimestamp>,
    pub name: String,
}

/// Local-only confirmation. Connection activity is deliberately excluded.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct InboundReview {
    pub peers: Vec<ReviewedPeer>,
    pub offers: PairBackOffers,
    pub invite: Option<u64>,
    pub bound: Vec<super::BoundInvite>,
}
impl InboundReview {
    pub fn capture(
        peers: &[super::Peer],
        offers: &PairBackOffers,
        standing: &super::InviteStanding,
    ) -> Self {
        let mut peers = peers
            .iter()
            .map(|p| ReviewedPeer {
                id: p.id.clone(),
                paired_at: p.paired_at,
                name: p.name.clone(),
            })
            .collect::<Vec<_>>();
        peers.sort_by(|a, b| a.id.cmp(&b.id));
        let mut offers = offers.clone();
        offers.made.retain(|o| !o.withdrawn);
        Self {
            peers,
            offers,
            invite: standing.is_standing().then_some(standing.serial),
            bound: standing.bound.clone(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
            && self.offers.made.is_empty()
            && self.invite.is_none()
            && self.bound.is_empty()
    }
}

impl HeldOffer {
    pub fn is_name_locked(&self) -> bool {
        self.is_paused() || self.answer.as_ref().is_some_and(|a| a.redeeming)
    }

    /// Delivery diagnostics may change while a client edits a name.
    pub fn same_review(&self, other: &Self) -> bool {
        self.id == other.id
            && self.fingerprint == other.fingerprint
            && self.answer.as_ref().map(|a| (&a.name, a.redeeming))
                == other.answer.as_ref().map(|a| (&a.name, a.redeeming))
            && self.is_paused() == other.is_paused()
    }

    pub fn is_paused(&self) -> bool {
        self.answer
            .as_ref()
            .and_then(OfferAcceptance::pause_reason)
            .is_some()
    }
}

impl OfferAcceptance {
    pub fn pause_reason(&self) -> Option<&'static str> {
        self.held_up.as_ref()?.pause_reason()
    }
}

impl OfferHeldUp {
    pub fn uncertain(&self) -> bool {
        matches!(
            self,
            Self::RedemptionFailed {
                why: RedemptionFailure::OutcomeUnknown | RedemptionFailure::TimedOut
            }
        )
    }

    pub fn changed_terms(expected: &crate::StatedGrant, actual: &crate::StatedGrant) -> Self {
        match (
            expected.capabilities != actual.capabilities,
            expected.posture_ceiling != actual.posture_ceiling,
        ) {
            (true, true) => Self::BothTermsChanged,
            (true, false) => Self::CapabilitiesChanged,
            (false, true) => Self::CeilingChanged,
            _ => Self::TermsChanged,
        }
    }

    pub fn pause_reason(&self) -> Option<&'static str> {
        match self {
            Self::RedemptionFailed {
                why: RedemptionFailure::WrongKey,
            } => Some("The identity did not match. Review a fresh ordinary invite."),
            Self::TermsChanged => Some(
                "Permissions or ceiling changed. Use a fresh ordinary invite and review access.",
            ),
            Self::CapabilitiesChanged => Some(
                "The permissions changed. The posture ceiling stayed the same. Review a fresh ordinary invite.",
            ),
            Self::CeilingChanged => Some(
                "The posture ceiling changed. The permissions stayed the same. Review a fresh ordinary invite.",
            ),
            Self::BothTermsChanged => Some(
                "The permissions and posture ceiling both changed. Review a fresh ordinary invite.",
            ),
            _ if self.uncertain() => Some(
                "Check pairing first. The other machine may already have granted access. If unresolved, review a fresh ordinary invite.",
            ),
            _ => None,
        }
    }
}

/// Fixed reverse terms. Preset changes must never silently change a standing
/// offer, including the private grant of legacy issuers.
pub fn pair_back_terms(network_read: bool) -> crate::PeerGrant {
    use crate::PeerCapability::*;
    crate::PeerGrant::new(
        [
            SessionsRead,
            SessionsOperate,
            FilesystemRead,
            UsageRead,
            ForgeRead,
            ForgeWrite,
        ]
        .into_iter()
        .chain(network_read.then_some(NetworkRead)),
        crate::PostureCeiling::Routine,
    )
}

impl crate::StatedGrant {
    /// Evidence of a review must contain both fields exactly as saved.
    /// Never apply the compatibility defaults used for live peer readings.
    pub fn reviewed_grant(&self) -> Option<crate::PeerGrant> {
        let ceiling = self.posture_ceiling?;
        if ceiling == crate::PostureCeiling::Unknown {
            return None;
        }
        let capabilities = self.capabilities.as_deref()?;
        let grant = crate::PeerGrant::new(capabilities.iter().copied(), ceiling);
        (grant.capabilities() == capabilities).then_some(grant)
    }
}
