//! An offer to pair back: a record each side keeps on its Pairing's own record
//! until the Serving side's user answers, carrying no token, and a token bound
//! to that side's key issued only as it is about to be spent (ADR-0066, which
//! lists who holds what at each step and what a crash at each leaves).
//!
//! `A` is the Server whose user redeemed an Invite and chose to offer, holding
//! the offer on its [`StoredRemote`]; `B` is the Serving Server that Invite was
//! `A`'s to redeem, holding it on its [`StoredPeer`]. An offer is made by the
//! enrollment's commit and in no other way.
//!
//! - `A` follows how its offer stands over the stream `B` tells it its Relays on
//!   ([`PairBack::take_up_told_offer`], told by the redeemer's hooks), and
//!   settles it from there,
//!   once at a time for each key: saying it was withdrawn, or why it cannot be
//!   met, or issuing a token and sending the Invite.
//! - `B` takes those words over [`OFFER_PATH`], about the caller's own offer
//!   and no other ([`take_offer_word`]), and redeems only an Invite it asked
//!   for, naming the key it holds for the caller.
//!
//! `A` clears its record on `B`'s word alone, and `B` as the Remote stands or
//! its user says so, which is what forms a Pairing once however a connection
//! drops or either crashes.

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU16,
    sync::{Arc, Mutex as StdMutex, Weak},
};

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use http_body_util::Full;
use serde::{Deserialize, Serialize};
use shaman_identity::Fingerprint;
use shaman_pairing::{
    DirectAddressPolicy, DirectPorts, HostnamePortMode, HostnameSpec, MAX_DIRECT_ADDRESSES,
    MAX_DIRECT_HOSTNAMES, MAX_RELAYS, MAX_WSL_WAYS, StagedOffer, StagedOfferError,
    StagedOfferInput,
    invite_v2::{InviteToken, StagedInviteV2, WayLimitOverflow, parse_staged_invite_v2},
};
use tokio::sync::watch;
use uuid::Uuid;

#[cfg(test)]
use super::invite_text;
use super::{
    DirectAddressMonitor, DirectAddressSnapshot, DirectScanFailure, GivenRelays, IdentityKey,
    InviteLedger, InviteSharingPolicy, IssuedToken, MAX_PEER_NAME_CHARS, PEERS_FILE,
    PairingFailure, PeerRecords, ServingConnectionInfo, ServingController, ServingState,
    ServingStretch, StoredPeer, TokenState, Way, WslListenerState, failure_response,
    machine_hostname, new_token,
};
use crate::{
    pairing::{
        CannotOffer, OfferAnswer, OfferWord, PairingHttpClient, PairingProtocol, Redeemer,
        RedeemerHooks, StoredMadeOffer, StoredRemote, StrongClient, ToldOffer, WayAttempt,
        small_answer, validate_remote_name, write_private_json,
    },
    protocol::{
        AnswerOfferRequest, HeldOffer, InviteText, ListenerState, MadeOffer, OfferAcceptance,
        OfferHeldUp, PairBackOffers, RedeemInviteRequest, RedemptionFailure, Remote,
        SessionErrorCode, SessionTimestamp,
    },
    shown_text::{fingerprint_prefixes, short_fingerprint, shown},
};

/// Where a Peer speaks of its own offer to pair back.
pub(super) const OFFER_PATH: &str = "/v1/pairing/offer";

/// Phase 1 total pair-back way ceiling (`64` IPs + `16` hostnames + `16`
/// Relays + `1` WSL way = `97`, subject to per-category bounds and 32 KiB
/// encoded; Spec #1168, ADR-0119, #1172, #1177).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const STAGED_MOST_WAYS_DIALLED: usize =
    MAX_DIRECT_ADDRESSES + MAX_DIRECT_HOSTNAMES + MAX_RELAYS + MAX_WSL_WAYS;

/// Why building a Phase 1 pair-back offer failed locally without truncating or
/// changing Serving/listener/Relay enablement (#1172, #1177).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum StagedPairBackOfferError {
    CannotOffer(CannotOffer),
    Offer(StagedOfferError),
}

/// Why validating an incoming Phase 1 bound pair-back Invite failed undialled
/// (#1172, #1177).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum StagedOfferedInviteError {
    Malformed,
    WrongKey,
    TooManyWays(WayLimitOverflow),
}

impl StagedOfferedInviteError {
    pub(super) const fn as_offer_failure(&self) -> (OfferAnswer, RedemptionFailure) {
        match self {
            Self::Malformed => (OfferAnswer::NotFormed, RedemptionFailure::Malformed),
            Self::WrongKey => (OfferAnswer::WrongKey, RedemptionFailure::WrongKey),
            Self::TooManyWays(_) => (OfferAnswer::NotFormed, RedemptionFailure::TooManyWays),
        }
    }
}

/// Validates an incoming Phase 1 bound pair-back Invite on the receiving side:
/// enforces the 32 KiB ceiling, strict v2 framing (types `1..=15`, skipping
/// unknown records, rejecting unknown-only and per-origin duplicates),
/// per-category bounds (`64` IPs, `16` hostnames, `16` Relays, `1` WSL way),
/// and full 32-byte fingerprint binding to `expected_pin`.
pub(super) fn validate_staged_offered_invite(
    invite: &InviteText,
    expected_pin: Fingerprint,
) -> std::result::Result<StagedInviteV2, StagedOfferedInviteError> {
    let parsed = match parse_staged_invite_v2(invite) {
        Ok(parsed) => parsed,
        Err(err) => {
            return Err(match err.way_limit_exceeded() {
                Some(overflow) => StagedOfferedInviteError::TooManyWays(overflow),
                None => StagedOfferedInviteError::Malformed,
            });
        }
    };
    if parsed.serving_pin != expected_pin {
        return Err(StagedOfferedInviteError::WrongKey);
    }
    Ok(parsed)
}

/// Independently reviewed reverse network choices carried on a held pair-back
/// offer (ADR-0066: one optional value rather than separate flags that can
/// disagree; #1274, #1292).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ReviewedPairBackOffer {
    proposed_network_read: bool,
    peer_network_sharing: bool,
}

/// An offer as the Server it was made to holds it, on the Peer that made it.
/// Nothing in it came from that Peer but its id (and optional reviewed reverse
/// choices): a reader knows it by the name the Peer is known by.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredHeldOffer {
    id: Uuid,
    /// When this Server took it, by its own clock.
    made_at: SessionTimestamp,
    standing: Standing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approved: Option<crate::protocol::StatedGrant>,
    notice: Notice,
    /// Independently reviewed reverse network choices when offered by a
    /// supporting peer (`None` for legacy/unreviewed offers, which start
    /// private; ADR-0066, #1274, #1292).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed: Option<ReviewedPairBackOffer>,
}

/// How an offer held stands with its reader.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Standing {
    /// Its reader has yet to answer.
    Waiting,
    /// Accepted under the name its reader gave the Remote, waiting on the Peer.
    Accepted {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network_sharing: Option<bool>,
    },
    Paused {
        name: String,
        reason: OfferHeldUp,
    },
    /// That, with a redemption under way as this was last stored: one found so
    /// as the Server starts was caught midway by its stopping. Only what makes
    /// this may redeem, so one is under way at once for each offer.
    Redeeming {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network_sharing: Option<bool>,
    },
}

/// How an offer's Notice stands, stored so a Client opened later, or after the
/// Server restarts, raises it once and only once.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum Notice {
    /// No Client has been given it.
    Untold,
    /// The Client run given it, so it claiming that again, not having heard it
    /// was given it, is told it was.
    Given(Uuid),
    /// Its reader answered first, so nothing is left to say.
    Passed,
}

impl StoredHeldOffer {
    /// An offer as a commit makes it, under the id `A` gave it (legacy /
    /// unreviewed -> starts private).
    pub(super) fn taken(id: Uuid) -> Self {
        Self {
            id,
            made_at: SessionTimestamp::now(),
            standing: Standing::Waiting,
            approved: None,
            notice: Notice::Untold,
            reviewed: None,
        }
    }

    /// A reviewed offer carrying the offering peer's independently chosen
    /// reverse `network:read` and sharing preferences (#1274, #1292).
    pub(super) fn taken_reviewed(
        id: Uuid,
        proposed_network_read: bool,
        peer_network_sharing: bool,
    ) -> Self {
        Self {
            id,
            made_at: SessionTimestamp::now(),
            standing: Standing::Waiting,
            approved: None,
            notice: Notice::Untold,
            reviewed: Some(ReviewedPairBackOffer {
                proposed_network_read,
                peer_network_sharing,
            }),
        }
    }

    /// How this offer stands, as its Peer is told.
    fn told(&self) -> ToldOffer {
        ToldOffer {
            id: self.id,
            accepted: matches!(
                self.standing,
                Standing::Accepted { .. } | Standing::Redeeming { .. }
            ),
        }
    }
}

/// What is under way of a Server's offers, beside their records: all of it is
/// its memory's alone, so nothing a Peer says can spend its disk.
pub(super) struct PairBack {
    /// This, for what it spawns to hold.
    me: Weak<PairBack>,
    /// What it holds of the Serving side.
    offering: Offering,
    /// How long a token issued for an offer lives.
    invite_ttl: tokio::time::Duration,
    /// How soon a try that came to nothing is made again, on either side.
    retry_interval: tokio::time::Duration,
    /// The offers as this Server tells its Clients.
    offers: watch::Sender<PairBackOffers>,
    /// Moves on with each change to the offers held, for what is telling a
    /// Peer of its own.
    tellings: watch::Sender<u64>,
    /// What is under way of each offer, on either side, by its id.
    under_way: StdMutex<HashMap<Uuid, UnderWay>>,
    /// What settles each pin's offer here, and what it last heard.
    settling: StdMutex<HashMap<Fingerprint, Settling>>,
}

/// What the offer to pair back holds of the Serving side: its Invites, which
/// a token bound to a pin is issued among, its Peers, which hold the offers
/// made to it, its identity key, and how it is reached, which is what it
/// offers.
#[derive(Clone)]
pub(super) struct Offering {
    pub(super) invites: Arc<StdMutex<InviteLedger>>,
    pub(super) peers: PeerRecords,
    pub(super) identity: IdentityKey,
    pub(super) listening: watch::Sender<ListenerState>,
    pub(super) udp_listening: Arc<watch::Sender<super::UdpListenerState>>,
    pub(super) advertise_direct_quic: Arc<watch::Sender<bool>>,
    pub(super) direct_addresses: Arc<DirectAddressMonitor>,
    pub(super) direct_address_policy: DirectAddressPolicy,
    pub(super) configured_hostnames: Arc<watch::Sender<Vec<HostnameSpec>>>,
    pub(super) wsl_listening: watch::Sender<WslListenerState>,
    pub(super) wsl_peers: Arc<StdMutex<HashSet<Fingerprint>>>,
    pub(super) serving: watch::Sender<ServingStretch>,
    pub(super) offered_relays: Arc<watch::Sender<Vec<String>>>,
    pub(super) relays: GivenRelays,
    pub(super) protocol: PairingProtocol,
}

impl Offering {
    /// Whether `peer_pin` is known to be a WSL Peer because it arrived over
    /// `ArrivedFrom::Wsl` (recorded either in-memory on connection or on its
    /// persisted `StoredPeer` record).
    fn arrived_from_wsl(&self, peer_pin: Fingerprint) -> bool {
        if self
            .wsl_peers
            .lock()
            .expect("WSL peers lock is not poisoned")
            .contains(&peer_pin)
        {
            return true;
        }
        self.peers
            .read()
            .iter()
            .any(|peer| peer.arrived_via_wsl && peer.pin == peer_pin)
    }
}

/// What settles one key's offers, as it stands.
struct Settling {
    told: watch::Sender<LastHeard>,
    /// What the last look through it asked through, held for it to take up: what
    /// looked may let the Remote go at once, and that look is still owed a try.
    owed: Option<StrongClient>,
}

/// What is under way of one offer.
#[derive(Default)]
struct UnderWay {
    /// Why it has not formed its Pairing, accepted as it is.
    held_up: Option<OfferHeldUp>,
    /// How soon it may be tried again after coming to nothing.
    next_try: Option<tokio::time::Instant>,
    /// How soon a Peer may say again why it cannot be met, each change of which
    /// is told to every Client here.
    next_reason: Option<tokio::time::Instant>,
}

impl PairBack {
    pub(super) fn new(
        invite_ttl: tokio::time::Duration,
        retry_interval: tokio::time::Duration,
        offering: Offering,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            offering,
            invite_ttl,
            retry_interval,
            offers: watch::Sender::new(PairBackOffers::default()),
            tellings: watch::Sender::new(0),
            under_way: StdMutex::default(),
            settling: StdMutex::default(),
        })
    }

    /// How long a token issued for an offer lives, and how soon a try that
    /// came to nothing is made again.
    pub(super) fn timings(&self) -> (tokio::time::Duration, tokio::time::Duration) {
        (self.invite_ttl, self.retry_interval)
    }

    /// This, held, for what it spawns.
    fn held(&self) -> Arc<Self> {
        self.me
            .upgrade()
            .expect("what the offer to pair back does is done while it is held")
    }

    /// What moves on with each change to the offers held.
    pub(super) fn tellings(&self) -> watch::Receiver<u64> {
        self.tellings.subscribe()
    }

    fn under_way(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, UnderWay>> {
        self.under_way
            .lock()
            .expect("what is under way of offers is not poisoned")
    }

    /// When `id` may be tried again, where a try came to nothing too lately for
    /// it to be yet.
    fn next_try(&self, id: Uuid) -> Option<tokio::time::Instant> {
        self.under_way()
            .get(&id)
            .and_then(|under_way| under_way.next_try)
            .filter(|at| tokio::time::Instant::now() < *at)
    }

    /// Takes the client the last look at `pin` asked through, where one is owed.
    fn take_owed(&self, pin: Fingerprint) -> Option<StrongClient> {
        self.settling
            .lock()
            .expect("settling lock is not poisoned")
            .get_mut(&pin)
            .and_then(|settling| settling.owed.take())
    }

    /// Notes that a try at `id` came to nothing, just now.
    fn came_to_nothing(&self, id: Uuid) {
        self.under_way().entry(id).or_default().next_try =
            Some(tokio::time::Instant::now() + self.retry_interval);
    }

    /// Takes that a Peer says now why `id` cannot be met, answering whether it
    /// may yet: once for each interval, however fast it says so.
    fn may_say_why(&self, id: Uuid) -> bool {
        let now = tokio::time::Instant::now();
        let mut under_way = self.under_way();
        let under_way = under_way.entry(id).or_default();
        if under_way.next_reason.is_some_and(|at| now < at) {
            return false;
        }
        under_way.next_reason = Some(now + self.retry_interval);
        true
    }

    /// Why `id` has not formed its Pairing, where that is known.
    fn held_up(&self, id: Uuid) -> Option<OfferHeldUp> {
        self.under_way()
            .get(&id)
            .and_then(|under_way| under_way.held_up.clone())
    }

    /// Takes back what is known of `id`, as it has come to be tried afresh.
    fn start_afresh(&self, id: Uuid) {
        self.under_way().remove(&id);
    }
}

/// What the Serving side last said of a key's offer, and through what.
#[derive(Clone)]
struct LastHeard {
    remote: StoredRemote,
    client: std::sync::Weak<PairingHttpClient>,
    offer: Option<ToldOffer>,
}

/// What `A` has to do of the offers it holds for a key, as `told` stands.
#[derive(Debug, Eq, PartialEq)]
enum Settle {
    /// It holds nothing that needs anything, and nothing is held of it.
    Nothing,
    /// The other side holds none of these, or none under `keep`.
    Sweep { keep: Option<Uuid> },
    /// The other side should hear this is over.
    SayWithdrawn { id: Uuid },
    /// It was accepted: the Invite is due.
    Meet { id: Uuid },
    /// The offer matches an in-flight uncommitted redemption that the peer
    /// already accepted; re-check once that redemption finishes or rolls back.
    WaitInFlight,
}

/// Decides what `A` does, given its committed offers (`made`) and any in-flight
/// uncommitted offers (`in_flight`) under one key, and what `B` told.
/// Only this and what it leads to act on an offer's record, so the record is
/// never ended on anything but `B`'s word or `A`'s user's.
///
/// An offer announced by `B` that matches `in_flight` is recognized and never
/// withdrawn while its Commit is still in flight (ADR-0066).
fn settling(
    made: &[StoredMadeOffer],
    in_flight: &[StoredMadeOffer],
    told: Option<ToldOffer>,
) -> Settle {
    let Some(told) = told else {
        return if made.is_empty() {
            Settle::Nothing
        } else {
            Settle::Sweep { keep: None }
        };
    };
    if let Some(ours) = made.iter().find(|made| made.id == told.id) {
        return if ours.withdrawn {
            Settle::SayWithdrawn { id: ours.id }
        } else if made.len() > 1 {
            Settle::Sweep {
                keep: Some(ours.id),
            }
        } else if told.accepted {
            Settle::Meet { id: ours.id }
        } else {
            Settle::Nothing
        };
    }
    if let Some(ours) = in_flight.iter().find(|made| made.id == told.id) {
        return if ours.withdrawn {
            Settle::SayWithdrawn { id: ours.id }
        } else if told.accepted {
            Settle::WaitInFlight
        } else {
            Settle::Nothing
        };
    }
    Settle::SayWithdrawn { id: told.id }
}

/// What came of settling once.
enum Settled {
    /// There is nothing more to do until it is told otherwise.
    Done,
    /// A try was made and it stands as it was: tried again after a while, while
    /// something else keeps the Remote in view, or at any change.
    TryAgain,
    /// No try was made, for a try came to nothing too lately: one is owed at this
    /// moment, what looked or not.
    NotYet(tokio::time::Instant),
    /// It was changed, so what stands should be looked at once more.
    LookAgain,
}

/// The offer to pair back as it attaches to the redeemer: what its records of
/// the Remotes that offers were made to, and what those Remotes tell, come to.
impl RedeemerHooks for PairBack {
    fn offer(
        &self,
        redeemer: &Redeemer,
        server_pin: Fingerprint,
        ways: &[Way],
    ) -> std::result::Result<StoredMadeOffer, PairingFailure> {
        self.new_offer(redeemer, server_pin, ways)
    }

    fn redeemed(&self, redeemer: &Redeemer, remote: &Remote) {
        self.paired_with(redeemer, remote);
    }

    fn told(
        &self,
        redeemer: &Redeemer,
        remote: &StoredRemote,
        client: &StrongClient,
        offer: Option<ToldOffer>,
    ) {
        self.take_up_told_offer(redeemer, remote, client, offer);
    }

    /// It ended this Pairing from its side, and any offer with it. A key
    /// mismatch alone ends nothing, since a Relay in the way can cause one.
    fn refused(&self, redeemer: &Redeemer, pin: Fingerprint) {
        self.retire_bound_tokens(pin);
        redeemer.keep_only_offer(pin, None);
    }

    /// The Peer that pin is known by has gone there, with what it held.
    fn withdrawn(&self, redeemer: &Redeemer, pin: Fingerprint) {
        redeemer.keep_only_offer(pin, None);
    }

    fn forgotten(&self, _redeemer: &Redeemer, remote: &StoredRemote) {
        if remote.offer.is_some() {
            self.retire_bound_tokens(remote.server_pin);
        }
    }

    fn changed(&self, redeemer: &Redeemer) {
        self.offers_changed(redeemer);
    }
}

impl PairBack {
    /// The offers as this Server tells its Clients.
    pub(super) fn offers(&self) -> watch::Receiver<PairBackOffers> {
        self.offers.subscribe()
    }

    /// Tells everything following them that the offers may have changed:
    /// this Server's Clients, and each Peer connected, of its own. What was
    /// said of an offer ended goes with it.
    pub(super) fn offers_changed(&self, redeemer: &Redeemer) {
        let peers = self.offering.peers.read().clone();
        let remotes = redeemer.records();
        let PairBackOffers { held, made, .. } = self.project_offers(&peers, &remotes);
        let standing = held
            .iter()
            .map(|offer| offer.id)
            .chain(made.iter().map(|offer| offer.id))
            .collect::<HashSet<_>>();
        self.under_way().retain(|id, _| standing.contains(id));
        self.offers.send_if_modified(|offers| {
            let changed = offers.held != held || offers.made != made;
            *offers = PairBackOffers {
                held,
                made,
                work: vec![],
            };
            changed
        });
        self.tellings
            .send_modify(|changes| *changes = changes.wrapping_add(1));
    }

    pub(super) fn project_offers(
        &self,
        peers: &[StoredPeer],
        remotes: &[StoredRemote],
    ) -> PairBackOffers {
        let names = remotes
            .iter()
            .map(|stored| stored.remote.name.clone())
            .collect::<Vec<_>>();
        let held = peers
            .iter()
            .filter_map(|peer| {
                let offer = peer.offer.as_ref()?;
                let answer = match &offer.standing {
                    Standing::Waiting => None,
                    Standing::Paused { name, reason } => Some(OfferAcceptance {
                        redeeming: false,
                        name: name.clone(),
                        held_up: Some(reason.clone()),
                        network_sharing: None,
                    }),
                    Standing::Accepted {
                        name,
                        network_sharing,
                    }
                    | Standing::Redeeming {
                        name,
                        network_sharing,
                    } => Some(OfferAcceptance {
                        redeeming: matches!(offer.standing, Standing::Redeeming { .. }),
                        name: name.clone(),
                        held_up: self.held_up(offer.id),
                        network_sharing: *network_sharing,
                    }),
                };
                Some(HeldOffer {
                    id: offer.id,
                    peer: peer.name(),
                    fingerprint: peer.id.clone(),
                    made_at: offer.made_at,
                    offered_name: offered_remote_name(&peer.name(), &peer.id, &names),
                    notice: offer.notice == Notice::Untold,
                    answer,
                    proposed_network_read: offer.reviewed.map(|r| r.proposed_network_read),
                    peer_network_sharing: offer.reviewed.map(|r| r.peer_network_sharing),
                    supports_network_sharing_review: offer.reviewed.is_some(),
                })
            })
            .collect::<Vec<_>>();
        let made = remotes
            .iter()
            .filter(|stored| !stored.uncommitted)
            .filter_map(|stored| {
                let offer = stored.offer.as_ref()?;
                Some(MadeOffer {
                    id: offer.id,
                    remote: stored.remote.name.clone(),
                    made_at: offer.made_at,
                    withdrawn: offer.withdrawn,
                    held_up: self.held_up(offer.id),
                    grant: offer.grant.clone(),
                    network_sharing: offer.network_sharing,
                })
            })
            .collect::<Vec<_>>();
        PairBackOffers {
            held,
            made,
            work: vec![],
        }
    }

    // On the side that makes offers.

    /// A new offer to the Serving Server whose key is `server_key`, where this
    /// Server can make one: where it has a way to offer, and that Server does
    /// not already reach it. Asked before anything is dialled, so a Pairing is
    /// not spent on it.
    fn new_offer(
        &self,
        _redeemer: &Redeemer,
        server_pin: Fingerprint,
        ways: &[Way],
    ) -> std::result::Result<StoredMadeOffer, PairingFailure> {
        if self.offering.peers.enrolled(server_pin).is_some() {
            return Err(PairingFailure::new(
                SessionErrorCode::PairBackNotOfferable,
                "That machine can already reach this one, so there is nothing to offer it",
            ));
        }
        let for_wsl_peer = self.is_wsl_peer(server_pin, ways);
        let configured_hostnames = self.offering.configured_hostnames.borrow().clone();
        self.staged_offerable_ways(for_wsl_peer, &configured_hostnames)
            .map_err(|why| match why {
                StagedPairBackOfferError::CannotOffer(CannotOffer::ServingOff) => {
                    PairingFailure::new(
                        SessionErrorCode::PairBackNotOfferable,
                        "This machine is not Serving, so it cannot offer to be reached; /serve \
                         turns Serving on",
                    )
                }
                StagedPairBackOfferError::CannotOffer(CannotOffer::NoWay) => PairingFailure::new(
                    SessionErrorCode::PairBackNotOfferable,
                    "This machine has no way to offer: turn its Serving listener on, or have it \
                     Serve through a Relay",
                ),
                StagedPairBackOfferError::Offer(err) => {
                    PairingFailure::new(SessionErrorCode::PairBackNotOfferable, err.to_string())
                }
            })?;
        Ok(StoredMadeOffer {
            id: Uuid::new_v4(),
            made_at: SessionTimestamp::now(),
            withdrawn: false,
            grant: Some(crate::protocol::pair_back_terms(false).into()),
            network_sharing: None,
            reviewed: false,
        })
    }

    /// Whether the target Peer is a WSL Peer, identified either by `Way::Wsl`
    /// in its ways or by having arrived over `ArrivedFrom::Wsl`.
    fn is_wsl_peer(&self, peer_pin: Fingerprint, ways: &[Way]) -> bool {
        ways.iter().any(|way| matches!(way, Way::Wsl { .. }))
            || self.offering.arrived_from_wsl(peer_pin)
    }

    /// Full Phase 1 pair-back offer builder: uses the full live direct-address
    /// snapshot (up to 64 IPs), configured persistent hostnames (up to 16),
    /// offered Relays with live Logins (up to 16), and at most one applicable
    /// host-only WSL way. Never emits dual-port offers in Phase 1, never
    /// truncates on overflow, and never alters Serving/listener/Relay
    /// enablement (#1172, #1177, Spec #1168).
    pub(super) fn staged_offerable_ways(
        &self,
        for_wsl_peer: bool,
        persistent_hostnames: &[HostnameSpec],
    ) -> std::result::Result<StagedOffer, StagedPairBackOfferError> {
        let offering = &self.offering;
        if !offering.serving.borrow().serving {
            return Err(StagedPairBackOfferError::CannotOffer(
                CannotOffer::ServingOff,
            ));
        }

        let advertised_udp = (*offering.advertise_direct_quic.borrow())
            .then(|| offering.udp_listening.borrow().open())
            .flatten();
        let udp_port = advertised_udp.and_then(super::OpenUdpListener::port);
        let (listener_ports, automatic_ips) = match offering.direct_addresses.snapshot() {
            DirectAddressSnapshot::Closed => (None, Vec::new()),
            DirectAddressSnapshot::OpenUnavailable {
                reason: DirectScanFailure::Overflow { count, limit },
                ..
            } => {
                return Err(StagedPairBackOfferError::Offer(
                    StagedOfferError::TooManyDirectAddresses { count, limit },
                ));
            }
            DirectAddressSnapshot::OpenUnavailable { listener, .. } => (
                NonZeroU16::new(listener.port()).map(|tcp| DirectPorts { tcp, udp: udp_port }),
                Vec::new(),
            ),
            DirectAddressSnapshot::Open {
                listener,
                addresses,
                ..
            } => (
                NonZeroU16::new(listener.port()).map(|tcp| DirectPorts { tcp, udp: udp_port }),
                addresses,
            ),
        };

        let relays: Vec<String> = offering
            .relays
            .get()
            .map(|relays| {
                offering
                    .offered_relays
                    .borrow()
                    .iter()
                    .filter_map(|relay| relays.served_through(relay))
                    .collect()
            })
            .unwrap_or_default();

        // Keep explicit hostnames TCP-only unless local UDP is open AND direct
        // QUIC advertisement is enabled.
        let effective_hostnames: Vec<HostnameSpec> = persistent_hostnames
            .iter()
            .map(|spec| HostnameSpec {
                host: spec.host.clone(),
                port_mode: match spec.port_mode {
                    HostnamePortMode::FollowListener => HostnamePortMode::FollowListener,
                    HostnamePortMode::Explicit(ports) if udp_port.is_some() => {
                        HostnamePortMode::Explicit(ports)
                    }
                    HostnamePortMode::Explicit(ports) => {
                        HostnamePortMode::Explicit(DirectPorts::tcp_only(ports.tcp))
                    }
                },
            })
            .collect();

        let has_direct_ways = listener_ports.is_some()
            && (!automatic_ips.is_empty() || !effective_hostnames.is_empty());
        let wsl_only = !has_direct_ways && relays.is_empty();
        let wsl_port = if for_wsl_peer || wsl_only {
            match offering.wsl_listening.borrow().open_way() {
                Some(Way::Wsl { port }) => Some(port),
                _ => None,
            }
        } else {
            None
        };

        let offer = StagedOffer::build(&StagedOfferInput {
            listener_ports,
            automatic_ips,
            persistent_hostnames: effective_hostnames,
            omit_automatic_direct: false,
            invite_only_hostnames: Vec::new(),
            manual_ips: Vec::new(),
            relays,
            wsl_port,
            policy: offering.direct_address_policy,
        })
        .map_err(|err| match err {
            StagedOfferError::NoUsableWay => {
                StagedPairBackOfferError::CannotOffer(CannotOffer::NoWay)
            }
            other => StagedPairBackOfferError::Offer(other),
        })?;
        let offer = super::filter_offer_udp_coverage(offer, advertised_udp);
        debug_assert!(
            advertised_udp.is_some()
                || offer.ways.iter().all(|way| !matches!(
                    way,
                    shaman_pairing::StagedWay::Direct(direct) if direct.ports().has_udp()
                )),
            "TCP-only staged pair-back offer must never emit dual-port ways"
        );
        Ok(offer)
    }

    fn retain_tokens(&self, keep: impl FnMut(&IssuedToken) -> bool) {
        let mut ledger = self
            .offering
            .invites
            .lock()
            .expect("Invite ledger lock is not poisoned");
        ledger.issued.retain(keep);
        ledger.standing.send_if_modified(|s| {
            let before = s.bound.len();
            s.bound.retain(|invite| {
                ledger.issued.iter().any(|i| {
                    i.bound_to.is_some_and(|p| p.to_hex() == invite.fingerprint)
                        && matches!(i.state, TokenState::Outstanding)
                })
            });
            before != s.bound.len()
        });
    }

    /// Ends every token bound to `pin`, however it stands.
    pub(super) fn retire_bound_tokens(&self, pin: Fingerprint) {
        self.retain_tokens(|issued| issued.bound_to != Some(pin));
    }

    /// This Server's user withdraws its offer `id`: it issues nothing for it
    /// from here on, whatever was answered, and any token already out dies. The
    /// Remote hears at once where it is connected, and otherwise as it next is.
    pub(super) fn withdraw_offer(
        &self,
        redeemer: &Redeemer,
        id: Uuid,
    ) -> std::result::Result<(), PairingFailure> {
        let remote = redeemer.change_remotes(|remotes| {
            let stored = remotes
                .iter_mut()
                .find(|stored| stored.offer.as_ref().is_some_and(|offer| offer.id == id))
                .ok_or_else(offer_not_found)?;
            if let Some(offer) = stored.offer.as_mut() {
                offer.withdrawn = true;
            }
            Ok(stored.clone())
        })?;
        // After the record, so a token issued against the record as it was is
        // one this ends, and none is issued against it as it is now.
        self.retire_bound_tokens(remote.server_pin);
        self.tell_withdrawal(redeemer, id);
        Ok(())
    }

    pub(super) fn tell_withdrawal(&self, redeemer: &Redeemer, id: Uuid) {
        let Some(remote) = redeemer
            .records()
            .into_iter()
            .find(|r| r.offer.as_ref().is_some_and(|o| o.id == id && o.withdrawn))
        else {
            return;
        };
        if let Some(client) = redeemer.client_of(&remote.remote.name) {
            self.take_up_told_offer(
                redeemer,
                &remote,
                &client,
                Some(ToldOffer {
                    id,
                    accepted: false,
                }),
            );
        }
    }

    /// Takes how the Remote `remote` says this Server's offer stands, over
    /// `client`: settling it, as [`settling`] says, once at a time for each
    /// key, with whatever is told meanwhile looked at as soon as what is under
    /// way is done.
    fn take_up_told_offer(
        &self,
        redeemer: &Redeemer,
        remote: &StoredRemote,
        client: &StrongClient,
        offer: Option<ToldOffer>,
    ) {
        let told = LastHeard {
            remote: remote.clone(),
            client: Arc::downgrade(client),
            offer,
        };
        let mut running = self.settling.lock().expect("settling lock is not poisoned");
        if let Some(settling) = running.get_mut(&remote.server_pin) {
            settling.owed = Some(client.clone());
            settling.told.send_replace(told);
            return;
        }
        if offer.is_none() && redeemer.offers_made_to(remote.server_pin).is_empty() {
            return;
        }
        let (telling, told) = watch::channel(told);
        running.insert(
            remote.server_pin,
            Settling {
                told: telling,
                owed: Some(client.clone()),
            },
        );
        drop(running);
        tokio::spawn(
            self.held()
                .settle(redeemer.clone(), remote.server_pin, told),
        );
    }

    async fn settle(
        self: Arc<Self>,
        redeemer: Redeemer,
        pin: Fingerprint,
        mut told: watch::Receiver<LastHeard>,
    ) {
        let mut owed = None;
        let mut listening = self.offering.listening.subscribe();
        let mut direct_addresses = self.offering.direct_addresses.subscribe();
        let mut wsl_listening = self.offering.wsl_listening.subscribe();
        let mut relays = self.offering.offered_relays.subscribe();
        let mut serving = self.offering.serving.subscribe();
        let mut configured_hostnames = self.offering.configured_hostnames.subscribe();
        loop {
            let telling = told.borrow_and_update().clone();
            listening.borrow_and_update();
            let prev_addresses = direct_addresses
                .borrow_and_update()
                .addresses()
                .map(<[std::net::SocketAddr]>::to_vec);
            configured_hostnames.borrow_and_update();
            wsl_listening.borrow_and_update();
            relays.borrow_and_update();
            serving.borrow_and_update();
            owed = self.take_owed(pin).or(owed);
            let Some(client) = owed.clone().or_else(|| telling.client.upgrade()) else {
                break;
            };
            let settled = self.settle_once(&redeemer, pin, &telling, &client).await;
            drop(client);
            let until = match settled {
                Settled::LookAgain => continue,
                Settled::Done => {
                    owed = None;
                    if told.has_changed().unwrap_or(false) {
                        continue;
                    }
                    break;
                }
                Settled::TryAgain => {
                    owed = None;
                    tokio::time::Instant::now() + self.retry_interval
                }
                Settled::NotYet(until) => until,
            };
            // What this Server can offer changing is worth trying at once: a
            // stale way may be why the last try failed.
            let ways_changed = tokio::select! {
                _ = told.changed() => false,
                _ = listening.changed() => true,
                _ = direct_addresses.changed() => {
                    direct_addresses
                        .borrow_and_update()
                        .addresses()
                        .map(<[std::net::SocketAddr]>::to_vec)
                        != prev_addresses
                }
                _ = configured_hostnames.changed() => true,
                _ = wsl_listening.changed() => true,
                _ = relays.changed() => true,
                _ = serving.changed() => true,
                () = tokio::time::sleep_until(until) => false,
            };
            if ways_changed {
                for made in redeemer.offers_made_to(pin) {
                    self.start_afresh(made.id);
                }
            }
        }
        let mut running = self.settling.lock().expect("settling lock is not poisoned");
        let left_unlooked_at = told.has_changed().unwrap_or(false);
        let settling = running.remove(&pin);
        drop(running);
        // Told something as this let go: whatever comes next starts anew, and
        // this telling starts it now.
        if left_unlooked_at {
            let telling = told.borrow_and_update().clone();
            let client = settling
                .and_then(|settling| settling.owed)
                .or_else(|| telling.client.upgrade());
            if let Some(client) = client {
                self.take_up_told_offer(&redeemer, &telling.remote, &client, telling.offer);
            }
        }
    }

    // A late delivery or withdrawal reply belongs only to the offer sent.
    // A new manual ceremony can have replaced it under the same pin.
    fn finish_delivery(redeemer: &Redeemer, pin: Fingerprint, id: Uuid) {
        if let Err(error) = redeemer.change_remotes(|remotes| {
            for remote in remotes
                .iter_mut()
                .filter(|r| !r.uncommitted && r.server_pin == pin)
            {
                remote.offer.take_if(|o| o.id == id);
            }
            Ok(())
        }) {
            tracing::warn!("could not store the end of an offer: {}", error.message);
        }
    }

    async fn settle_once(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        told: &LastHeard,
        client: &StrongClient,
    ) -> Settled {
        // Read in-flight offers before committed offers so an offer transitioning
        // from uncommitted -> committed between the two reads is never missed.
        let in_flight = redeemer.in_flight_offers_made_to(pin);
        let made = redeemer.offers_made_to(pin);
        match settling(&made, &in_flight, told.offer) {
            Settle::Nothing => {
                if let Some(offer) = told.offer {
                    self.start_afresh(offer.id);
                    self.offers_changed(redeemer);
                }
                Settled::Done
            }
            Settle::WaitInFlight => Settled::TryAgain,
            Settle::Sweep { keep } => match (redeemer.keep_only_offer(pin, keep), keep) {
                (false, _) => Settled::TryAgain,
                (true, Some(_)) => Settled::LookAgain,
                (true, None) => Settled::Done,
            },
            Settle::SayWithdrawn { id } => {
                let told = self
                    .say(redeemer, told, client, &OfferWord::Withdrawn { id })
                    .await;
                if matches!(
                    told,
                    Spoken::Answered(OfferAnswer::Noted | OfferAnswer::Gone)
                ) {
                    Self::finish_delivery(redeemer, pin, id);
                }
                Settled::Done
            }
            Settle::Meet { id } => self.meet(redeemer, pin, told, client, id).await,
        }
    }

    /// Meets an accepted offer: issues a token bound to the Remote's pin, for
    /// the one delivery it lives for, and sends the Invite; or says why not.
    async fn meet(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        told: &LastHeard,
        client: &StrongClient,
        id: Uuid,
    ) -> Settled {
        // However often it connects, a try that came to nothing is not made
        // again before its time.
        if let Some(at) = self.next_try(id) {
            return Settled::NotYet(at);
        }
        let _ = self.offering.direct_addresses.refresh().await;
        let for_wsl_peer = self.is_wsl_peer(pin, &told.remote.remote.ways);
        let configured_hostnames = self.offering.configured_hostnames.borrow().clone();
        let offer = match self.staged_offerable_ways(for_wsl_peer, &configured_hostnames) {
            Ok(offer) => offer,
            Err(StagedPairBackOfferError::CannotOffer(why)) => {
                self.note_held_up(redeemer, id, why.into());
                let _ = self
                    .say(redeemer, told, client, &OfferWord::CannotOffer { id, why })
                    .await;
                return Settled::TryAgain;
            }
            Err(StagedPairBackOfferError::Offer(error)) => {
                tracing::warn!("could not assemble a pair-back offer: {error}");
                self.note_held_up(
                    redeemer,
                    id,
                    OfferHeldUp::CannotAssemble {
                        reason: error.to_string(),
                    },
                );
                return Settled::TryAgain;
            }
        };
        let (token, invite) = match self
            .issue_staged_bound_invite(redeemer, pin, id, &offer)
            .await
        {
            Ok(issued) => issued,
            Err(error) => {
                if !error.said_by_the_other && error.code == SessionErrorCode::PairBackNotOfferable
                {
                    self.note_held_up(
                        redeemer,
                        id,
                        error
                            .reverse_terms
                            .map_or(OfferHeldUp::TermsChanged, |r| *r),
                    );
                    return Settled::Done;
                }
                tracing::warn!("could not issue an Invite for an offer: {}", error.message);
                self.note_held_up(
                    redeemer,
                    id,
                    OfferHeldUp::CannotAssemble {
                        reason: error.message,
                    },
                );
                return Settled::TryAgain;
            }
        };
        let answer = tokio::time::timeout(
            self.invite_ttl,
            self.say(redeemer, told, client, &OfferWord::Invite { id, invite }),
        )
        .await;
        // It has done what it was for, whatever came of it.
        self.retain_tokens(|issued| issued.token != token);
        match answer {
            Ok(Spoken::Answered(OfferAnswer::Formed | OfferAnswer::Gone)) => {
                Self::finish_delivery(redeemer, pin, id);
                Settled::Done
            }
            Ok(
                Spoken::Refused
                | Spoken::Answered(OfferAnswer::WrongKey | OfferAnswer::NotAccepted),
            ) => Settled::Done,
            Ok(_) | Err(_) => {
                self.came_to_nothing(id);
                self.note_held_up(redeemer, id, OfferHeldUp::NotRedeemed);
                Settled::TryAgain
            }
        }
    }

    fn note_held_up(&self, redeemer: &Redeemer, id: Uuid, why: OfferHeldUp) {
        self.under_way().entry(id).or_default().held_up = Some(why);
        self.offers_changed(redeemer);
    }

    /// Records `token` in the Invite ledger bound to `pin` alone for the
    /// standing unwithdrawn offer `id`, retiring any previous token bound to
    /// `pin` without disturbing ordinary Invites or other Peers' bound tokens.
    fn record_bound_token(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        id: Uuid,
        token: &InviteToken,
    ) -> std::result::Result<(), PairingFailure> {
        let standing_offer = || {
            redeemer
                .offers_made_to(pin)
                .into_iter()
                .find(|offer| offer.id == id && !offer.withdrawn)
        };
        let Some(made_offer) = standing_offer() else {
            return Err(offer_not_found());
        };
        let invalid = || {
            PairingFailure::new(
                SessionErrorCode::PairBackNotOfferable,
                "Reverse permissions need review. Use a fresh ordinary invite.",
            )
        };
        let grant = match &made_offer.grant {
            None if !made_offer.reviewed => crate::protocol::pair_back_terms(false),
            Some(terms) => {
                let grant = terms.reviewed_grant().ok_or_else(invalid)?;
                if grant != crate::protocol::pair_back_terms(false)
                    && (!made_offer.reviewed || grant != crate::protocol::pair_back_terms(true))
                {
                    let mut error = invalid();
                    let network_read = made_offer.reviewed
                        && grant
                            .capabilities()
                            .contains(&crate::protocol::PeerCapability::NetworkRead);
                    error.reverse_terms = Some(Box::new(OfferHeldUp::changed_terms(
                        &crate::protocol::pair_back_terms(network_read).into(),
                        terms,
                    )));
                    return Err(error);
                }
                grant
            }
            None => return Err(invalid()),
        };
        let sharing = if made_offer.reviewed {
            InviteSharingPolicy {
                reviewed: true,
                local_share: Some(made_offer.network_sharing.ok_or_else(invalid)?),
                network_sharing_explicit: true,
                network_read_explicit: true,
            }
        } else {
            InviteSharingPolicy::default()
        };
        {
            let mut invites = self
                .offering
                .invites
                .lock()
                .expect("Invite ledger lock is not poisoned");
            if standing_offer().is_none() {
                return Err(offer_not_found());
            }
            let issuance = Uuid::new_v4();
            invites.standing.send_modify(|s| {
                s.bound.retain(|invite| invite.fingerprint != pin.to_hex());
                s.bound.push(crate::protocol::BoundInvite {
                    fingerprint: pin.to_hex(),
                    issuance,
                });
            });
            let standing = invites.standing.clone();
            let ttl = self.invite_ttl;
            tokio::spawn(async move {
                tokio::time::sleep(ttl).await;
                standing.send_if_modified(|s| {
                    let before = s.bound.len();
                    s.bound.retain(|invite| invite.issuance != issuance);
                    before != s.bound.len()
                });
            });
            invites.issued.retain(|issued| issued.bound_to != Some(pin));
            invites.issued.push(IssuedToken {
                token: token.clone(),
                expires_at: tokio::time::Instant::now() + self.invite_ttl,
                state: TokenState::Outstanding,
                bound_to: Some(pin),
                grant,
                sharing,
            });
        }
        // A withdrawal stores itself and then ends what is out, so one that
        // came as this was issuing is seen here, whichever passed first.
        if standing_offer().is_none() {
            self.retire_bound_tokens(pin);
            return Err(offer_not_found());
        }
        Ok(())
    }

    /// An Invite for the offer `id` alone, redeemable by `pin` alone. It
    /// supersedes nothing, and is issued only while the offer stands
    /// unwithdrawn; issuing it ends any other bound to `pin`, so at most
    /// one is alive for a pin.
    #[cfg(test)]
    pub(super) async fn issue_bound_invite(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        id: Uuid,
        ways: &[Way],
    ) -> std::result::Result<(InviteToken, InviteText), PairingFailure> {
        let identity = self
            .offering
            .identity
            .material()
            .await
            .map_err(super::identity_failure)?;
        let token = new_token();
        let invite = invite_text(ways, &identity, &token, self.offering.direct_address_policy)?;
        self.record_bound_token(redeemer, pin, id, &token)?;
        Ok((token, invite.into()))
    }

    /// Encodes a full [`StagedOffer`] (up to 64 IPs, 16 hostnames, 16 Relays,
    /// 1 WSL way, TCP-only types `1..=9`, subject to 32 KiB encoded) into a
    /// fixed `shaman-v2-` string bound to `pin` alone, never truncating or
    /// modifying ledger/enablement on error.
    pub(super) async fn issue_staged_bound_invite(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        id: Uuid,
        offer: &StagedOffer,
    ) -> std::result::Result<(InviteToken, InviteText), PairingFailure> {
        let identity = self
            .offering
            .identity
            .material()
            .await
            .map_err(super::identity_failure)?;
        let token = new_token();
        let staged_invite = StagedInviteV2 {
            serving_pin: identity.fingerprint(),
            token: token.clone(),
            hostname: machine_hostname(),
            ways: offer.ways.clone(),
        };
        let advertised_udp = (*self.offering.advertise_direct_quic.borrow())
            .then(|| self.offering.udp_listening.borrow().open())
            .flatten();
        let invite = super::encode_invite_for_udp_policy(
            &staged_invite,
            advertised_udp.is_some(),
            self.offering.direct_address_policy,
        )?;
        self.record_bound_token(redeemer, pin, id, &token)?;
        Ok((token, invite))
    }

    /// Says `word` to the Remote the telling came from.
    async fn say(
        &self,
        redeemer: &Redeemer,
        told: &LastHeard,
        client: &StrongClient,
        word: &OfferWord,
    ) -> Spoken {
        // By the ways it has now, and only of the Pairing the telling came
        // from, its name perhaps paired to another since.
        let Some(remote) = redeemer
            .stored_remote(&told.remote.remote.name)
            .ok()
            .filter(|remote| remote.server_pin == told.remote.server_pin)
        else {
            return Spoken::Unheard;
        };
        let body = Bytes::from(
            serde_json::to_vec(word).expect("what a Peer says of its offer always encodes"),
        );
        let protocol = self.offering.protocol;
        let asking = || {
            let mut request = http::Request::post(OFFER_PATH)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Full::new(body.clone()))
                .expect("what a Peer says of its offer is well formed");
            request.headers_mut().extend(protocol.stated());
            request
        };
        let answer = redeemer
            .ask_over(&remote, client, asking, |answer| {
                let remote = &remote;
                async move {
                    match answer {
                        Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {
                            self.refused(redeemer, remote.server_pin);
                            WayAttempt::Answered(Spoken::Refused)
                        }
                        // A Remote too old to be spoken with is heard in
                        // nothing it says.
                        Ok(response) if !protocol.speaks_with_stated(response.headers()) => {
                            WayAttempt::Answered(Spoken::Unheard)
                        }
                        Ok(response) if response.status().is_success() => {
                            match small_answer::<OfferAnswer>(response).await {
                                Some(answer) => WayAttempt::Answered(Spoken::Answered(answer)),
                                None => WayAttempt::Answered(Spoken::Unheard),
                            }
                        }
                        Ok(_) => WayAttempt::Answered(Spoken::Unheard),
                        Err(_) => WayAttempt::TryNext,
                    }
                }
            })
            .await;
        answer.map_or(Spoken::Unheard, |(_, spoken)| spoken)
    }

    // On the side that holds offers.

    /// The offer of the first Peer `which` says, with that Peer's pin.
    fn held_offer(
        &self,
        which: impl Fn(&StoredPeer, &StoredHeldOffer) -> bool,
    ) -> Option<(Fingerprint, StoredHeldOffer)> {
        self.offering.peers.read().iter().find_map(|peer| {
            let offer = peer.offer.as_ref().filter(|offer| which(peer, offer))?;
            Some((peer.pin, offer.clone()))
        })
    }

    /// How the offer of the Peer whose pin is `pin` stands, for it alone.
    pub(super) fn told_offer(&self, pin: Fingerprint) -> Option<ToldOffer> {
        self.held_offer(|peer, _| peer.pin == pin)
            .map(|(_, offer)| offer.told())
    }

    /// Changes the offer `id` where a Peer holds it, as `change` says, stored
    /// or not at all. Answers what `change` answered, or `None` where no offer
    /// stands under it.
    fn change_held<T>(
        &self,
        redeemer: &Redeemer,
        id: Uuid,
        change: impl FnOnce(&mut Option<StoredHeldOffer>) -> T,
    ) -> std::result::Result<Option<T>, PairingFailure> {
        let (answer, changed) = self.offering.peers.change(|peers| {
            Ok(peers
                .iter_mut()
                .find(|peer| peer.offer.as_ref().is_some_and(|offer| offer.id == id))
                .map(|peer| change(&mut peer.offer)))
        })?;
        if changed {
            self.offers_changed(redeemer);
        }
        Ok(answer)
    }

    /// This Server's user answers its offer `id`. Declined, it is gone at once,
    /// and the Peer hears as it next connects. Accepted, it waits on that Peer,
    /// the name it is given held to what any Remote's is. A Remote of that very
    /// key already here ends it instead, so nothing comes of it twice.
    pub(super) fn answer_offer(
        &self,
        redeemer: &Redeemer,
        id: Uuid,
        answer: AnswerOfferRequest,
    ) -> std::result::Result<(), PairingFailure> {
        let stale = || {
            PairingFailure::new(
                SessionErrorCode::PairBackNotOfferable,
                "The offer has changed. Review it again.",
            )
        };
        let (name, accepted_network_sharing, expected) = match answer {
            AnswerOfferRequest::Check => {
                let (pin, offer) = self
                    .held_offer(|_, offer| offer.id == id)
                    .ok_or_else(offer_not_found)?;
                if !matches!(&offer.standing, Standing::Paused{reason,..} if reason.uncertain()) {
                    return Err(stale());
                }
                if !redeemer.holds_remote_of(pin) {
                    return Err(PairingFailure::new(
                        SessionErrorCode::PairBackNotOfferable,
                        "No completed pairing was found here. The other machine may have granted access. Review a fresh ordinary invite.",
                    ));
                }
                return self
                    .change_held(redeemer, id, |slot| {
                        if slot.as_ref() != Some(&offer) {
                            return Err(stale());
                        }
                        *slot = None;
                        Ok(())
                    })?
                    .ok_or_else(stale)?;
            }
            AnswerOfferRequest::Decline | AnswerOfferRequest::Cancel { .. } => {
                return self
                    .change_held(redeemer, id, |slot| {
                        let offer = slot.as_ref().ok_or_else(offer_not_found)?;
                        match (&answer, &offer.standing) {
                            (AnswerOfferRequest::Decline, Standing::Waiting) => {}
                            (
                                AnswerOfferRequest::Cancel { expected },
                                Standing::Accepted { name, .. }
                                | Standing::Redeeming { name, .. }
                                | Standing::Paused { name, .. },
                            ) if expected == name => {}
                            _ => return Err(stale()),
                        }
                        *slot = None;
                        Ok(())
                    })?
                    .ok_or_else(offer_not_found)?;
            }
            AnswerOfferRequest::Rename { expected, name } => (name, None, Some(expected)),
            AnswerOfferRequest::Accept {
                name,
                network_sharing,
            } => (name, network_sharing, None),
        };
        validate_remote_name(&name)?;
        redeemer.ensure_remote_name_available(&name)?;
        let (key, _) = self
            .held_offer(|_, offer| offer.id == id)
            .ok_or_else(offer_not_found)?;
        if redeemer.holds_remote_of(key) {
            self.change_held(redeemer, id, |offer| *offer = None)?;
            return Err(PairingFailure::new(
                SessionErrorCode::OfferNotFound,
                "This machine holds that one as a Remote already, so the offer has ended",
            ));
        }
        self.change_held(redeemer, id, |offer| {
            let offer = offer.as_mut().ok_or_else(offer_not_found)?;
            let network_sharing = match &offer.standing {
                Standing::Paused { reason, .. } => {
                    let why = reason
                        .pause_reason()
                        .unwrap_or("Review a fresh ordinary invite.");
                    return Err(PairingFailure::new(
                        SessionErrorCode::PairBackNotOfferable,
                        format!("This offer is paused. {why} You can cancel acceptance."),
                    ));
                }
                Standing::Redeeming { name: current, .. } if expected.as_ref() == Some(current) => {
                    return Err(PairingFailure::new(
                        SessionErrorCode::OfferBeingRedeemed,
                        "Pairing is in progress. The name is locked.",
                    ));
                }
                Standing::Waiting if expected.is_none() => {
                    let read = offer.reviewed.is_some_and(|r| r.proposed_network_read);
                    offer.approved = Some(crate::protocol::pair_back_terms(read).into());
                    offer.reviewed.and(accepted_network_sharing)
                }
                Standing::Accepted {
                    name: current,
                    network_sharing,
                } if expected.as_ref() == Some(current) => *network_sharing,
                _ => return Err(stale()),
            };
            offer.standing = Standing::Accepted {
                name,
                network_sharing,
            };
            if offer.notice == Notice::Untold {
                offer.notice = Notice::Passed;
            }
            Ok(())
        })?
        .ok_or_else(offer_not_found)??;
        self.start_afresh(id);
        self.offers_changed(redeemer);
        Ok(())
    }

    /// Gives the Client run `claimant` the Notice of the offer `id`, where no
    /// Client has been given it, so it is given once and asked of no Client
    /// again, across restarts. The Client given it, claiming it again, is told
    /// it was; any other is not. Nothing is given where it cannot be stored.
    pub(super) fn claim_offer_notice(
        &self,
        redeemer: &Redeemer,
        id: Uuid,
        claimant: Uuid,
    ) -> std::result::Result<bool, PairingFailure> {
        self.change_held(redeemer, id, |held| {
            let offer = held.as_mut().expect("change_held matched the offer ID");
            if offer.standing != Standing::Waiting {
                return false;
            }
            match offer.notice {
                Notice::Given(given_to) => given_to == claimant,
                Notice::Passed => false,
                Notice::Untold => {
                    offer.notice = Notice::Given(claimant);
                    true
                }
            }
        })?
        .ok_or_else(offer_not_found)
    }

    /// A Pairing with `remote` stands by a ceremony of its own, so any offer
    /// its key holds here has been overtaken and ends.
    fn paired_with(&self, redeemer: &Redeemer, remote: &Remote) {
        let held = self.held_offer(|peer, _| peer.id == remote.fingerprint);
        if let Some((_, offer)) = held
            && let Err(error) = self.change_held(redeemer, offer.id, |offer| *offer = None)
        {
            tracing::warn!("could not end an offer overtaken: {}", error.message);
        }
    }

    /// Takes what the Peer whose pin is `pin` says of its own offer.
    pub(super) async fn take_word(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        word: OfferWord,
    ) -> OfferAnswer {
        let id = match &word {
            OfferWord::Withdrawn { id }
            | OfferWord::CannotOffer { id, .. }
            | OfferWord::Invite { id, .. } => *id,
        };
        let Some((_, offer)) = self.held_offer(|peer, offer| peer.pin == pin && offer.id == id)
        else {
            return OfferAnswer::Gone;
        };
        match word {
            OfferWord::Withdrawn { .. } => {
                match self.change_held(redeemer, id, |offer| *offer = None) {
                    Ok(Some(())) => OfferAnswer::Noted,
                    Ok(None) => OfferAnswer::Gone,
                    Err(_) => OfferAnswer::Failed,
                }
            }
            OfferWord::CannotOffer { why, .. } => {
                if !offer.told().accepted {
                    return OfferAnswer::NotAccepted;
                }
                if !self.may_say_why(id) {
                    return OfferAnswer::TooSoon;
                }
                self.note_held_up(redeemer, id, why.into());
                OfferAnswer::Noted
            }
            OfferWord::Invite { invite, .. } => {
                if !offer.told().accepted {
                    return OfferAnswer::NotAccepted;
                }
                // Run apart from what asked, so the Peer hanging up does not
                // stop a redemption midway.
                let pair_back = self.held();
                let redeemer = redeemer.clone();
                tokio::spawn(
                    async move { pair_back.redeem_offered(&redeemer, pin, id, invite).await },
                )
                .await
                .unwrap_or(OfferAnswer::Failed)
            }
        }
    }

    /// Redeems the Invite the Peer whose pin is `pin` sent for its offer `id`.
    /// Refused where it names another pin than that Peer's: nothing a Peer says
    /// can have this Server pair with anyone else.
    async fn redeem_offered(
        &self,
        redeemer: &Redeemer,
        pin: Fingerprint,
        id: Uuid,
        invite: InviteText,
    ) -> OfferAnswer {
        if self.next_try(id).is_some() {
            return OfferAnswer::TooSoon;
        }
        let parsed = match validate_staged_offered_invite(&invite, pin) {
            Ok(staged) => shaman_pairing::ParsedInvite::from(staged),
            Err(err) => {
                let (answer, failure) = err.as_offer_failure();
                if failure == RedemptionFailure::WrongKey {
                    let paused = self.settle_held_with(redeemer, id, |slot| {
                        let Some(offer) = slot else { return false };
                        let Standing::Accepted { name, .. } = &offer.standing else {
                            return false;
                        };
                        offer.standing = Standing::Paused {
                            name: name.clone(),
                            reason: OfferHeldUp::RedemptionFailed { why: failure },
                        };
                        true
                    });
                    if !paused {
                        return OfferAnswer::Failed;
                    }
                }
                self.not_redeemed(redeemer, id, failure);
                return answer;
            }
        };
        let begun = self.change_held(redeemer, id, |offer| {
            let offer = offer.as_mut()?;
            let Standing::Accepted {
                name,
                network_sharing,
            } = &offer.standing
            else {
                return None;
            };
            let name = name.clone();
            let network_sharing = *network_sharing;
            let peer_network_sharing = offer.reviewed.map(|r| r.peer_network_sharing);
            let approved = offer.approved.clone()?;
            offer.standing = Standing::Redeeming {
                name: name.clone(),
                network_sharing,
            };
            Some((name, network_sharing, peer_network_sharing, approved))
        });
        let (name, accepted_network_sharing, peer_network_sharing, approved) = match begun {
            Ok(Some(Some(accepted))) => accepted,
            Ok(Some(None)) => return OfferAnswer::Busy,
            Ok(None) => return OfferAnswer::Gone,
            Err(_) => return OfferAnswer::Failed,
        };
        self.start_afresh(id);
        let redeemed = tokio::time::timeout(
            self.invite_ttl,
            redeemer.redeem_for_offer(
                parsed,
                RedeemInviteRequest {
                    invite,
                    name: Some(name.clone()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: accepted_network_sharing,
                    network_sharing_reviewed: accepted_network_sharing.is_some(),
                    acked_serving_share: peer_network_sharing,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                crate::pairing::Redemption {
                    reviewed_network_sharing: accepted_network_sharing,
                    network_sharing_reviewed: accepted_network_sharing.is_some(),
                    acked_serving_share: peer_network_sharing,
                    ..Default::default()
                },
                approved,
            ),
        )
        .await;
        let failure = match redeemed {
            Ok(Ok(remote)) => {
                self.settle_held(redeemer, id, None);
                return if redeemer
                    .committed_remotes()
                    .iter()
                    .any(|r| r.edit_revision == remote.edit_revision)
                {
                    OfferAnswer::Formed
                } else {
                    OfferAnswer::Gone
                };
            }
            _ if redeemer.holds_remote_of(pin) => {
                self.settle_held(redeemer, id, None);
                return OfferAnswer::Formed;
            }
            Ok(Err(error))
                if !error.said_by_the_other
                    && error.code == SessionErrorCode::PairBackNotOfferable =>
            {
                self.settle_held(
                    redeemer,
                    id,
                    Some(&Standing::Paused {
                        name,
                        reason: error
                            .reverse_terms
                            .map_or(OfferHeldUp::TermsChanged, |r| *r),
                    }),
                );
                return OfferAnswer::NotFormed;
            }
            Ok(Err(failure)) => redemption_failure_of(&failure),
            Err(_) => RedemptionFailure::TimedOut,
        };
        let next = match failure {
            RedemptionFailure::WrongKey
            | RedemptionFailure::OutcomeUnknown
            | RedemptionFailure::TimedOut => Standing::Paused {
                name,
                reason: OfferHeldUp::RedemptionFailed { why: failure },
            },
            _ => Standing::Accepted {
                name,
                network_sharing: accepted_network_sharing,
            },
        };
        self.settle_held(redeemer, id, Some(&next));
        self.not_redeemed(redeemer, id, failure)
    }

    /// Settles the offer `id` as a redemption ended: standing as `standing` says,
    /// or gone. It holds from here on whether or not it can be stored, so an end
    /// no write would take leaves nothing waiting on a redemption long over, and
    /// the next write of the Peers stores it with them. Answers whether the offer
    /// stood. Should the Server stop before that write, what it left stored says a
    /// redemption was caught midway. Startup checks for a committed remote
    /// before pausing any unresolved offer.
    fn settle_held(&self, redeemer: &Redeemer, id: Uuid, standing: Option<&Standing>) -> bool {
        let settle = |offer: &mut Option<StoredHeldOffer>| match (standing, offer.as_mut()) {
            (Some(standing), Some(offer)) => offer.standing = standing.clone(),
            (Some(_), None) => {}
            (None, _) => *offer = None,
        };
        self.settle_held_with(redeemer, id, |slot| {
            settle(slot);
            true
        })
    }

    fn settle_held_with(
        &self,
        redeemer: &Redeemer,
        id: Uuid,
        settle: impl Fn(&mut Option<StoredHeldOffer>) -> bool,
    ) -> bool {
        match self.change_held(redeemer, id, &settle) {
            Ok(stood) => stood.unwrap_or(false),
            Err(failure) => {
                tracing::warn!(
                    "could not store how a redemption ended: {}",
                    failure.message
                );
                let stood = self
                    .offering
                    .peers
                    .write()
                    .iter_mut()
                    .find(|peer| peer.offer.as_ref().is_some_and(|offer| offer.id == id))
                    .is_some_and(|peer| settle(&mut peer.offer));
                self.offers_changed(redeemer);
                stood
            }
        }
    }

    /// The offer `id` came to nothing, as `why` says, for a reader to be told.
    fn not_redeemed(&self, redeemer: &Redeemer, id: Uuid, why: RedemptionFailure) -> OfferAnswer {
        self.came_to_nothing(id);
        self.note_held_up(redeemer, id, OfferHeldUp::RedemptionFailed { why });
        OfferAnswer::NotFormed
    }
}

impl ServingController {
    /// The offers as this Server tells its Clients.
    pub(crate) fn offers(&self) -> watch::Receiver<PairBackOffers> {
        self.pair_back.offers()
    }

    /// This Server's user withdraws its offer `id`, as
    /// [`PairBack::withdraw_offer`] says.
    pub(crate) fn withdraw_offer(&self, id: Uuid) -> std::result::Result<(), PairingFailure> {
        self.pair_back.withdraw_offer(&self.redeemer, id)
    }

    /// This Server's user answers its offer `id`, as [`PairBack::answer_offer`]
    /// says.
    pub(crate) fn answer_offer(
        &self,
        id: Uuid,
        answer: AnswerOfferRequest,
    ) -> std::result::Result<(), PairingFailure> {
        self.pair_back.answer_offer(&self.redeemer, id, answer)
    }

    /// Gives the Client run `claimant` the Notice of the offer `id`, as
    /// [`PairBack::claim_offer_notice`] says.
    pub(crate) fn claim_offer_notice(
        &self,
        id: Uuid,
        claimant: Uuid,
    ) -> std::result::Result<bool, PairingFailure> {
        self.pair_back
            .claim_offer_notice(&self.redeemer, id, claimant)
    }
}

/// What `failure` comes to as a [`RedemptionFailure`], in this Server's own terms. Each says what this
/// Server judged for itself. What the other machine said, code and all, is a
/// refusal and no more, since a code of its choosing could send a reader to
/// log in somewhere or round a rename for nothing.
fn redemption_failure_of(failure: &PairingFailure) -> RedemptionFailure {
    if failure.said_by_the_other {
        return RedemptionFailure::Refused;
    }
    match failure.code {
        SessionErrorCode::PairingConnectionFailed => RedemptionFailure::NotReached,
        SessionErrorCode::PairingOutcomeUnknown => RedemptionFailure::OutcomeUnknown,
        SessionErrorCode::RelayLoginNeeded => RedemptionFailure::RelayLoginNeeded,
        SessionErrorCode::RelayDifferentAccounts => RedemptionFailure::RelayAccountsDiffer,
        SessionErrorCode::RelayCapReached => RedemptionFailure::RelayFull,
        SessionErrorCode::PairingAuthenticationFailed => RedemptionFailure::WrongKey,
        SessionErrorCode::RemoteNameConflict | SessionErrorCode::InvalidRemoteName => {
            RedemptionFailure::NameTaken
        }
        SessionErrorCode::InvalidInvite
        | SessionErrorCode::InvalidInviteWays
        | SessionErrorCode::UnsupportedInviteVersion => RedemptionFailure::Malformed,
        _ => RedemptionFailure::Refused,
    }
}

/// What came of saying something to the Remote.
enum Spoken {
    Answered(OfferAnswer),
    /// It refused this Server's key: this Pairing has ended.
    Refused,
    /// No answer that says anything came back.
    Unheard,
}

/// What a Peer says of its own offer, over the Pairing: authenticated by the
/// key its connection proved, and about nothing else.
pub(super) async fn take_offer_word(
    State(state): State<ServingState>,
    ConnectInfo(connection): ConnectInfo<ServingConnectionInfo>,
    headers: HeaderMap,
    Json(word): Json<OfferWord>,
) -> Response {
    let Some((pin, id)) = connection.peer_pin.and_then(|pin| {
        let id = state.controller.enrolled_peer(pin)?.fingerprint;
        Some((pin, id))
    }) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(refusal) = state.controller.peer_speaks(&id, &headers) {
        return failure_response(refusal);
    }
    Json(
        state
            .controller
            .pair_back
            .take_word(&state.controller.redeemer, pin, word)
            .await,
    )
    .into_response()
}

pub(super) fn recover_offers(
    data_dir: &std::path::Path,
    peers: &mut [StoredPeer],
    redeemer: &Redeemer,
) -> anyhow::Result<()> {
    let mut changed_peers = false;
    for peer in peers.iter_mut() {
        let Some(offer) = peer.offer.as_mut() else {
            continue;
        };
        if redeemer.holds_remote_of(peer.pin) {
            peer.offer = None;
        } else {
            match &offer.standing {
                Standing::Redeeming { name, .. } => {
                    offer.standing = Standing::Paused {
                        name: name.clone(),
                        reason: OfferHeldUp::RedemptionFailed {
                            why: RedemptionFailure::OutcomeUnknown,
                        },
                    };
                }
                Standing::Accepted { .. }
                    if offer
                        .approved
                        .as_ref()
                        .and_then(crate::protocol::StatedGrant::reviewed_grant)
                        .is_none() =>
                {
                    offer.standing = Standing::Waiting;
                    offer.notice = Notice::Untold;
                }
                _ => continue,
            }
        }
        changed_peers = true;
    }
    if changed_peers {
        write_private_json(&data_dir.join(PEERS_FILE), &peers)?;
    }
    Ok(())
}

/// The name a Remote is offered under for the Peer named `peer`, fingerprinted
/// `id`: what can be shown of it, where that could name a Remote and none does,
/// told apart by its fingerprint where one does.
fn offered_remote_name(peer: &str, id: &str, taken: &[String]) -> String {
    let free = |name: &str| !taken.iter().any(|taken| taken == name);
    let name = shown(peer, MAX_PEER_NAME_CHARS);
    let name = if validate_remote_name(&name).is_ok() {
        name
    } else {
        format!("peer {}", short_fingerprint(id))
    };
    if free(&name) {
        return name;
    }
    for prefix in fingerprint_prefixes(id) {
        let told_apart = format!("{name} ({prefix})");
        if free(&told_apart) {
            return told_apart;
        }
    }
    format!(
        "{name} ({})",
        URL_SAFE_NO_PAD.encode(new_token().as_bytes())
    )
}

fn offer_not_found() -> PairingFailure {
    PairingFailure::new(
        SessionErrorCode::OfferNotFound,
        "That offer to pair back no longer stands",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::IssueInviteRequest;
    use shaman_pairing::parse_invite;

    fn made(id: u128, withdrawn: bool) -> StoredMadeOffer {
        StoredMadeOffer {
            id: Uuid::from_u128(id),
            made_at: SessionTimestamp(0),
            withdrawn,
            grant: None,
            network_sharing: None,
            reviewed: false,
        }
    }

    fn told(id: u128, accepted: bool) -> Option<ToldOffer> {
        Some(ToldOffer {
            id: Uuid::from_u128(id),
            accepted,
        })
    }

    const SECOND: tokio::time::Duration = tokio::time::Duration::from_secs(1);

    /// A Server under `data`, for a test to hold of its own. Its redeemer
    /// gives up on a connection whose Serving Server refused its key, which
    /// a TLS 1.3 client learns only as HTTP/2 fails to begin, well within a
    /// test.
    fn server(data: &tempfile::TempDir) -> ServingController {
        ServingController::new(
            IdentityKey::new(data.path()),
            |identity| {
                Redeemer::new(
                    data.path(),
                    crate::pairing::PairingProtocol::CURRENT,
                    identity,
                    crate::pairing::RedeemerTimings {
                        handshake_timeout: tokio::time::Duration::from_millis(500),
                        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
                        ..crate::pairing::RedeemerTimings::default()
                    },
                )
            },
            60 * SECOND,
            "http://127.0.0.1:9".to_owned(),
            "token".to_owned(),
        )
        .unwrap()
    }

    /// Has `server` Serve on a loopback port of the system's choosing.
    async fn serving(server: &ServingController) -> Way {
        server
            .adopt(crate::protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
                ..Default::default()
            })
            .await
            .unwrap();
        Way::Direct(server.address().unwrap())
    }

    /// Records on `server` that it offered to pair back to the Server whose
    /// pin is `pin`, answering the offer's id.
    fn offered_to(server: &ServingController, pin: Fingerprint) -> Uuid {
        let id = Uuid::new_v4();
        let stored = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "b".to_owned(),
                fingerprint: pin.to_hex(),
                ways: Vec::new(),
                status: crate::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: pin,
            answered: Vec::new(),
            generation: 0,
            offer: Some(StoredMadeOffer {
                id,
                made_at: SessionTimestamp(0),
                withdrawn: false,
                grant: None,
                network_sharing: None,
                reviewed: false,
            }),
            uncommitted: false,
            direct_ways: Default::default(),
        };
        server
            .redeemer()
            .change_remotes(|remotes| {
                remotes.push(stored);
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        id
    }

    fn redeeming(invite: &InviteText) -> RedeemInviteRequest {
        RedeemInviteRequest {
            invite: invite.clone(),
            name: Some("a".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        }
    }

    fn review(server: &ServingController) -> crate::protocol::InboundReview {
        crate::protocol::InboundReview::capture(
            &server.list_peers(),
            &server.offers().borrow(),
            &server.invite_standing().borrow(),
        )
    }

    #[tokio::test]
    async fn bulk_removal_rechecks_issuance_and_withdraws_even_offline_after_restart() {
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let [a, b] = [&dirs[0], &dirs[1]].map(server);
        let way = serving(&a).await;
        let pin = b.identity_key().fingerprint_pin().await.unwrap();
        let id = offered_to(&a, pin);
        let before = review(&a);
        let (_, private) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), pin, id, std::slice::from_ref(&way))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert!(a.remove_reviewed_peers(Some(&before)).is_err());
        let ordinary = a
            .issue_invite(IssueInviteRequest::offering(vec![way.clone()]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let current = review(&a);
        assert_eq!(current.bound.len(), 1);
        assert_eq!(current.offers.made.len(), 1);
        let removed = a
            .remove_reviewed_peers(Some(&current))
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(removed.removed, 0);
        assert!(removed.invite_discarded);
        assert!(review(&a).is_empty());
        for invite in [&ordinary.invite, &private] {
            assert!(b.redeemer().redeem_invite(redeeming(invite)).await.is_err());
        }
        assert!(
            a.pair_back
                .issue_bound_invite(a.redeemer(), pin, id, std::slice::from_ref(&way))
                .await
                .is_err()
        );
        a.shutdown().await;
        drop(a);
        let restarted = server(&dirs[0]);
        assert!(
            restarted
                .redeemer()
                .records()
                .iter()
                .any(|r| r.server_pin == pin && r.offer.as_ref().is_some_and(|o| o.withdrawn))
        );
        assert!(
            restarted
                .pair_back
                .issue_bound_invite(restarted.redeemer(), pin, id, &[way])
                .await
                .is_err()
        );
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn bulk_removal_rolls_back_withdrawal_if_peer_storage_fails() {
        let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let [a, b, c] = [&dirs[0], &dirs[1], &dirs[2]].map(server);
        let way = serving(&a).await;
        let issued = a
            .issue_invite(IssueInviteRequest::offering(vec![way.clone()]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        b.redeemer()
            .redeem_invite(redeeming(&issued.invite))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let pin = c.identity_key().fingerprint_pin().await.unwrap();
        let id = offered_to(&a, pin);
        a.issue_invite(IssueInviteRequest::offering(vec![way]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let before = review(&a);
        let file = dirs[0].path().join(super::super::PEERS_FILE);
        let saved = file.with_extension("saved");
        std::fs::rename(&file, &saved).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(a.remove_reviewed_peers(Some(&before)).is_err());
        assert_eq!(review(&a), before);
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(saved, file).unwrap();
        a.shutdown().await;
        drop(a);
        let restarted = server(&dirs[0]);
        assert_eq!(restarted.list_peers().len(), 1);
        assert!(
            restarted
                .redeemer()
                .offers_made_to(pin)
                .iter()
                .any(|o| o.id == id && !o.withdrawn)
        );
        restarted.shutdown().await;
    }

    /// Shared controllable `InterfaceScanner` for pair-back tests.
    struct TestInterfaceScanner(StdMutex<Vec<super::super::direct_addresses::InterfaceAddress>>);

    impl TestInterfaceScanner {
        fn new(initial: Vec<super::super::direct_addresses::InterfaceAddress>) -> Arc<Self> {
            Arc::new(Self(StdMutex::new(initial)))
        }

        fn set(&self, next: Vec<super::super::direct_addresses::InterfaceAddress>) {
            *self.0.lock().unwrap() = next;
        }
    }

    impl super::super::direct_addresses::InterfaceScanner for TestInterfaceScanner {
        fn scan(
            &self,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = std::io::Result<
                            Vec<super::super::direct_addresses::InterfaceAddress>,
                        >,
                    > + Send
                    + 'static,
            >,
        > {
            let snapshot = self.0.lock().unwrap().clone();
            Box::pin(async move { Ok(snapshot) })
        }
    }

    /// Relays that say the one Relay is Served through and join nothing.
    struct OneRelay;

    impl crate::pairing::RelayWays for OneRelay {
        fn served_through(&self, relay: &str) -> Option<String> {
            Some(relay.to_owned())
        }

        fn chosen(&self, _relay: &str) -> bool {
            true
        }

        fn join(
            &self,
            _relay: String,
            _server: Fingerprint,
            _wanted: crate::pairing::Wanted,
        ) -> crate::pairing::RelayJoin {
            Box::pin(async { Err(std::io::Error::other("this Relay joins nothing")) })
        }
    }

    /// The token bound to one pin is spent by that pin alone, proven by the
    /// unsigned client leaf: a pin it does not name is refused without burning
    /// it, an unknown one in the TLS handshake and an enrolled one at enrollment.
    #[tokio::test]
    async fn a_bound_token_is_refused_from_any_other_key_and_is_not_burned_by_the_try() {
        let dirs = [(); 4].map(|()| tempfile::tempdir().unwrap());
        let [a, b, stranger, peer] = [&dirs[0], &dirs[1], &dirs[2], &dirs[3]].map(server);
        let way = serving(&a).await;
        let b_pin = b.identity_key().fingerprint_pin().await.unwrap();
        let id = offered_to(&a, b_pin);

        // Another identity, already this Server's Peer, passes the handshake.
        let shown = a
            .issue_invite(IssueInviteRequest::offering(vec![way.clone()]))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        peer.redeemer()
            .redeem_invite(redeeming(&shown.invite))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));

        let a_pin = a.identity_key().fingerprint_pin().await.unwrap();
        let (_, bound) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), b_pin, id, std::slice::from_ref(&way))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(parse_invite(&bound).ok().unwrap().server_pin, a_pin);
        assert!(
            !format!(
                "{:?}",
                OfferWord::Invite {
                    id,
                    invite: bound.clone()
                }
            )
            .contains(&bound.0),
            "what carries it says nothing of it in Debug"
        );

        for (trying, code) in [
            (&stranger, SessionErrorCode::PairingConnectionFailed),
            (&peer, SessionErrorCode::InviteSpent),
        ] {
            let mut asking = redeeming(&bound);
            asking.name = Some("elsewhere".to_owned());
            let refused = trying.redeemer().redeem_invite(asking).await.err().unwrap();
            assert_eq!(refused.code, code, "{}", refused.message);
        }
        assert_eq!(
            a.list_peers().len(),
            1,
            "the one enrolled by /serve's Invite"
        );

        b.redeemer()
            .redeem_invite(redeeming(&bound))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(a.list_peers().len(), 2, "its own key spends it");
        let spent = b
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                name: Some("again".to_owned()),
                ..redeeming(&bound)
            })
            .await
            .err()
            .unwrap();
        assert_eq!(spent.code, SessionErrorCode::InviteSpent);

        a.shutdown().await;
    }

    #[tokio::test]
    async fn invite_cancellation_and_shutdown_abort_attached_delivery() {
        use shaman_pairing::pq::interactive::{DesktopCloseReason, DesktopUiState};
        let dir = tempfile::tempdir().unwrap();
        let a = server(&dir);
        serving(&a).await;
        a.reach_relays_through(std::sync::Arc::new(OneRelay));
        a.set_interactive_pairing(true);
        let bridge = crate::serving::pq_interactive::InteractivePairingBridge::live(
            a.clone(),
            a.subscribe_interactive_pairing(),
        );
        let relay = "https://relay.example.com";
        for stop in [false, true] {
            let invite = a
                .issue_invite(IssueInviteRequest::offering(vec![Way::Relay(relay.into())]))
                .await
                .unwrap_or_else(|e| panic!("{}", e.message));
            let handle = bridge
                .open_desktop(
                    shaman_protocol::interactive_pairing::OpenInteractiveDesktopRequest {
                        owner_id: uuid::Uuid::new_v4(),
                        invite: invite.invite,
                        offered_relays: vec![relay.into()],
                    },
                )
                .await
                .expect("open delivery");
            let mut state = handle.subscribe_state();
            if stop {
                a.shutdown().await;
            } else {
                assert!(a.end_invite(invite.serial));
            }
            tokio::time::timeout(
                tokio::time::Duration::from_millis(500),
                state.wait_for(|s| {
                    matches!(
                        s,
                        DesktopUiState::Closed {
                            reason: DesktopCloseReason::InviteInvalidated
                        }
                    )
                }),
            )
            .await
            .expect("delivery ends")
            .unwrap();
        }
    }

    #[tokio::test]
    async fn late_invite_expiry_cannot_cancel_or_replace_a_successor() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = server(&dir);
        let way = serving(&a).await;
        tokio::time::pause();
        a.invite_ttl = tokio::time::Duration::from_millis(10);
        let mut request = IssueInviteRequest::offering(vec![way]);
        let first = a
            .issue_invite(request.clone())
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        a.invite_ttl = tokio::time::Duration::from_millis(100);
        request.reviewed_invite = Some(first.serial);
        let next = a
            .issue_invite(request.clone())
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        tokio::time::advance(tokio::time::Duration::from_millis(11)).await;
        tokio::task::yield_now().await;
        assert!(a.invite_standing().borrow().is_standing());
        // The deadline passed before the scheduled task got a turn.
        a.invites
            .lock()
            .unwrap()
            .issued
            .last_mut()
            .unwrap()
            .expires_at = tokio::time::Instant::now();
        assert!(!a.end_invite(next.serial));
        request.reviewed_invite = Some(next.serial);
        assert!(a.issue_invite(request).await.is_err());
        assert_eq!(
            a.invite_standing().borrow().state,
            crate::protocol::InviteState::Expired
        );
        a.shutdown().await;
    }

    /// A bound token stands outside superseding, whichever comes first.
    #[tokio::test]
    async fn a_bound_token_neither_supersedes_an_invite_nor_is_superseded_by_one() {
        let dirs = [(); 4].map(|()| tempfile::tempdir().unwrap());
        let [a, b, earlier_holder, later_holder] =
            [&dirs[0], &dirs[1], &dirs[2], &dirs[3]].map(server);
        let way = serving(&a).await;
        a.reach_relays_through(std::sync::Arc::new(OneRelay));
        let b_pin = b.identity_key().fingerprint_pin().await.unwrap();
        let id = offered_to(&a, b_pin);
        let offering = |way: &Way| {
            IssueInviteRequest::offering(vec![
                way.clone(),
                Way::Relay("https://relay.example.com".to_owned()),
            ])
        };

        let earlier = a
            .issue_invite(offering(&way))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let invite_standing = a.invite_standing().borrow().clone();
        let (_, first) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), b_pin, id, std::slice::from_ref(&way))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let mut after = a.invite_standing().borrow().clone();
        let private = std::mem::take(&mut after.bound);
        assert_eq!(private.len(), 1);
        assert_eq!(private[0].fingerprint, b_pin.to_hex());
        assert_eq!(after, invite_standing, "the public invite is unchanged");

        let mut by_earlier = redeeming(&earlier.invite);
        by_earlier.ways = vec![
            way.clone(),
            Way::Relay("https://relay.example.com".to_owned()),
        ];
        earlier_holder
            .redeemer()
            .redeem_invite(by_earlier)
            .await
            .unwrap_or_else(|failure| panic!("/serve's Invite stays good: {}", failure.message));

        // Ending the ordinary invite cannot retire the private token or a replacement.
        let ending = a
            .issue_invite(IssueInviteRequest::offering(vec![way.clone()]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert!(!a.end_invite(earlier.serial));
        assert!(a.end_invite(ending.serial));
        assert!(!a.end_invite(ending.serial));
        assert!(
            later_holder
                .redeemer()
                .redeem_invite(redeeming(&ending.invite))
                .await
                .is_err()
        );

        // A later /serve Invite leaves it good.
        let later = a
            .issue_invite(IssueInviteRequest::offering(vec![way.clone()]))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let live = a.invite_standing().borrow().live.clone();
        assert_eq!(live.as_ref().unwrap().ways, later.ways);
        b.redeemer()
            .redeem_invite(redeeming(&first))
            .await
            .unwrap_or_else(|failure| panic!("it survives a later Invite: {}", failure.message));
        assert_eq!(
            *a.invite_standing().borrow(),
            crate::protocol::InviteStanding {
                bound: vec![],
                serial: later.serial,
                state: crate::protocol::InviteState::Standing,
                live,
                redeemed_by: None,
            },
            "and spending it says nothing of the Invite shown"
        );
        later_holder
            .redeemer()
            .redeem_invite(redeeming(&later.invite))
            .await
            .unwrap_or_else(|failure| {
                panic!("and spending it leaves that good: {}", failure.message)
            });

        a.shutdown().await;
    }

    /// At most one is alive for a pin, it dies by its time, and a withdrawal
    /// ends it and any more.
    #[tokio::test]
    async fn a_bound_token_is_alone_short_lived_and_ended_by_a_withdrawal() {
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let [a, b] = [&dirs[0], &dirs[1]].map(server);
        let a = a.with_pair_back_timings(tokio::time::Duration::from_millis(1), SECOND);
        let way = serving(&a).await;
        let b_pin = b.identity_key().fingerprint_pin().await.unwrap();
        let id = offered_to(&a, b_pin);

        let (_, dead) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), b_pin, id, std::slice::from_ref(&way))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        let expired = b
            .redeemer()
            .redeem_invite(redeeming(&dead))
            .await
            .err()
            .unwrap();
        assert_eq!(expired.code, SessionErrorCode::InviteExpired);

        let a = a.with_pair_back_timings(60 * SECOND, SECOND);
        let (_, superseded) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), b_pin, id, std::slice::from_ref(&way))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let (_, last) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), b_pin, id, std::slice::from_ref(&way))
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        assert_eq!(
            a.invites
                .lock()
                .unwrap()
                .issued
                .iter()
                .filter(|issued| issued.bound_to.is_some())
                .count(),
            1,
            "issuing another ends the last"
        );
        assert!(
            b.redeemer()
                .redeem_invite(redeeming(&superseded))
                .await
                .is_err()
        );

        a.withdraw_offer(id)
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        let refused = b
            .redeemer()
            .redeem_invite(redeeming(&last))
            .await
            .err()
            .unwrap();
        assert_eq!(
            refused.code,
            SessionErrorCode::PairingConnectionFailed,
            "{}",
            refused.message
        );
        assert!(
            a.pair_back
                .issue_bound_invite(a.redeemer(), b_pin, id, std::slice::from_ref(&way))
                .await
                .is_err(),
            "nothing more is issued for it"
        );

        a.shutdown().await;
    }

    #[tokio::test]
    async fn upgrade_preserves_waiting_requires_review_and_never_replays_interrupted_offers() {
        use serde_json::json;
        let peer = shaman_pairing::EnrollmentStandIn::start("desk").await;
        let pin = peer.pin();
        let (_, invite) = peer.issue_invite(vec![Way::Direct(peer.primary_addr())]);
        let claimant = Uuid::new_v4();
        let unrelated = Fingerprint::from_bytes([0xbb; 32]);
        let original = crate::protocol::PeerGrantPreset::Observe.grant();
        let check_access = |server: &ServingController| {
            let peers = server.list_peers();
            assert_eq!(peers.len(), 1);
            assert_eq!(peers[0].fingerprint, pin.to_hex());
            assert_eq!(peers[0].grant.grant(), Some(original.clone()));
            assert!(server.redeemer().holds_remote_of(unrelated));
            assert!(!server.redeemer().holds_remote_of(pin));
        };
        let accepted = json!({"accepted":{"name":"desk"}});
        for (standing, approved, claimed) in [
            (json!("waiting"), json!(null), false),
            (json!("waiting"), json!(null), true),
            (accepted.clone(), json!(null), false),
            (
                accepted.clone(),
                json!({"capabilities":["sessions:read"]}),
                false,
            ),
            (
                accepted.clone(),
                json!({"posture_ceiling":"routine"}),
                false,
            ),
            (
                accepted.clone(),
                json!({"capabilities":["future"],"posture_ceiling":"routine"}),
                false,
            ),
            (
                accepted.clone(),
                json!({"capabilities":["sessions:read"],"posture_ceiling":"future"}),
                false,
            ),
            (
                accepted,
                json!({"capabilities":["sessions:read","sessions:read"],"posture_ceiling":"routine"}),
                false,
            ),
            (json!({"redeeming":{"name":"desk"}}), json!(null), false),
        ] {
            let paused = standing.get("redeeming").is_some();
            let data = tempfile::tempdir().unwrap();
            let id = Uuid::new_v4();
            let file = data.path().join(PEERS_FILE);
            let notice = if claimed {
                json!({"given":claimant})
            } else if standing == "waiting" {
                json!("untold")
            } else {
                json!("passed")
            };
            let mut fixture = json!([{"id":pin.to_hex(),"pin":pin.to_hex(),"name":"desk",
                "capabilities":original.capabilities(), "posture_ceiling":original.posture_ceiling(),
                "offer":{"id":id,"made_at":0,"standing":standing,"notice":notice}}]);
            if !approved.is_null() {
                fixture[0]["offer"]["approved"] = approved;
            }
            std::fs::write(&file, fixture.to_string()).unwrap();
            let remotes = json!([{"name":"other","fingerprint":unrelated.to_hex(),"ways":[],"status":"available","server_pin":unrelated.to_hex()}]);
            std::fs::write(data.path().join("remotes.json"), remotes.to_string()).unwrap();
            for _ in 0..2 {
                let started = server(&data);
                check_access(&started);
                let offers = started.offers().borrow().clone();
                assert_eq!(offers.held[0].id, id);
                assert_eq!(offers.held[0].notice, !paused && !claimed);
                assert_eq!(offers.held[0].is_paused(), paused);
                if claimed {
                    assert!(matches!(
                        started.claim_offer_notice(id, Uuid::new_v4()),
                        Ok(false)
                    ));
                    assert!(matches!(started.claim_offer_notice(id, claimant), Ok(true)));
                }
                assert!(!started.pair_back.told_offer(pin).unwrap().accepted);
                let answer = started
                    .pair_back
                    .take_word(
                        started.redeemer(),
                        pin,
                        OfferWord::Invite {
                            id,
                            invite: invite.clone().into(),
                        },
                    )
                    .await;
                assert_eq!(answer, OfferAnswer::NotAccepted);
                assert_eq!(peer.commits(), 0);
                started.shutdown().await;
            }
            let started = server(&data);
            let accepted = started.answer_offer(
                id,
                AnswerOfferRequest::Accept {
                    name: "desk".into(),
                    network_sharing: None,
                },
            );
            if paused {
                let refusal = accepted.unwrap_err();
                assert_eq!(refusal.code, SessionErrorCode::PairBackNotOfferable);
                assert!(
                    refusal.message.contains("paused") && refusal.message.contains("Check pairing")
                );
                let expected = started.offers().borrow().held[0]
                    .answer
                    .as_ref()
                    .unwrap()
                    .name
                    .clone();
                started
                    .answer_offer(id, AnswerOfferRequest::Cancel { expected })
                    .unwrap_or_else(|e| panic!("{}", e.message));
                check_access(&started);
            } else {
                accepted.unwrap_or_else(|e| panic!("{}", e.message));
            }
            started.shutdown().await;
            let reopened = server(&data);
            check_access(&reopened);
            if paused {
                assert!(reopened.pair_back.told_offer(pin).is_none());
            } else {
                assert!(reopened.pair_back.told_offer(pin).unwrap().accepted);
                let stored = super::super::read_peers(&file).unwrap();
                assert_eq!(
                    stored[0].offer.as_ref().unwrap().approved,
                    Some(
                        crate::protocol::PeerGrantPreset::Operate
                            .unreviewed_grant()
                            .into()
                    )
                );
            }
            reopened.shutdown().await;
        }
    }

    #[tokio::test]
    async fn upgrading_made_offers_only_issues_for_exact_terms_or_legacy_private_access() {
        use crate::protocol::{StatedGrant, pair_back_terms};
        let private = StatedGrant::from(pair_back_terms(false));
        let partial = StatedGrant {
            posture_ceiling: None,
            ..private.clone()
        };
        for (reviewed, grant, sharing, allowed) in [
            (false, None, None, true),
            (false, Some(pair_back_terms(true).into()), None, false),
            (true, None, Some(false), false),
            (
                true,
                Some(crate::protocol::PeerGrantPreset::Full.grant().into()),
                Some(false),
                false,
            ),
            (true, Some(pair_back_terms(true).into()), Some(true), true),
            (true, Some(partial), Some(false), false),
            (true, Some(private.clone()), None, false),
            (true, Some(private), Some(false), true),
        ] {
            let data = tempfile::tempdir().unwrap();
            let pin = Fingerprint::from_bytes([0xbb; 32]);
            let mut offer = made(1, false);
            offer.reviewed = reviewed;
            offer.grant = grant;
            offer.network_sharing = sharing;
            let records = serde_json::json!([{"name":"desk","fingerprint":pin.to_hex(),"ways":[],"status":"available","server_pin":pin.to_hex(),"offer":offer}]);
            std::fs::write(data.path().join("remotes.json"), records.to_string()).unwrap();
            let started = server(&data);
            let way = serving(&started).await;
            let result = started
                .pair_back
                .issue_bound_invite(started.redeemer(), pin, offer.id, &[way])
                .await;
            assert_eq!(result.is_ok(), allowed, "{offer:?}");
            assert!(started.redeemer().holds_remote_of(pin));
            PairBack::finish_delivery(started.redeemer(), pin, Uuid::new_v4());
            assert_eq!(started.redeemer().offers_made_to(pin), vec![offer]);
            started.shutdown().await;
        }
    }

    #[tokio::test]
    async fn a_committed_reverse_remote_survives_interrupted_offer_cleanup() {
        let data = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let pin_a = Fingerprint::from_bytes([0xaa; 32]).to_hex();
        let pin_b = Fingerprint::from_bytes([0xbb; 32]).to_hex();
        let peers = serde_json::json!([{
            "id": pin_a,
            "pin": pin_a,
            "name": "a",
            "offer": {
                "id": id,
                "made_at": 0,
                "standing": { "redeeming": { "name": "a" } },
                "notice": "passed",
            },
        }]);
        let remotes = serde_json::json!([
            {
                "name": "a",
                "fingerprint": pin_a,
                "ways": [],
                "status": "available",
                "server_pin": pin_a,
            },
            {
                "name": "other",
                "fingerprint": pin_b,
                "ways": [],
                "status": "available",
                "server_pin": pin_b,
            },
        ]);
        std::fs::write(data.path().join(PEERS_FILE), peers.to_string()).unwrap();
        std::fs::write(data.path().join("remotes.json"), remotes.to_string()).unwrap();

        let started = server(&data);

        assert_eq!(
            started
                .redeemer()
                .list_remotes()
                .iter()
                .map(|remote| remote.name.clone())
                .collect::<Vec<_>>(),
            ["a", "other"],
            "both committed relationships survive"
        );
        let offers = started.offers().borrow().clone();
        assert!(offers.held.is_empty());
    }

    #[test]
    fn what_is_settled_of_an_offer_follows_from_what_each_side_holds() {
        assert_eq!(settling(&[], &[], None), Settle::Nothing);
        assert_eq!(
            settling(&[made(1, false)], &[], None),
            Settle::Sweep { keep: None },
            "the other side holds none: declined, formed, or ended there"
        );
        assert_eq!(
            settling(&[], &[made(1, false)], None),
            Settle::Nothing,
            "an in-flight uncommitted offer is not swept before Commit finishes"
        );
        assert_eq!(
            settling(&[made(1, true)], &[], None),
            Settle::Sweep { keep: None },
            "a withdrawal needs no saying once the other side holds nothing"
        );
        assert_eq!(
            settling(&[], &[], told(1, false)),
            Settle::SayWithdrawn {
                id: Uuid::from_u128(1)
            },
            "the other side holds one this side knows nothing of"
        );
        assert_eq!(
            settling(&[made(1, false)], &[], told(2, true)),
            Settle::SayWithdrawn {
                id: Uuid::from_u128(2)
            },
            "no acceptance of another offer issues anything for this one"
        );
        assert_eq!(
            settling(&[made(1, false)], &[made(2, false)], told(2, false)),
            Settle::Nothing,
            "an offer announced by the server before its Commit reply arrives is recognized and \
             not withdrawn"
        );
        assert_eq!(
            settling(&[made(1, false)], &[made(2, false)], told(2, true)),
            Settle::WaitInFlight,
            "an already-accepted in-flight offer waits for Commit rather than being withdrawn"
        );
        assert_eq!(
            settling(&[made(1, false)], &[], told(1, false)),
            Settle::Nothing
        );
        assert_eq!(
            settling(&[made(1, false)], &[], told(1, true)),
            Settle::Meet {
                id: Uuid::from_u128(1)
            }
        );
        assert_eq!(
            settling(&[made(1, true)], &[], told(1, true)),
            Settle::SayWithdrawn {
                id: Uuid::from_u128(1)
            },
            "a withdrawal stands over an acceptance, whichever came first"
        );
        assert_eq!(
            settling(&[made(1, false), made(2, false)], &[], told(2, true)),
            Settle::Sweep {
                keep: Some(Uuid::from_u128(2))
            },
            "only the offer the other side holds stands"
        );
    }

    #[tokio::test]
    async fn pair_back_offerable_ways_uses_shared_live_listener_direct_addresses() {
        use std::sync::Arc;

        struct StaticScanner(Vec<super::super::InterfaceAddress>);
        impl super::super::InterfaceScanner for StaticScanner {
            fn scan(
                &self,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = std::io::Result<Vec<super::super::InterfaceAddress>>,
                        > + Send
                        + 'static,
                >,
            > {
                let list = self.0.clone();
                Box::pin(async move { Ok(list) })
            }
        }

        let data = tempfile::tempdir().unwrap();
        let scanner = Arc::new(StaticScanner(vec![
            super::super::InterfaceAddress {
                name: "en0".to_owned(),
                ip: "192.168.1.20".parse().unwrap(),
                is_up: true,
                scope_id: Some(1),
            },
            super::super::InterfaceAddress {
                name: "en0".to_owned(),
                ip: "fe80::1".parse().unwrap(),
                is_up: true,
                scope_id: Some(1),
            },
            super::super::InterfaceAddress {
                name: "en0".to_owned(),
                ip: "169.254.1.2".parse().unwrap(),
                is_up: true,
                scope_id: Some(1),
            },
            super::super::InterfaceAddress {
                name: "en0".to_owned(),
                ip: "2001:db8::1".parse().unwrap(),
                is_up: true,
                scope_id: Some(1),
            },
        ]));
        let controller = server(&data).with_direct_address_scanner(scanner);
        controller
            .adopt(crate::protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: std::net::Ipv4Addr::UNSPECIFIED.into(),
                relays: Vec::new(),
                ..Default::default()
            })
            .await
            .unwrap();
        let bound_port = controller.address().unwrap().port();
        assert_ne!(bound_port, 0);

        let expected = vec![Way::Direct(std::net::SocketAddr::new(
            "192.168.1.20".parse().unwrap(),
            bound_port,
        ))];
        assert_eq!(
            controller.offered_direct_ways().unwrap(),
            expected,
            "IPv4 wildcard offers only eligible IPv4 at actual bound port"
        );
        assert_eq!(
            shaman_pairing::invite_v2::project_staged_ways(
                &controller
                    .pair_back
                    .staged_offerable_ways(false, &[])
                    .unwrap()
                    .ways
            ),
            expected,
            "pair-back uses the exact same live direct addresses as picker and CLI"
        );
        controller.shutdown().await;
    }

    #[test]
    fn a_remote_is_offered_under_a_name_that_can_name_one_and_is_free() {
        let id = "abcdefghijklmnop";
        assert_eq!(offered_remote_name("laptop", id, &[]), "laptop");
        assert_eq!(
            offered_remote_name("laptop", id, &["laptop".to_owned()]),
            "laptop (abcdefgh)"
        );
        assert_eq!(
            offered_remote_name("everywhere", id, &[]),
            "peer abcdefgh",
            "that names every Server at once"
        );
        assert_eq!(
            offered_remote_name("\u{1b}[31m\u{200b}", id, &[]),
            "peer abcdefgh",
            "nothing of it could be shown"
        );
    }

    /// A Server restarted after stopping mid-Commit discards every provisional
    /// uncommitted remote and any provisional pair-back offer attached to it,
    /// while preserving previously committed pairings and resetting any
    /// interrupted redemption into a durable pause.
    #[tokio::test]
    async fn server_restart_discards_provisional_remote_and_pair_back_offer_preserving_previous() {
        let data = tempfile::tempdir().unwrap();
        let held_offer_id = Uuid::new_v4();
        let committed_offer_id = Uuid::new_v4();
        let provisional_offer_id = Uuid::new_v4();
        let pin_a = Fingerprint::from_bytes([0xaa; 32]).to_hex();
        let pin_b = Fingerprint::from_bytes([0xbb; 32]).to_hex();
        let pin_c = Fingerprint::from_bytes([0xcc; 32]).to_hex();

        let peers = serde_json::json!([{
            "id": pin_a,
            "pin": pin_a,
            "name": "peer-a",
            "offer": {
                "id": held_offer_id,
                "made_at": 0,
                "standing": { "redeeming": { "name": "pair-back-a" } },
                "notice": "passed",
            },
        }]);
        let remotes = serde_json::json!([
            {
                "name": "pair-back-a",
                "fingerprint": pin_a,
                "ways": [],
                "status": "available",
                "server_pin": pin_a,
                "uncommitted": true,
            },
            {
                "name": "existing-desk",
                "fingerprint": pin_b,
                "ways": [],
                "status": "available",
                "server_pin": pin_b,
                "offer": {
                    "id": committed_offer_id,
                    "made_at": 10,
                },
            },
            {
                "name": "provisional-replacement-desk",
                "fingerprint": pin_b,
                "ways": [],
                "status": "available",
                "server_pin": pin_b,
                "offer": {
                    "id": provisional_offer_id,
                    "made_at": 20,
                },
                "uncommitted": true,
            },
            {
                "name": "provisional-new",
                "fingerprint": pin_c,
                "ways": [],
                "status": "available",
                "server_pin": pin_c,
                "offer": {
                    "id": Uuid::new_v4(),
                    "made_at": 30,
                },
                "uncommitted": true,
            },
        ]);
        std::fs::write(data.path().join(PEERS_FILE), peers.to_string()).unwrap();
        std::fs::write(data.path().join("remotes.json"), remotes.to_string()).unwrap();

        let started = server(&data);

        assert_eq!(
            started
                .redeemer()
                .list_remotes()
                .iter()
                .map(|remote| remote.name.as_str())
                .collect::<Vec<_>>(),
            ["existing-desk"],
            "only the previously committed pairing survives restart"
        );
        let offers = started.offers().borrow().clone();
        assert_eq!(offers.held.len(), 1);
        assert_eq!(
            offers.held[0].answer.as_ref().unwrap().name,
            "pair-back-a",
            "interrupted offer keeps the reviewed name"
        );
        assert_eq!(offers.made.len(), 1);
        assert_eq!(
            offers.made[0].id, committed_offer_id,
            "only the committed pair-back offer survives; provisional offers are discarded"
        );
        let persisted = std::fs::read_to_string(data.path().join("remotes.json")).unwrap();
        assert!(
            !persisted.contains("uncommitted")
                && !persisted.contains("provisional-replacement-desk")
                && !persisted.contains("provisional-new"),
            "persisted remotes.json drops all provisional entries on startup: {persisted}"
        );
    }

    /// When `A` re-pairs with `B` carrying a pair-back offer while `A` already
    /// follows `B` over an existing pairing, `B` announces the new offer as
    /// soon as Commit lands — potentially before Commit's HTTP reply reaches
    /// `A` (while `A`'s replacement remote is still `uncommitted`). `A` must
    /// recognize the in-flight offer rather than sending `Withdrawn`, and once
    /// Commit finishes and `B` accepts, the offer must settle cleanly.
    #[tokio::test]
    async fn in_flight_pair_back_offer_announced_before_commit_reply_is_not_withdrawn() {
        let a_data = tempfile::tempdir().unwrap();
        let b_data = tempfile::tempdir().unwrap();
        let a = server(&a_data).offering_loopback(true);
        let b = server(&b_data).offering_loopback(true);
        let way_a = serving(&a).await;
        let way_b = serving(&b).await;

        // Initial pairing: A pairs with B (no pair-back offer yet).
        let first_invite = b
            .issue_invite(IssueInviteRequest::offering(vec![way_b.clone()]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        a.redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite: first_invite,
                name: Some("b".to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));

        let pin_a = a.identity().await.unwrap().fingerprint();
        let pin_b = b.identity().await.unwrap().fingerprint();

        // Probe B from A so A holds a live StrongClient to B.
        a.redeemer()
            .probe_remote("b")
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let client_to_b = a.redeemer().client_of("b").expect("live client to B");

        // Simulate the exact mid-Commit window of a re-pairing with pair_back:
        // A has persisted an uncommitted replacement remote with `new_offer_id`,
        // B has written `new_offer_id` on A's StoredPeer, and B announces
        // `ToldOffer { id: new_offer_id, accepted: false }` to A BEFORE A
        // receives the Commit reply.
        let new_offer_id = Uuid::new_v4();
        let provisional = StoredRemote {
            remote: Remote {
                edit_revision: Default::default(),
                name: "b-new".to_owned(),
                fingerprint: pin_b.to_hex(),
                ways: vec![way_b.clone()],
                status: crate::protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin: pin_b,
            answered: Vec::new(),
            generation: 99,
            offer: Some(StoredMadeOffer {
                id: new_offer_id,
                made_at: SessionTimestamp::now(),
                withdrawn: false,
                grant: None,
                network_sharing: None,
                reviewed: false,
            }),
            uncommitted: true,
            direct_ways: Default::default(),
        };
        a.redeemer()
            .change_remotes(|remotes| {
                remotes.push(provisional);
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));
        b.peers
            .change(|peers| {
                if let Some(peer) = peers.iter_mut().find(|p| p.pin == pin_a) {
                    peer.offer = Some(StoredHeldOffer::taken(new_offer_id));
                }
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Provisional offer stays hidden from UI listings while uncommitted.
        assert!(
            a.offers().borrow().made.is_empty(),
            "uncommitted offer must not be shown in UI before Commit lands"
        );

        // B's early telling arrives at A's PairBack while `uncommitted == true`.
        let existing_remote = a
            .redeemer()
            .stored_remote("b")
            .unwrap_or_else(|e| panic!("{}", e.message));
        let told = LastHeard {
            remote: existing_remote.clone(),
            client: Arc::downgrade(&client_to_b),
            offer: Some(ToldOffer {
                id: new_offer_id,
                accepted: false,
            }),
        };
        let settled = a
            .pair_back
            .settle_once(a.redeemer(), pin_b, &told, &client_to_b)
            .await;
        assert!(matches!(settled, Settled::Done));

        // B must STILL hold `new_offer_id` (A must NOT have sent Withdrawn!).
        assert_eq!(
            b.pair_back.told_offer(pin_a),
            Some(ToldOffer {
                id: new_offer_id,
                accepted: false,
            }),
            "in-flight offer announced before Commit reply must not be withdrawn"
        );

        // Once Commit completes (uncommitted -> false, replacing old remote) and
        // B accepts, settling meets the offer and forms the pair-back pairing.
        a.redeemer()
            .change_remotes(|remotes| {
                remotes.retain(|r| r.remote.name == "b-new");
                remotes[0].uncommitted = false;
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(a.offers().borrow().made.len(), 1);
        assert_eq!(a.offers().borrow().made[0].id, new_offer_id);

        b.answer_offer(
            new_offer_id,
            AnswerOfferRequest::Accept {
                name: "a".to_owned(),
                network_sharing: None,
            },
        )
        .unwrap_or_else(|e| panic!("{}", e.message));
        let committed_remote = a
            .redeemer()
            .stored_remote("b-new")
            .unwrap_or_else(|e| panic!("{}", e.message));
        let accepted_told = LastHeard {
            remote: committed_remote,
            client: Arc::downgrade(&client_to_b),
            offer: Some(ToldOffer {
                id: new_offer_id,
                accepted: true,
            }),
        };
        let _ = way_a;
        let met = a
            .pair_back
            .settle_once(a.redeemer(), pin_b, &accepted_told, &client_to_b)
            .await;
        assert!(matches!(met, Settled::Done));
        assert_eq!(
            b.redeemer()
                .list_remotes()
                .iter()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["a"],
            "offer settles cleanly and forms pair-back pairing"
        );
        a.shutdown().await;
        b.shutdown().await;
    }

    /// A lost Commit reply during bound pair-back redemption records
    /// `RedemptionFailure::OutcomeUnknown` (never `Refused`), submits Commit
    /// once across all ways, then pauses the offer across restarts.
    #[tokio::test]
    async fn pair_back_lost_commit_reply_reports_outcome_unknown_not_refused() {
        assert_eq!(
            redemption_failure_of(&shaman_pairing::enrollment_outcome_unknown()),
            RedemptionFailure::OutcomeUnknown
        );

        let b_data = tempfile::tempdir().unwrap();
        let b = server(&b_data);
        let peer_a = shaman_pairing::EnrollmentStandIn::start("peer-a").await;
        let pin_a = peer_a.pin();
        let offer_id = Uuid::new_v4();

        // Record peer_a on B with an accepted pair-back offer.
        b.peers
            .change(|peers| {
                peers.push(StoredPeer {
                    id: pin_a.to_hex(),
                    pin: pin_a,
                    name: "peer-a".to_owned(),
                    offer: Some(StoredHeldOffer {
                        id: offer_id,
                        made_at: SessionTimestamp::now(),
                        approved: Some(crate::protocol::PeerGrantPreset::Full.grant().into()),
                        standing: Standing::Accepted {
                            name: "peer-a".to_owned(),
                            network_sharing: None,
                        },
                        notice: Notice::Passed,
                        reviewed: None,
                    }),
                    arrived_via_wsl: false,
                    capabilities: crate::protocol::PeerGrantPreset::Operate
                        .grant()
                        .capabilities()
                        .to_vec(),
                    posture_ceiling: crate::protocol::PeerGrantPreset::Operate
                        .grant()
                        .posture_ceiling(),
                    paired_at: Some(SessionTimestamp::now()),
                    last_seen_at: Some(SessionTimestamp::now()),
                    identity: None,
                    network_sharing: Default::default(),
                    saved_grant: None,
                    grant_revision: crate::serving::new_grant_revision(),
                    grant_edits: 0,
                });
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));

        let ways = vec![
            Way::Direct(peer_a.primary_addr()),
            Way::Direct(peer_a.backup_addr()),
        ];
        let (_, encoded_invite) = peer_a.issue_invite(ways);
        peer_a.set_drop_reply_after_spend(true);

        let answer = b
            .pair_back
            .redeem_offered(b.redeemer(), pin_a, offer_id, encoded_invite.into())
            .await;
        assert_eq!(answer, OfferAnswer::NotFormed);
        assert_eq!(peer_a.commits(), 1, "exactly one Commit across all ways");
        assert_eq!(peer_a.health_checks(), 0, "no /health inference");
        assert!(b.redeemer().list_remotes().is_empty());

        let offers = b.offers().borrow().clone();
        assert_eq!(offers.held.len(), 1);
        assert_eq!(
            offers.held[0]
                .answer
                .as_ref()
                .and_then(|a| a.held_up.clone()),
            Some(OfferHeldUp::RedemptionFailed {
                why: RedemptionFailure::OutcomeUnknown,
            }),
            "lost Commit reply must surface OutcomeUnknown, not Refused"
        );
        b.shutdown().await;
        let restarted = server(&b_data);
        assert!(!restarted.pair_back.told_offer(pin_a).unwrap().accepted);
        assert!(
            restarted.offers().borrow().held[0]
                .answer
                .as_ref()
                .unwrap()
                .pause_reason()
                .is_some()
        );
        let error = restarted
            .answer_offer(offer_id, AnswerOfferRequest::Check)
            .unwrap_err();
        assert!(error.message.contains("No completed pairing"));
        assert!(!restarted.pair_back.told_offer(pin_a).unwrap().accepted);
        let paused = restarted
            .pair_back
            .held_offer(|_, o| o.id == offer_id)
            .unwrap()
            .1
            .standing;
        offered_to(&restarted, pin_a);
        restarted
            .pair_back
            .settle_held(restarted.redeemer(), offer_id, Some(&Standing::Waiting));
        assert!(
            restarted
                .answer_offer(offer_id, AnswerOfferRequest::Check)
                .is_err()
        );
        assert!(restarted.pair_back.told_offer(pin_a).is_some());
        restarted
            .pair_back
            .settle_held(restarted.redeemer(), offer_id, Some(&paused));
        restarted
            .answer_offer(offer_id, AnswerOfferRequest::Check)
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert!(restarted.pair_back.told_offer(pin_a).is_none());
        assert!(restarted.redeemer().holds_remote_of(pin_a));
        assert_eq!(peer_a.commits(), 1);
        restarted.shutdown().await;
    }

    /// When a live direct-address scan publishes a new eligible address while
    /// pair-back settlement is parked waiting to retry (`OfferHeldUp::NoWay`),
    /// `PairBack::settle` wakes immediately on the `DirectAddressMonitor`
    /// change (without waiting for the retry interval) and completes the
    /// pair-back pairing with the updated direct way.
    #[tokio::test]
    async fn direct_address_change_wakes_pair_back_and_completes_pairing() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        use super::super::direct_addresses::InterfaceAddress;

        // Start with an eligible address so A is permitted to make the
        // pair-back offer during initial redemption, then drop to
        // link-local-only before B accepts so settlement parks on NoWay.
        let scanner = TestInterfaceScanner::new(vec![InterfaceAddress {
            name: "en0".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            is_up: true,
            scope_id: None,
        }]);

        let a_data = tempfile::tempdir().unwrap();
        let b_data = tempfile::tempdir().unwrap();
        // Both retry_interval and refresh_interval are 60 s so only the
        // direct-address change notification can wake settlement in time.
        let a = server(&a_data)
            .offering_loopback(true)
            .with_direct_address_scanner(scanner.clone())
            .with_direct_address_refresh_interval(60 * SECOND)
            .with_pair_back_timings(5 * SECOND, 60 * SECOND);
        let b = server(&b_data).offering_loopback(true);

        a.adopt(crate::protocol::ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: Ipv4Addr::UNSPECIFIED.into(),
            relays: Vec::new(),
            ..Default::default()
        })
        .await
        .unwrap();
        let a_port = a.address().expect("A wildcard listener is open").port();
        assert_ne!(a_port, 0);
        assert_eq!(
            a.offered_direct_ways().unwrap(),
            vec![Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                a_port
            ))]
        );
        let way_b = serving(&b).await;

        // A pairs with B and makes a pair-back offer.
        let invite = b
            .issue_invite(IssueInviteRequest::offering(vec![way_b]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        a.redeemer()
            .redeem_invite(RedeemInviteRequest {
                invite,
                name: Some("b".to_owned()),
                ways: Vec::new(),
                pair_back: true,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Drop A's interfaces to link-local-only before B accepts.
        scanner.set(vec![InterfaceAddress {
            name: "en0".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(169, 254, 1, 2)),
            is_up: true,
            scope_id: None,
        }]);
        let _ = a.refresh_direct_addresses().await;
        assert_eq!(
            a.offered_direct_ways().unwrap(),
            Vec::new(),
            "link-local-only scan withdraws all automatic direct ways"
        );

        let offer_id = a.offers().borrow().made[0].id;
        b.answer_offer(
            offer_id,
            AnswerOfferRequest::Accept {
                name: "a".to_owned(),
                network_sharing: None,
            },
        )
        .unwrap_or_else(|e| panic!("{}", e.message));

        a.redeemer()
            .probe_remote("b")
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let client_to_b = a.redeemer().client_of("b").expect("live client to B");
        let remote_b = a
            .redeemer()
            .stored_remote("b")
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Start settlement: A initially has no eligible direct addresses and
        // parks on OfferHeldUp::NoWay with a 60 s retry timer.
        let mut a_offers = a.offers();
        a.pair_back.take_up_told_offer(
            a.redeemer(),
            &remote_b,
            &client_to_b,
            Some(ToldOffer {
                id: offer_id,
                accepted: true,
            }),
        );
        let held_up = tokio::time::timeout(
            5 * SECOND,
            a_offers.wait_for(|offers| {
                offers
                    .made
                    .iter()
                    .any(|offer| offer.id == offer_id && offer.held_up == Some(OfferHeldUp::NoWay))
            }),
        )
        .await
        .map(|res| res.is_ok());
        assert_eq!(
            held_up,
            Ok(true),
            "pair-back must park on OfferHeldUp::NoWay when only link-local addresses exist"
        );
        assert!(b.redeemer().list_remotes().is_empty());

        // Publish a newly eligible address via DirectAddressMonitor: PairBack
        // must wake immediately (well before the 60 s retry timer) and pair B
        // back to A with the updated address.
        scanner.set(vec![InterfaceAddress {
            name: "lo0".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            is_up: true,
            scope_id: None,
        }]);
        let _ = a.refresh_direct_addresses().await;

        let settled = tokio::time::timeout(
            5 * SECOND,
            a_offers.wait_for(|offers| offers.made.is_empty()),
        )
        .await
        .map(|res| res.is_ok());
        assert_eq!(
            settled,
            Ok(true),
            "direct-address change must wake pair-back immediately and settle the offer"
        );

        let b_remotes = b.redeemer().list_remotes();
        assert_eq!(b_remotes.len(), 1);
        assert_eq!(b_remotes[0].name, "a");
        assert_eq!(
            b_remotes[0].ways,
            vec![Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                a_port
            ))],
            "pair-back invite must carry the newly published direct address"
        );

        a.shutdown().await;
        b.shutdown().await;
    }

    /// Staged Phase 1 pair-back accepts up to 64 IPs, 16 configured hostnames,
    /// 16 relays and 1 applicable WSL way (subject to 32 KiB encoded), and
    /// rejects every overflow explicitly without truncating or changing
    /// serving, listener, or relay enablement (#1172).
    #[tokio::test]
    async fn staged_pair_back_allows_full_limits_and_rejects_overflow_without_changing_enablement()
    {
        use std::net::{IpAddr, Ipv4Addr};

        use shaman_pairing::{
            HostnameSpec, MAX_DIRECT_ADDRESSES, MAX_DIRECT_HOSTNAMES, MAX_RELAYS, MAX_WSL_WAYS,
            StagedOfferError,
            invite_v2::{
                InviteToken, MAX_INVITE_ENCODED_BYTES, StagedInviteV2, WayLimitKind,
                WayLimitOverflow, encode_staged_invite_v2_binary,
            },
        };

        use super::super::direct_addresses::InterfaceAddress;

        let ips_64: Vec<InterfaceAddress> = (1..=MAX_DIRECT_ADDRESSES as u8)
            .map(|i| InterfaceAddress {
                name: "en0".to_owned(),
                ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, i)),
                is_up: true,
                scope_id: None,
            })
            .collect();
        let scanner = TestInterfaceScanner::new(ips_64.clone());

        let a_data = tempfile::tempdir().unwrap();
        let b_data = tempfile::tempdir().unwrap();
        let a = server(&a_data)
            .with_direct_address_scanner(scanner.clone())
            .with_direct_address_refresh_interval(60 * SECOND);
        let b = server(&b_data);

        let relays_16: Vec<String> = (1..=MAX_RELAYS)
            .map(|i| format!("https://relay-{i}.example.com"))
            .collect();
        a.reach_relays_through(Arc::new(OneRelay));
        a.adopt(crate::protocol::ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: Ipv4Addr::UNSPECIFIED.into(),
            relays: relays_16.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        a.pair_back
            .offering
            .offered_relays
            .send_replace(relays_16.clone());
        // Simulate an open host-only WSL listener alongside TCP + Relays.
        a.pair_back
            .offering
            .wsl_listening
            .send_replace(WslListenerState::Open {
                port: 4096,
                vm_id: Some(crate::pairing::VmId(Uuid::from_u128(1))),
            });

        let hostnames_16: Vec<HostnameSpec> = (1..=MAX_DIRECT_HOSTNAMES)
            .map(|i| HostnameSpec::parse(&format!("Host-{i}.Example")).unwrap())
            .collect();

        // Full 64 IPs + 16 names + 16 relays + 1 applicable WSL way = 97 ways!
        let full_offer = a
            .pair_back
            .staged_offerable_ways(true, &hostnames_16)
            .expect("full 64+16+16+1 offer must succeed");
        assert_eq!(full_offer.ways.len(), STAGED_MOST_WAYS_DIALLED);
        assert_eq!(
            STAGED_MOST_WAYS_DIALLED,
            MAX_DIRECT_ADDRESSES + MAX_DIRECT_HOSTNAMES + MAX_RELAYS + MAX_WSL_WAYS
        );

        let a_pin = a.identity_key().fingerprint_pin().await.unwrap();
        let b_pin = b.identity_key().fingerprint_pin().await.unwrap();
        let offer_id = offered_to(&a, b_pin);

        let (_token, bound_invite) = a
            .pair_back
            .issue_staged_bound_invite(a.redeemer(), b_pin, offer_id, &full_offer)
            .await
            .unwrap_or_else(|e| panic!("issue staged bound invite: {}", e.message));
        assert!(bound_invite.0.len() <= MAX_INVITE_ENCODED_BYTES);

        // Receiver validates all 97 ways when pin matches, and rejects wrong pin.
        let validated = validate_staged_offered_invite(&bound_invite, a_pin)
            .expect("receiver accepts full 97-way bound invite from matching pin");
        assert_eq!(validated.ways.len(), STAGED_MOST_WAYS_DIALLED);
        let wrong_key = validate_staged_offered_invite(&bound_invite, b_pin).unwrap_err();
        assert_eq!(wrong_key, StagedOfferedInviteError::WrongKey);
        assert_eq!(
            wrong_key.as_offer_failure(),
            (OfferAnswer::WrongKey, RedemptionFailure::WrongKey)
        );

        // Non-WSL peer omits WSL when TCP/relays are available (96 ways).
        let non_wsl_offer = a
            .pair_back
            .staged_offerable_ways(false, &hostnames_16)
            .unwrap();
        assert_eq!(non_wsl_offer.ways.len(), STAGED_MOST_WAYS_DIALLED - 1);

        // Overflow 1: 17 configured hostnames -> rejected explicitly without changing enablement.
        let mut hostnames_17 = hostnames_16.clone();
        hostnames_17.push(HostnameSpec::parse("extra.example").unwrap());
        assert_eq!(
            a.pair_back.staged_offerable_ways(true, &hostnames_17),
            Err(StagedPairBackOfferError::Offer(
                StagedOfferError::TooManyHostnames {
                    count: MAX_DIRECT_HOSTNAMES + 1,
                    limit: MAX_DIRECT_HOSTNAMES,
                }
            ))
        );
        assert!(a.pair_back.offering.serving.borrow().serving);
        assert!(matches!(*a.listener().borrow(), ListenerState::Open { .. }));
        assert_eq!(
            a.pair_back.offering.offered_relays.borrow().len(),
            MAX_RELAYS
        );

        // Overflow 2: 17 relays -> rejected explicitly without truncating or changing enablement.
        let mut relays_17 = relays_16.clone();
        relays_17.push("https://relay-17.example.com".to_owned());
        a.pair_back.offering.offered_relays.send_replace(relays_17);
        assert_eq!(
            a.pair_back.staged_offerable_ways(false, &hostnames_16),
            Err(StagedPairBackOfferError::Offer(
                StagedOfferError::TooManyRelays {
                    count: MAX_RELAYS + 1,
                    limit: MAX_RELAYS,
                }
            ))
        );
        assert!(a.pair_back.offering.serving.borrow().serving);
        assert!(matches!(*a.listener().borrow(), ListenerState::Open { .. }));
        a.pair_back.offering.offered_relays.send_replace(relays_16);

        // Overflow 3: 65 IPs on a fresh listener scan -> rejected explicitly without truncating.
        let mut ips_65 = ips_64;
        ips_65.push(InterfaceAddress {
            name: "en0".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 65)),
            is_up: true,
            scope_id: None,
        });
        let overflow_data = tempfile::tempdir().unwrap();
        let overflow_server = server(&overflow_data)
            .with_direct_address_scanner(TestInterfaceScanner::new(ips_65))
            .with_direct_address_refresh_interval(60 * SECOND);
        overflow_server
            .adopt(crate::protocol::ServingSettings {
                enabled: true,
                listener: true,
                port: 0,
                bind_address: Ipv4Addr::UNSPECIFIED.into(),
                relays: Vec::new(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            overflow_server.pair_back.staged_offerable_ways(false, &[]),
            Err(StagedPairBackOfferError::Offer(
                StagedOfferError::TooManyDirectAddresses {
                    count: MAX_DIRECT_ADDRESSES + 1,
                    limit: MAX_DIRECT_ADDRESSES,
                }
            ))
        );
        assert!(overflow_server.pair_back.offering.serving.borrow().serving);
        assert!(matches!(
            *overflow_server.listener().borrow(),
            ListenerState::Open { .. }
        ));
        overflow_server.shutdown().await;

        // Overflow 4: within category counts (16 huge relays) but > 32 KiB encoded ->
        // issue_staged_bound_invite refuses explicitly, inserts no token, keeps enablement.
        let huge_offer = shaman_pairing::StagedOffer::build(&shaman_pairing::StagedOfferInput {
            relays: (0..MAX_RELAYS)
                .map(|i| format!("https://relay-{i}.example.com/{}", "z".repeat(1_400)))
                .collect(),
            ..Default::default()
        })
        .unwrap();
        let tokens_before = a.invites.lock().unwrap().issued.len();
        assert!(
            a.pair_back
                .issue_staged_bound_invite(a.redeemer(), b_pin, offer_id, &huge_offer)
                .await
                .is_err()
        );
        assert_eq!(a.invites.lock().unwrap().issued.len(), tokens_before);
        assert!(a.pair_back.offering.serving.borrow().serving);

        // Receiver rejects 65 IPs (TooManyWays) and > 32 KiB (Malformed) undialled.
        let mut raw_65 = encode_staged_invite_v2_binary(&StagedInviteV2 {
            serving_pin: a_pin,
            token: InviteToken::from_bytes([0x44; 32]),
            hostname: "host".to_owned(),
            ways: full_offer.ways.clone(),
        })
        .unwrap();
        raw_65.extend_from_slice(&[
            shaman_pairing::invite_v2::WAY_TYPE_MANUAL_IPV4,
            6,
            203,
            0,
            113,
            99,
            0x1e,
            0x61,
        ]);
        let over_65_text = InviteText(format!(
            "{}{}",
            shaman_pairing::invite_v2::INVITE_V2_PREFIX,
            base32_test_encode(&raw_65)
        ));
        let too_many_err = validate_staged_offered_invite(&over_65_text, a_pin).unwrap_err();
        assert_eq!(
            too_many_err,
            StagedOfferedInviteError::TooManyWays(WayLimitOverflow {
                kind: WayLimitKind::DirectAddresses,
                count: MAX_DIRECT_ADDRESSES + 1,
                limit: MAX_DIRECT_ADDRESSES,
            })
        );
        assert_eq!(
            too_many_err.as_offer_failure(),
            (OfferAnswer::NotFormed, RedemptionFailure::TooManyWays)
        );
        let over_32k = InviteText(format!(
            "{}{}",
            shaman_pairing::invite_v2::INVITE_V2_PREFIX,
            "A".repeat(MAX_INVITE_ENCODED_BYTES + 1)
        ));
        let malformed_err = validate_staged_offered_invite(&over_32k, a_pin).unwrap_err();
        assert_eq!(malformed_err, StagedOfferedInviteError::Malformed);
        assert_eq!(
            malformed_err.as_offer_failure(),
            (OfferAnswer::NotFormed, RedemptionFailure::Malformed)
        );

        a.shutdown().await;
    }

    fn base32_test_encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut out = String::new();
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for &byte in bytes {
            acc = (acc << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHABET[((acc >> bits) & 0x1F) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHABET[((acc << (5 - bits)) & 0x1F) as usize] as char);
        }
        out
    }

    /// Issued ordinary and bound invites stay fixed once issued even as live
    /// ways change, bound delivery uses current ways when regenerated, and a
    /// listener move invalidates both ordinary and bound invites (#1172).
    #[tokio::test]
    async fn issued_ordinary_and_bound_invites_stay_fixed_and_invalidate_on_listener_move() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        use shaman_pairing::{
            DirectIpEndpoint, DirectPorts, HostnameSpec, IpProvenance, StagedDirectWay, StagedWay,
            invite_v2::parse_staged_invite_v2,
        };

        use super::super::direct_addresses::InterfaceAddress;

        let scanner = TestInterfaceScanner::new(vec![InterfaceAddress {
            name: "en0".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            is_up: true,
            scope_id: None,
        }]);

        let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let [a_dir, b_dir, c_dir] = dirs;
        let a = server(&a_dir)
            .offering_loopback(true)
            .with_direct_address_scanner(scanner.clone())
            .with_direct_address_refresh_interval(60 * SECOND);
        let b = server(&b_dir);
        let c = server(&c_dir);

        a.adopt(crate::protocol::ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: Ipv4Addr::UNSPECIFIED.into(),
            relays: Vec::new(),
            ..Default::default()
        })
        .await
        .unwrap();
        let first_port = a.address().unwrap().port();
        let first_udp = a.advertised_udp_listener().unwrap().address.port();
        let b_pin = b.identity_key().fingerprint_pin().await.unwrap();
        let c_pin = c.identity_key().fingerprint_pin().await.unwrap();
        let id_b = offered_to(&a, b_pin);
        let id_c = offered_to(&a, c_pin);

        // Issue an ordinary invite and a staged bound invite using current ways (192.0.2.10).
        let ordinary_v1 = a
            .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), first_port),
            )]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let offer_v1 = a
            .pair_back
            .staged_offerable_ways(false, &[HostnameSpec::parse("first.example").unwrap()])
            .unwrap();
        let (_, bound_v1) = a
            .pair_back
            .issue_staged_bound_invite(a.redeemer(), b_pin, id_b, &offer_v1)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Update live addresses to 198.51.100.20 and refresh.
        scanner.set(vec![InterfaceAddress {
            name: "en0".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20)),
            is_up: true,
            scope_id: None,
        }]);
        let _ = a.refresh_direct_addresses().await;

        // Already-issued strings remain FIXED to what was offered at issuance
        // UDP may have fallen back to a different port at bind time.
        let decoded_bound_v1 = parse_staged_invite_v2(&bound_v1).unwrap();
        assert_eq!(
            decoded_bound_v1.ways[0],
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
                ports: DirectPorts::from_dual(first_port, first_udp).unwrap(),
                provenance: IpProvenance::Automatic,
            }))
        );
        assert_eq!(
            parse_invite(&ordinary_v1).ok().unwrap().ways,
            vec![Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                first_port
            ))]
        );

        // Regenerating bound delivery picks up the CURRENT ways (198.51.100.20 + new name).
        let offer_v2 = a
            .pair_back
            .staged_offerable_ways(false, &[HostnameSpec::parse("second.example").unwrap()])
            .unwrap();
        let (_, bound_v2) = a
            .pair_back
            .issue_staged_bound_invite(a.redeemer(), b_pin, id_b, &offer_v2)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_ne!(bound_v1.0, bound_v2.0);
        let decoded_bound_v2 = parse_staged_invite_v2(&bound_v2).unwrap();
        assert_eq!(
            decoded_bound_v2.ways[0],
            StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20)),
                ports: DirectPorts::from_dual(first_port, first_udp).unwrap(),
                provenance: IpProvenance::Automatic,
            }))
        );

        // Issuing a bound invite for pin C leaves pin B's bound invite and ordinary invite intact.
        let (_, bound_c) = a
            .pair_back
            .issue_bound_invite(
                a.redeemer(),
                c_pin,
                id_c,
                &[Way::Direct(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    first_port,
                ))],
            )
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(
            a.invites
                .lock()
                .unwrap()
                .issued
                .iter()
                .filter(|issued| issued.bound_to.is_some())
                .count(),
            2,
            "one live bound token per distinct peer pin"
        );

        // Now move the Serving listener to a new loopback port: BOTH ordinary
        // and bound invites must be invalidated!
        let old_way = Way::Direct(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), first_port));
        let (_, bound_b_live) = a
            .pair_back
            .issue_bound_invite(a.redeemer(), b_pin, id_b, std::slice::from_ref(&old_way))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));

        a.adopt(crate::protocol::ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: Ipv4Addr::LOCALHOST.into(),
            relays: Vec::new(),
            ..Default::default()
        })
        .await
        .unwrap();
        let moved_way = Way::Direct(a.address().unwrap());
        assert_ne!(moved_way, old_way);
        assert!(
            a.invites.lock().unwrap().issued.is_empty(),
            "listener move discards both ordinary and bound tokens"
        );

        // Even dialling the new listener address with the pre-move ordinary or
        // bound tokens fails because the ledger cleared all tokens on listener move.
        let a_pin = a.identity_key().fingerprint_pin().await.unwrap();
        for (redeemer, pre_move_invite, name) in [
            (c.redeemer(), &ordinary_v1, "ordinary-after-move"),
            (b.redeemer(), &bound_b_live, "bound-b-after-move"),
            (c.redeemer(), &bound_c, "bound-c-after-move"),
        ] {
            let pre_move_parsed = parse_invite(pre_move_invite).ok().unwrap();
            let redirected = shaman_pairing::invite_v2::encode_invite_v2_with_policy(
                &shaman_pairing::invite_v2::InviteV2 {
                    serving_pin: a_pin,
                    token: pre_move_parsed.token,
                    hostname: pre_move_parsed.hostname,
                    ways: vec![moved_way.clone()],
                },
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .unwrap();
            let err = redeemer
                .redeem_invite(RedeemInviteRequest {
                    invite: redirected,
                    name: Some(name.to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: None,
                    network_sharing_reviewed: false,
                    acked_serving_share: None,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                })
                .await
                .expect_err("pre-move token must be rejected on moved listener");
            assert_eq!(
                err.code,
                SessionErrorCode::PairingConnectionFailed,
                "{name}: {}",
                err.message
            );
        }

        a.shutdown().await;
    }

    /// Pair-back enforces retry intervals (`OfferAnswer::TooSoon`) and
    /// redemption limits (`TooManyWays` undialled, `WrongKey`, `NotAccepted`,
    /// `Gone`) (#1172).
    #[tokio::test]
    async fn pair_back_enforces_retry_interval_and_redemption_limits() {
        let b_data = tempfile::tempdir().unwrap();
        let b = server(&b_data).with_pair_back_timings(5 * SECOND, 60 * SECOND);
        let peer_pin = Fingerprint::from_bytes([0x55; 32]);
        let other_pin = Fingerprint::from_bytes([0x66; 32]);
        let offer_id = Uuid::new_v4();

        // Unknown offer id -> Gone.
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::CannotOffer {
                        id: offer_id,
                        why: CannotOffer::NoWay,
                    }
                )
                .await,
            OfferAnswer::Gone
        );

        // Record a waiting offer for peer_pin.
        b.peers
            .change(|peers| {
                peers.push(StoredPeer {
                    id: peer_pin.to_hex(),
                    pin: peer_pin,
                    name: "peer-a".to_owned(),
                    offer: Some(StoredHeldOffer::taken(offer_id)),
                    arrived_via_wsl: false,
                    capabilities: crate::protocol::PeerGrantPreset::Operate
                        .grant()
                        .capabilities()
                        .to_vec(),
                    posture_ceiling: crate::protocol::PeerGrantPreset::Operate
                        .grant()
                        .posture_ceiling(),
                    paired_at: Some(SessionTimestamp::now()),
                    last_seen_at: Some(SessionTimestamp::now()),
                    identity: None,
                    network_sharing: Default::default(),
                    saved_grant: None,
                    grant_revision: crate::serving::new_grant_revision(),
                    grant_edits: 0,
                });
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Before acceptance -> NotAccepted.
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::CannotOffer {
                        id: offer_id,
                        why: CannotOffer::NoWay,
                    }
                )
                .await,
            OfferAnswer::NotAccepted
        );

        // Accept the offer.
        b.answer_offer(
            offer_id,
            AnswerOfferRequest::Accept {
                name: "peer-a".to_owned(),
                network_sharing: None,
            },
        )
        .unwrap_or_else(|e| panic!("{}", e.message));

        // CannotOffer rate-limited after first report within retry_interval.
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::CannotOffer {
                        id: offer_id,
                        why: CannotOffer::NoWay,
                    }
                )
                .await,
            OfferAnswer::Noted
        );
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::CannotOffer {
                        id: offer_id,
                        why: CannotOffer::ServingOff,
                    }
                )
                .await,
            OfferAnswer::TooSoon
        );

        b.pair_back.came_to_nothing(offer_id);
        // Immediate retry within retry_interval -> TooSoon!
        let valid_invite =
            shaman_pairing::invite_v2::encode_invite_v2(&shaman_pairing::invite_v2::InviteV2 {
                serving_pin: peer_pin,
                token: InviteToken::from_bytes([0x22; 32]),
                hostname: "peer-a".to_owned(),
                ways: vec![Way::Direct("192.0.2.10:7777".parse().unwrap())],
            })
            .unwrap();
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::Invite {
                        id: offer_id,
                        invite: valid_invite,
                    }
                )
                .await,
            OfferAnswer::TooSoon
        );

        // Reset throttle and send > MAX_DIRECT_ADDRESSES (65) raw IPv4 ways ->
        // NotFormed with RedemptionFailure::TooManyWays (undialled!).
        b.pair_back.start_afresh(offer_id);
        let mut raw = Vec::new();
        raw.extend_from_slice(peer_pin.as_bytes());
        raw.extend_from_slice(&[0x33; 32]);
        let host = b"peer-a";
        raw.push(host.len() as u8);
        raw.extend_from_slice(host);
        for i in 1..=(MAX_DIRECT_ADDRESSES as u16 + 1) {
            raw.push(1); // WAY_TYPE_IPV4
            raw.push(6);
            raw.extend_from_slice(&[198, 51, 100, ((i % 200) + 1) as u8]);
            raw.extend_from_slice(&(7000 + i).to_be_bytes());
        }
        let over_invite: InviteText = format!("shaman-v2-{}", base32_test_encode(&raw)).into();
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::Invite {
                        id: offer_id,
                        invite: over_invite,
                    }
                )
                .await,
            OfferAnswer::NotFormed
        );
        assert_eq!(
            b.pair_back.held_up(offer_id),
            Some(OfferHeldUp::RedemptionFailed {
                why: RedemptionFailure::TooManyWays,
            })
        );
        b.pair_back.start_afresh(offer_id);
        // Wrong pin invite -> WrongKey (and starts retry throttle!).
        let wrong_pin_invite =
            shaman_pairing::invite_v2::encode_invite_v2(&shaman_pairing::invite_v2::InviteV2 {
                serving_pin: other_pin,
                token: InviteToken::from_bytes([0x11; 32]),
                hostname: "stranger".to_owned(),
                ways: vec![Way::Direct("192.0.2.10:7777".parse().unwrap())],
            })
            .unwrap();
        assert_eq!(
            b.pair_back
                .take_word(
                    b.redeemer(),
                    peer_pin,
                    OfferWord::Invite {
                        id: offer_id,
                        invite: wrong_pin_invite,
                    }
                )
                .await,
            OfferAnswer::WrongKey
        );

        assert!(!b.pair_back.told_offer(peer_pin).unwrap().accepted);
        assert!(b.offers().borrow().held[0].is_paused());
        b.shutdown().await;
    }

    /// A staged bound invite enforces Phase 1 TCP-only output (stripping any
    /// explicit UDP port on persistent hostnames), validates with the full
    /// staged decoder, redeems end-to-end only for its bound peer fingerprint
    /// (refusing strangers without burning the token, and refusing double
    /// spend), and expires after its injectable TTL (#1172).
    #[tokio::test]
    async fn staged_bound_invite_redeems_only_for_bound_pin_and_expires_after_ttl() {
        use shaman_pairing::{StagedDirectWay, StagedWay};

        let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let [a, b, stranger] = [&dirs[0], &dirs[1], &dirs[2]].map(server);
        let a = a.offering_loopback(true);
        let _way = serving(&a).await;
        let a_pin = a.identity_key().fingerprint_pin().await.unwrap();
        let b_pin = b.identity_key().fingerprint_pin().await.unwrap();
        let id = offered_to(&a, b_pin);

        // Phase 2 emits actual dual-port ways by default, preserving explicit
        // UDP port overrides on persistent hostnames.
        let dual_spec = HostnameSpec::parse("edge.example:8443")
            .unwrap()
            .with_explicit_udp(NonZeroU16::new(9443).unwrap())
            .unwrap();
        let offer = a
            .pair_back
            .staged_offerable_ways(false, std::slice::from_ref(&dual_spec))
            .expect("build staged offer");
        assert!(offer.ways.iter().any(|way| matches!(
            way,
            StagedWay::Direct(StagedDirectWay::Hostname(ep))
                if ep.host.display() == "edge.example"
                    && ep.ports.tcp.get() == 8443
                    && ep.ports.udp.map(NonZeroU16::get) == Some(9443)
        )));

        // Disabling direct QUIC advertisement strips UDP ports back to TCP-only.
        a.set_advertise_direct_quic(false);
        let tcp_only_offer = a
            .pair_back
            .staged_offerable_ways(false, &[dual_spec])
            .expect("build TCP-only staged offer");
        assert!(
            tcp_only_offer.ways.iter().all(|way| !matches!(
                way,
                StagedWay::Direct(direct) if direct.ports().has_udp()
            )),
            "TCP-only mode must strip dual-port ways"
        );
        a.set_advertise_direct_quic(true);

        let (_, bound) = a
            .pair_back
            .issue_staged_bound_invite(a.redeemer(), b_pin, id, &offer)
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));

        // Receiver-side staged validation preserves every way and enforces pin binding.
        let validated = validate_staged_offered_invite(&bound, a_pin)
            .expect("staged bound invite validates against issuer pin");
        assert_eq!(validated.ways, offer.ways);
        assert_eq!(
            validate_staged_offered_invite(&bound, b_pin),
            Err(StagedOfferedInviteError::WrongKey)
        );

        // Stranger is refused without burning the bound token.
        let stranger_err = stranger
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                name: Some("stranger-try".to_owned()),
                ..redeeming(&bound)
            })
            .await
            .expect_err("stranger must not spend b's staged bound token");
        assert_eq!(stranger_err.code, SessionErrorCode::PairingConnectionFailed);
        assert!(a.list_peers().is_empty());

        // Bound peer b redeems the staged bound invite end-to-end and spends it once.
        b.redeemer()
            .redeem_invite(redeeming(&bound))
            .await
            .unwrap_or_else(|failure| panic!("bound peer redemption failed: {}", failure.message));
        assert_eq!(a.list_peers().len(), 1);
        assert_eq!(a.list_peers()[0].fingerprint, b_pin.to_hex());

        let replay = b
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                name: Some("replay".to_owned()),
                ..redeeming(&bound)
            })
            .await
            .expect_err("spent staged bound token must not redeem twice");
        assert_eq!(replay.code, SessionErrorCode::InviteSpent);

        // Expiry: issue a staged bound invite with a 1 ms TTL, wait past expiry,
        // and verify redemption is refused as InviteExpired.
        let a_expiring = a.with_pair_back_timings(tokio::time::Duration::from_millis(1), SECOND);
        let (_, expiring_bound) = a_expiring
            .pair_back
            .issue_staged_bound_invite(a_expiring.redeemer(), b_pin, id, &offer)
            .await
            .unwrap_or_else(|failure| panic!("{}", failure.message));
        tokio::time::sleep(tokio::time::Duration::from_millis(5)).await;
        let expired = b
            .redeemer()
            .redeem_invite(RedeemInviteRequest {
                name: Some("after-expiry".to_owned()),
                ..redeeming(&expiring_bound)
            })
            .await
            .expect_err("expired staged bound invite must be refused");
        assert_eq!(expired.code, SessionErrorCode::InviteExpired);

        a_expiring.shutdown().await;
    }

    #[tokio::test]
    async fn pair_back_meet_stops_before_issuing_when_reviewed_terms_changed() {
        let data = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let a = server(&data).offering_loopback(true);
        let b = server(&other).offering_loopback(true);
        serving(&a).await;
        let way = serving(&b).await;
        let invite = b
            .issue_invite(IssueInviteRequest::offering(vec![way]))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message))
            .invite;
        let mut request = redeeming(&invite);
        request.pair_back = true;
        a.redeemer()
            .redeem_invite(request)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let id = a.offers().borrow().made[0].id;
        a.redeemer()
            .probe_remote("a")
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let client = a.redeemer().client_of("a").unwrap();
        let remote = a
            .redeemer()
            .stored_remote("a")
            .unwrap_or_else(|e| panic!("{}", e.message));
        let pin = remote.server_pin;
        let told = LastHeard {
            remote,
            client: Arc::downgrade(&client),
            offer: Some(ToldOffer { id, accepted: true }),
        };
        a.redeemer()
            .change_remotes(|r| {
                r[0].offer.as_mut().unwrap().grant =
                    Some(crate::protocol::PeerGrantPreset::Full.grant().into());
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert!(matches!(
            a.pair_back
                .meet(a.redeemer(), pin, &told, &client, id)
                .await,
            Settled::Done
        ));
        assert_eq!(a.pair_back.held_up(id), Some(OfferHeldUp::BothTermsChanged));
        assert!(a.list_peers().is_empty());
        a.shutdown().await;
        b.shutdown().await;
    }

    #[tokio::test]
    async fn pair_back_meet_surfaces_direct_address_overflow_in_offer_held_up() {
        use std::net::{IpAddr, Ipv4Addr};

        use crate::serving::direct_addresses::InterfaceAddress;

        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();

        let ips_65: Vec<InterfaceAddress> = (1..=65u8)
            .map(|octet| InterfaceAddress {
                name: "en0".to_owned(),
                ip: IpAddr::V4(Ipv4Addr::new(198, 51, 100, octet)),
                is_up: true,
                scope_id: None,
            })
            .collect();
        let a = server(&dir_a)
            .with_direct_address_scanner(TestInterfaceScanner::new(ips_65))
            .with_direct_address_refresh_interval(60 * SECOND)
            .with_pair_back_timings(30 * SECOND, 60 * SECOND);
        let b = server(&dir_b);

        a.adopt(crate::protocol::ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            bind_address: Ipv4Addr::UNSPECIFIED.into(),
            relays: Vec::new(),
            ..Default::default()
        })
        .await
        .unwrap();
        let b_way = serving(&b).await;

        // Pair A -> B using a loopback invite from B so A has B as a Remote
        // and holds an accepted pair-back offer.
        let (invite, _) = b
            .issue_invite_granting(crate::protocol::IssueInviteRequest {
                reviewed_invite: None,
                reviewed_network: None,
                ways: vec![b_way],
                configured_hostnames: Vec::new(),
                invite_only_hostnames: Vec::new(),
                manual_addresses: Vec::new(),
                grant: Default::default(),
                network_sharing_reviewed: false,
                network_sharing: None,
                network_sharing_explicit: false,
                network_read_explicit: false,
            })
            .await
            .unwrap_or_else(|e| panic!("issue B invite: {}", e.message));
        a.redeemer()
            .redeem_invite(redeeming(&invite.invite))
            .await
            .unwrap_or_else(|e| panic!("redeem B invite: {}", e.message));
        a.redeemer()
            .probe_remote("a")
            .await
            .unwrap_or_else(|e| panic!("probe B from A: {}", e.message));
        let client = a.redeemer().client_of("a").expect("paired remote client");
        let offer_id = Uuid::new_v4();
        a.redeemer()
            .change_remotes(|remotes| {
                let stored = remotes
                    .iter_mut()
                    .find(|stored| stored.remote.name == "a")
                    .expect("paired remote");
                stored.offer = Some(StoredMadeOffer {
                    id: offer_id,
                    made_at: SessionTimestamp(0),
                    withdrawn: false,
                    grant: None,
                    network_sharing: None,
                    reviewed: false,
                });
                Ok(())
            })
            .unwrap_or_else(|e| panic!("attach standing offer: {}", e.message));
        let stored_b = a
            .redeemer()
            .stored_remote("a")
            .unwrap_or_else(|e| panic!("stored remote: {}", e.message));
        let told = LastHeard {
            remote: stored_b.clone(),
            client: std::sync::Arc::downgrade(&client),
            offer: Some(ToldOffer {
                id: offer_id,
                accepted: true,
            }),
        };

        let settled = a
            .pair_back
            .meet(a.redeemer(), stored_b.server_pin, &told, &client, offer_id)
            .await;
        assert!(matches!(settled, Settled::TryAgain));
        match a.pair_back.held_up(offer_id) {
            Some(OfferHeldUp::CannotAssemble { reason }) => {
                assert!(
                    reason.contains("64") && reason.contains("65"),
                    "expected overflow count and 64-address limit in held_up reason, got {reason:?}"
                );
            }
            other => {
                panic!("expected OfferHeldUp::CannotAssemble on 65-IP overflow, got {other:?}")
            }
        }
        assert!(
            a.offers().borrow().made.iter().any(|offer| {
                offer.id == offer_id
                    && matches!(
                        &offer.held_up,
                        Some(OfferHeldUp::CannotAssemble { reason })
                            if reason.contains("64") && reason.contains("65")
                    )
            }),
            "published MadeOffer must expose OfferHeldUp::CannotAssemble to clients"
        );

        a.shutdown().await;
        b.shutdown().await;
    }
}
