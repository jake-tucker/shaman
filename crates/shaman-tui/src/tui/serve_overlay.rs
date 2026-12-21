//! View state for the Serving user's `/serve`: the view of how this machine
//! serves, the picker of the ways an Invite offers, and the editor of what a
//! Peer may do.
//!
//! It opens on the view ([`PeersView`]), which changes nothing: how Serving
//! stands, the Peers paired with this machine as the shared model hears them
//! listed, and the Invite this Client last issued, for as long as it stands.
//! What one Peer may do is edited there in place and saved as one change; one
//! Peer, or every one, is removed by a key pressed twice, and the Peers moving
//! meanwhile puts an armed removal down rather than let it take one the reader
//! was not asked about.
//!
//! Issuing an Invite begins from the view: the Server is asked to make Serving
//! ready, turning it on where it is off, and the picker then stands until the
//! Invite is issued or the reader goes back.
//!
//! The ways are the machine's own addresses, found as the picker opens and
//! listed while the Server says its Serving listener listens, at the port it
//! listens on, and the Client's own Server's Relays as the Server last
//! pictured them, each followed while the picker stands. A Relay is offered
//! where the Server Serves through it and holds a Login there that stands —
//! what the Server asks of a Relay an Invite offers — and shown otherwise
//! with why, so no Invite is asked for that the Server would refuse without
//! the reader knowing why. With the listener off, or not listening where it
//! was asked to, the picker says why it lists no address, and with nothing at
//! all to offer, what would give it something.
//!
//! A Relay shown with why is put right from its row, each act of its own named
//! by the row's [`WayAction`]: logging in there or Serving through it, and `a`
//! adds one. The Relay list does the work, over the picker and back again (see
//! [`super::relay_overlay`]), handing back what came of it for the row to say.
//! A newly eligible relay stays unchecked until explicitly selected in
//! this review, regardless of which client changed it.
//!
//! Serving through a Relay opens the machine, so its row says so first and the
//! key acts only on what the reader was shown: the row's name and the whole
//! statement, drawn by the last frame. [`ServePickerLayout`] gives them Rows ahead of
//! everything else the picker says, and where there are not enough the picker
//! says the terminal is too small rather than offer the key.
//!
//! Preparing the picker and the Invite asked for each name themselves with a
//! [`ServeRequest`], and only the answer to the one awaited is taken: one the
//! reader has since moved past — the picker closed and opened again — lands
//! nowhere. The keys stay on the way they are on however the Relays move
//! around it, moving to its neighbour only where it goes itself.
//!
//! An Invite offering a Relay comes with a short code, shown beside its long
//! string for as long as it can be tried (ADR-0065). The Server says how it
//! stands, so what is shown follows: an attempt on it, which this reader may
//! not have made, says so in its place, with one key for a new one that leaves
//! the Invite as it was.
//!
//! The Invite shown can be ended from elsewhere: `shaman serve invite`, another
//! Client or an Agent's shell replaces it, someone redeems it, or it runs out.
//! The Server says so ([`InviteStanding`]), and from then on the picker says it
//! no longer works and shows neither it nor its code, so nothing dead can be
//! read off the screen or copied.
//!
//! The Invite shown can be drawn as a QR code for a phone to scan, on a key and
//! only then, in place of the overlay (see [`crate::invite_qr`]). The code is
//! taken down as the Invite ends: redeemed, the view closes on the overlay
//! saying which Peer paired; ended any other way, the view says so instead.

use shaman_client_model::invite_ways::{self, Choices, Source};
use std::{
    cell::{Cell, RefCell},
    net::SocketAddr,
    ops::Range,
};

use crate::{
    invite_qr::InviteQrCode,
    protocol::{
        DirectAddressPolicy, InviteStanding, InviteState, InviteText, IssueInviteRequest,
        IssuedInvite, ListenerState, Peer, PeerGrant, PeerGrantPreset, UpdatePeerRequest, Way,
        interactive_pairing::OpenInteractiveDesktopRequest,
    },
    relay_said::{REACHABLE, RelayWithheld},
};

use shaman_client_model::{
    access::RemovalTarget as Removal,
    client::ClientModel,
    connectivity::{
        ALL_PEER_DISCLOSURE, DirectOfferFingerprint, FixedIssuedInvite, OMIT_AUTOMATIC_DIRECT_NOTE,
        StagedInviteDraft,
    },
    paired_peers::{GrantDraft, NetworkReadReview, PeerEdit, PeerEditAnswered, RemovalWords},
};
use uuid::Uuid;

use super::{
    commands::SemanticCommandId,
    grant_editor::GrantFocus,
    interactive_pairing::DesktopInteractiveSession,
    list_window::{ListWindow, WindowEntry},
    relay_overlay::{ListNote, RelayOutcome, RelayOverlay},
};

/// What the picker says in place of the machine's addresses while the
/// Serving listener is off.
pub(super) const LISTENER_OFF: &str =
    "The serving listener is off, so an invite offers none of this machine's addresses";

/// What the picker says in place of the machine's addresses while the
/// Serving listener is asked to listen and does not, before why.
pub(super) const LISTENER_FAILED: &str = "The serving listener is not listening, so an invite offers none of this machine's \
     addresses: ";

/// What the picker says in place of the machine's addresses while the Serving
/// listener listens where only this machine can reach it.
pub(super) const LISTENER_LOOPBACK: &str = "The serving listener listens where only this machine \
                                            can reach it, so an invite offers none of this \
                                            machine's addresses";

/// What the picker says where the Serving listener is off and no Relay can be
/// offered either, so an Invite has no way at all to offer.
pub(super) const NO_WAY: &str = "An invite has no way to offer: turn the serving listener on in \
                                 the settings panel, or have this server serve through a relay \
                                 from here";

/// What the picker says where the Serving listener is not listening and no
/// Relay can be offered either.
pub(super) const NO_WAY_UNTIL_LISTENING: &str = "An invite has no way to offer until the serving listener listens, or this server serves \
     through a relay from here";

/// What the picker says where the Serving listener listens where only this
/// machine can reach it and no Relay can be offered either.
pub(super) const NO_WAY_FROM_LOOPBACK: &str = "An invite has no way to offer until the serving listener listens where another machine can \
     reach it, or this server serves through a relay from here";

/// What the picker says where the Server holds no Relay, for the reader to
/// begin there.
pub(super) const NO_RELAY: &str = "This server holds no relay; press a to add one";

/// What the picker says where a frame has too few Rows to say all of
/// [`REACHABLE`] on the row the keys are on, which the key then does not act on.
pub(super) const TOO_SMALL: &str = "This terminal is too small to show what serving through this \
                                    relay does; enlarge it to serve through it";

/// What the ways an Invite may offer stand on, followed while the picker
/// stands: how the Serving listener stands, the Server's configured persistent
/// hostnames (`serving.hostnames`), and the Client's own Server's Relays, each
/// as the Server last pictured them.
#[derive(Clone, Copy, Debug)]
pub(super) struct ServeWays<'a> {
    pub(super) listener: &'a ListenerState,
    pub(super) relays: &'a RelayOverlay,
    selected: &'a Choices,
    sources: Option<&'a crate::protocol::InviteSources>,
    pub(super) configured_hostnames: &'a [String],
}

impl<'a> ServeWays<'a> {
    pub(super) fn selecting(mut self, selected: &'a Choices) -> Self {
        self.selected = selected;
        self
    }
    pub(super) fn observed(mut self, sources: &'a crate::protocol::InviteSources) -> Self {
        self.sources = Some(sources);
        self
    }
    #[cfg(test)]
    pub(super) fn of(listener: &'a ListenerState, relays: &'a RelayOverlay) -> Self {
        Self {
            listener,
            selected: Choices::empty(),
            sources: None,
            relays,
            configured_hostnames: &[],
        }
    }

    pub(super) fn with_hostnames(
        listener: &'a ListenerState,
        relays: &'a RelayOverlay,
        configured_hostnames: &'a [String],
    ) -> Self {
        Self {
            listener,
            selected: Choices::empty(),
            sources: None,
            relays,
            configured_hostnames,
        }
    }
}

/// The keys `/serve` offers of the Client's own Server's software-backed
/// identity key, each only while the line saying it is drawn.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ServeIdentityKeys {
    /// Moves the key to hardware, where hardware could keep it.
    pub(super) move_to_hardware: bool,
    /// Keeps the Notice saying hardware could keep it dismissed for good,
    /// where that Notice stands.
    pub(super) dismiss_notice: bool,
}

/// One request the picker sent the Client's own Server — to prepare Serving,
/// or to issue an Invite — told apart from every other so its answer reaches
/// only what asked for it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ServeRequest(u64);

#[derive(Clone, Debug)]
pub(super) struct ServeOverlay {
    state: ServeOverlayState,
    /// The Invite this Client last issued, kept while it stands whether or not
    /// the overlay is open.
    invite: Option<ShownInvite>,
    /// Active or concluded experimental interactive pairing session on `D`,
    /// opened only by explicit user action while a live invite offers a relay.
    interactive: Option<DesktopInteractiveSession>,
    /// Pending replacement invite request triggered after uncertain delivery.
    interactive_replacement: Option<(ServeRequest, PeerGrant)>,
    /// The window over whichever list the overlay stands on: the Peers, the
    /// rows of a Grant, or the ways an Invite may offer.
    window: ListWindow,
    last_request: u64,
    /// The way whose row the last frame drew whole with what its key does, the
    /// keys on it and nothing over it. Given up as every frame begins.
    statement_drawn: RefCell<Option<Way>>,
    /// Whether the last frame drew the inline network-sharing disclosure and
    /// local eligible-relationships preview on `/serve` (#1292). Given up as
    /// every frame begins; `issue_request` only marks the invite reviewed when
    /// this is `true`.
    disclosure_drawn: Cell<bool>,
    /// Most recently observed eligible automatic direct addresses from the
    /// Server, used to detect when an already-issued invite has gone stale.
    live_direct_addresses: Vec<SocketAddr>,
    /// Whether Phase 1 direct ways (configured hostnames, invite-only
    /// hostnames, manual IP endpoints) are exposed in the `/serve` picker.
    /// Defaults to `true` after the coordinated Phase 1 cutover (#1177).
    staged_direct_ways: bool,
}

impl Default for ServeOverlay {
    fn default() -> Self {
        Self {
            state: ServeOverlayState::default(),
            invite: None,
            interactive: None,
            interactive_replacement: None,
            window: ListWindow::default(),
            last_request: 0,
            statement_drawn: RefCell::new(None),
            disclosure_drawn: Cell::new(false),
            live_direct_addresses: Vec::new(),
            staged_direct_ways: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
enum ServeOverlayState {
    #[default]
    Closed,
    Viewing(PeersView),
    Preparing {
        request: ServeRequest,
        /// Whether Serving was off as this was asked, which turns it on.
        turns_serving_on: bool,
    },
    Issuing {
        request: ServeRequest,
        choice: Choice,
    },
    Choosing(Choice),
}

/// The view of the Peers paired with this machine, which are the shared
/// model's to list: where the keys are among them, and what is being done.
#[derive(Clone, Debug, Default)]
struct PeersView {
    /// The Peer the keys are on, by its id, once they have moved or one paired.
    focus: Option<String>,
    /// Where among the Peers the keys last stood, for them to stand by its
    /// neighbour where the Peer they were on goes.
    at: Cell<usize>,
    /// The removal asked for once, which awaits the second press that
    /// performs it.
    armed: Option<Removal>,
    /// Whether a removal asked of the Server is still to be answered.
    removing: Option<ServeRequest>,
    error: Option<String>,
    editing: Option<(PeerEdit, GrantFocus)>,
    confirm_selected: bool,
}

impl PeersView {
    /// Where among `peers` the keys stand, where there are any.
    fn focused(&self, peers: &[Peer]) -> Option<usize> {
        let last = peers.len().checked_sub(1)?;
        let index = self
            .focus
            .as_ref()
            .and_then(|focus| peers.iter().position(|peer| &peer.id == focus))
            .unwrap_or_else(|| self.at.get().min(last));
        self.at.set(index);
        Some(index)
    }

    /// Moves the keys `step` Peers on, round past either end.
    fn step(&mut self, peers: &[Peer], step: isize) {
        let Some(index) = self.focused(peers) else {
            return;
        };
        let index = (index.cast_signed() + step)
            .rem_euclid(peers.len().cast_signed())
            .cast_unsigned();
        self.focus = Some(peers[index].id.clone());
        self.at.set(index);
    }
}

/// The Invite this Client last issued, as the view shows it.
#[derive(Clone, Debug)]
struct ShownInvite {
    invite: IssuedInvite,
    /// What whoever redeems it may do here.
    grant: PeerGrant,
    /// Single fixed issued invite string paired with the listener/address
    /// fingerprint at issuance, shared across copy, QR, and interactive
    /// delivery and used for stale-invite detection without mutating the
    /// invite string.
    fixed: FixedIssuedInvite,
    /// What ended it, where something has.
    ended: Option<InviteEnded>,
    /// The Peer that redeemed it, where one has.
    paired: Option<PairedPeer>,
    /// The Invite drawn as a QR code in place of the overlay, where the reader
    /// asked for it, or why it could not be drawn.
    qr_code: Option<Result<InviteQrCode, String>>,
}

/// The Peer that redeemed the Invite shown.
#[derive(Clone, Debug)]
struct PairedPeer {
    peer: Peer,
    /// Whether the Peers have been heard listed with it among them, so that
    /// one listed without it says it is gone.
    listed: bool,
}

/// The editor of a Grant, as a frame draws it.
#[derive(Clone, Copy, Debug)]
pub(super) struct GrantEditorView<'a> {
    pub(super) confirm_selected: bool,
    pub(super) edit: Option<&'a PeerEdit>,
    /// The Peer whose Grant it is; none for an Invite's.
    pub(super) peer_id: Option<&'a str>,
    pub(super) draft: &'a GrantDraft,
    pub(super) focus: GrantFocus,
    /// Deliberate review text shown whenever the draft expands `network:read`.
    pub(super) network_read_review: Option<NetworkReadReview>,
    /// Whether the user has pressed Enter once after seeing the review and is
    /// now confirming the `network:read` expansion with a second Enter.
    pub(super) network_read_review_armed: bool,
    /// Why it was not saved, where it was refused.
    pub(super) refusal: Option<&'a str>,
    pub(super) saving: bool,
}

/// The one change of what a Peer may do that saving its editor asks for.
#[derive(Clone, Debug)]
pub(super) struct SavedGrant {
    pub(super) request: ServeRequest,
    pub(super) peer_id: String,
    pub(super) update: UpdatePeerRequest,
}

/// What takes the keys while `/serve` is open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ServeInputMode {
    /// The view of the Peers.
    Peers,
    /// The view, with one Peer's removal armed, or every Peer's.
    RemovalArmed {
        every: bool,
    },
    EndInviteArmed,
    /// The Invite drawn as a QR code.
    QrCode,
    /// Typing the `L -> D` verification code during interactive pairing.
    InteractiveCode,
    /// Interactive pairing closed with uncertain delivery; offers immediate
    /// replacement (`r`) or back (`Esc`).
    InteractiveUncertain,
    /// Interactive pairing waiting on peer/handshake/conclusion (`Esc` cancels
    /// or goes back).
    InteractiveWaiting,
    /// The editor of a Grant.
    Grant,
    /// The picker, with what can be done on the row the keys are on.
    Ways(Option<WayAction>),
    /// Inline entry of a one-invite hostname or manual IP endpoint in `/serve`.
    DirectExtraEntry(DirectExtraKind),
    /// The Server is being waited on.
    Waiting,
}

/// Which one-invite direct extra the reader is adding in `/serve`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DirectExtraKind {
    /// An invite-only direct hostname (`HOST` or `HOST:PORT`).
    Hostname,
    /// A manual direct IP endpoint (`IP:PORT` or `[IPv6]:PORT`).
    ManualIp,
}

/// Inline prompt state for adding an invite-only hostname or manual IP
/// endpoint in `/serve`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DirectExtraPrompt {
    pub(super) kind: DirectExtraKind,
    pub(super) buffer: String,
}

/// What stands in place of the overlay while the reader has the Invite shown
/// as a QR code.
#[derive(Clone, Copy, Debug)]
pub(super) enum QrCodeView<'a> {
    Code(&'a InviteQrCode),
    /// The Invite could not be drawn, and why.
    Undrawable(&'a str),
    /// The Invite ended other than by being redeemed, so its code is down.
    Ended(InviteEnded),
}

/// What ended the Invite on screen, whichever surface it came to that by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InviteEnded {
    /// A later one replaced it, here or anywhere else.
    Replaced,
    Expired,
    Spent,
    /// Serving stopped, its listener moved, or every Peer was removed.
    Discarded,
    /// The Server that issued it has gone, and held it in memory alone.
    ServerGone,
}

impl InviteEnded {
    /// Why it no longer works, alone.
    pub(super) fn why(self) -> &'static str {
        match self {
            Self::Replaced => "A newer invite has replaced this one",
            Self::Expired => "It expired unredeemed",
            Self::Spent => "It has been redeemed",
            Self::Discarded => {
                "Serving stopped, its listener moved, or every peer was removed, which ends every \
                 invite"
            }
            Self::ServerGone => "The server has restarted, so this invite is gone",
        }
    }

    /// What is said in its place: that it is dead, why, and how to get another.
    pub(super) fn said(self) -> &'static str {
        match self {
            Self::Replaced => {
                "A newer invite has replaced this one. Press i to issue another, which replaces \
                 that one in turn"
            }
            Self::Expired => "It expired unredeemed. Press i to issue another",
            Self::Spent => "It has been redeemed, so it is finished. Press i to issue another",
            Self::Discarded => {
                "Serving stopped, its listener moved, or every peer was removed, which ends every \
                 invite. Press i to issue another"
            }
            Self::ServerGone => {
                "The server has restarted, so this invite and its code are gone. Press i to issue \
                 another"
            }
        }
    }
}

/// Which row of the picker holds focus.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum CandidateFocus {
    /// The single automatic direct-ways toggle replacing per-IP checkboxes.
    AutomaticDirect,
    /// An explicit staged invite-only hostname or manual IP endpoint.
    StagedExtra(String),
    Host,
    /// A WSL or Relay row.
    Way(Way),
}

/// What one candidate row of `/serve`'s picker represents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CandidateKind {
    /// All eligible live listener addresses (plus configured hostnames when
    /// staged direct ways are enabled), included together by default and
    /// omitted from this invite alone when unchecked (ADR-0119, #1176).
    AutomaticDirect {
        addresses: Vec<SocketAddr>,
        configured_hostnames: Vec<String>,
    },
    /// An explicit invite-only hostname or manual IP endpoint.
    StagedExtra {
        kind: DirectExtraKind,
        label: String,
    },
    Unavailable(Source),
    /// A single WSL or Relay way.
    Way(Way),
}

/// What the reader has chosen of the ways an Invite may offer. Automatic
/// direct ways (all eligible listener addresses + configured hostnames) are
/// offered together unless omitted for this invite alone; Relays are offered
/// unless left out, and WSL follows its opt-in / WSL-only rule.
#[derive(Clone, Debug)]
struct Choice {
    /// The machine's own addresses, as found when the picker opened, listed
    /// while the Serving listener listens.
    addresses: Vec<Way>,
    drawn: RefCell<Option<DrawnSources>>,

    /// Explicit invite-only direct hostnames (`HOST` or `HOST:PORT`) added to
    /// this invite in staged mode.
    invite_only_hostnames: Vec<crate::protocol::HostnameSpec>,
    /// Explicit manual direct IP endpoints (`IP:PORT` or `[IPV6]:PORT`) added
    /// to this invite in staged mode.
    manual_ips: Vec<crate::protocol::ManualIpEndpoint>,
    /// The host-only WSL way, where WSL serving is listening.
    wsl: Option<Way>,
    /// The row the keys are on, once they have moved.
    focus: Option<CandidateFocus>,
    /// Where among the ways the keys last stood, for them to stand by its
    /// neighbour where the way they were on goes.
    at: Cell<usize>,
    error: Option<String>,
    /// What the Relay list last handed back of the Relay it was asked about.
    relay_note: Option<RelayNote>,
    /// Whether beginning the Invite turned Serving on, which it stays.
    turned_serving_on: bool,
    /// What whoever redeems the Invite may do here.
    grant: GrantDraft,
    /// That as it is being changed, where its editor stands over the picker,
    /// along with whether any `network:read` expansion has been reviewed.
    granting: Option<(GrantDraft, GrantFocus, bool)>,
    /// Inline text entry for adding a one-invite hostname or manual IP.
    adding_extra: Option<DirectExtraPrompt>,
    /// Serving-side reviewed connection-sharing choice (`true` by default on
    /// ordinary fresh supported pairings; #1274, #1292).
    network_sharing: bool,
    /// Whether the user explicitly toggled `network_sharing` in this flow.
    network_sharing_explicit: bool,
    /// Whether the user explicitly changed `network:read` in this flow.
    network_read_explicit: bool,
}

impl Default for Choice {
    fn default() -> Self {
        Self {
            addresses: Vec::new(),
            drawn: RefCell::default(),

            invite_only_hostnames: Vec::new(),
            manual_ips: Vec::new(),
            wsl: None,

            focus: None,
            at: Cell::default(),
            error: None,
            relay_note: None,
            turned_serving_on: false,
            grant: GrantDraft::new(PeerGrantPreset::Operate.grant()),
            granting: None,
            adding_extra: None,
            network_sharing: true,
            network_sharing_explicit: false,
            network_read_explicit: false,
        }
    }
}

/// What is said of the Relay at `address`, beneath its row, or beneath the ways
/// where it has none. It stands until the next key the reader presses, or, of a
/// Relay added whose listing failed, until a picture has been taken since.
#[derive(Clone, Debug)]
struct RelayNote {
    address: String,
    notes: Vec<ListNote>,
    /// The pictures of the Relays taken when its listing failed, for a Relay
    /// added: one taken after these says whether it stands.
    awaits_row_past: Option<u64>,
}

/// Facts in the last picker frame. A push and Enter may arrive in one batch.
#[derive(Clone, Debug, PartialEq)]
struct DrawnSources {
    listener: ListenerState,
    udp: Option<(SocketAddr, bool)>,
    addresses: Vec<SocketAddr>,
    names: Vec<String>,
    host: Option<Way>,
}

impl Choice {
    fn observed(&self, ways: ServeWays<'_>, staged: bool) -> DrawnSources {
        DrawnSources {
            listener: ways.listener.clone(),
            udp: ways.sources.and_then(|s| s.udp),
            addresses: self.live_addresses(ways),
            names: if staged {
                ways.configured_hostnames.to_vec()
            } else {
                vec![]
            },
            host: self.wsl.clone(),
        }
    }

    /// Where among `candidates` the keys stand: on the row they are on,
    /// wherever that has moved, or — where it has gone — where it stood.
    fn focused(&self, candidates: &[CandidateWay]) -> usize {
        let index = self
            .focus
            .as_ref()
            .and_then(|focus| {
                candidates
                    .iter()
                    .position(|candidate| &candidate.focus_key() == focus)
            })
            .unwrap_or_else(|| self.at.get().min(candidates.len().saturating_sub(1)));
        self.at.set(index);
        index
    }

    /// Puts the keys on the row at `index` among `candidates`.
    fn focus_on(&mut self, candidates: &[CandidateWay], index: usize) {
        self.focus = candidates.get(index).map(CandidateWay::focus_key);
        self.at.set(index);
    }

    /// Live eligible automatic listener addresses stamped with the current open
    /// listener port, deduplicated and sorted.
    fn live_addresses(&self, ways: ServeWays<'_>) -> Vec<SocketAddr> {
        invite_ways::addresses(
            ways.listener,
            self.addresses.iter().filter_map(|w| {
                if let Way::Direct(a) = w {
                    Some(*a)
                } else {
                    None
                }
            }),
        )
    }

    /// The rows the picker lists: one automatic direct-ways toggle (replacing
    /// per-IP checkboxes) while the Serving listener is open with eligible
    /// addresses (plus configured hostnames when staged mode is enabled),
    /// then optional WSL, then the Server's Relays.
    fn candidates(&self, ways: ServeWays<'_>, staged_direct_ways: bool) -> Vec<CandidateWay> {
        let live_addresses = self.live_addresses(ways);
        let configured_hostnames = if staged_direct_ways && ways.listener.reachable_by_others() {
            ways.configured_hostnames.to_vec()
        } else {
            Vec::new()
        };
        let mut automatic = Vec::new();
        if !live_addresses.is_empty() || !configured_hostnames.is_empty() {
            let mut notes = Vec::new();
            if !ways.selected.network {
                notes.push(ListNote {
                    text: OMIT_AUTOMATIC_DIRECT_NOTE.to_owned(),
                    failed: false,
                });
            } else if live_addresses.len() == 1 && configured_hostnames.is_empty() {
                // Single live address is shown inline on the toggle row so tight
                // terminals keep following relay rows in view.
            } else {
                if !live_addresses.is_empty() {
                    let preview = live_addresses
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    notes.push(ListNote {
                        text: format!("direct TCP: {preview}"),
                        failed: false,
                    });
                }
                if !configured_hostnames.is_empty() {
                    notes.push(ListNote {
                        text: format!("configured hostnames: {}", configured_hostnames.join(", ")),
                        failed: false,
                    });
                }
            }
            if let Some((udp, _)) = ways.sources.and_then(|s| s.udp) {
                notes.push(ListNote {
                    text: format!("UDP listener · {udp}"),
                    failed: false,
                })
            }
            automatic.push(CandidateWay {
                kind: CandidateKind::AutomaticDirect {
                    addresses: live_addresses,
                    configured_hostnames,
                },
                chosen: ways.selected.network,
                withheld: None,
                action: Some(WayAction::ToggleOffered),
                notes,
            });
        }
        let missing = |source| CandidateWay {
            kind: CandidateKind::Unavailable(source),
            chosen: true,
            withheld: None,
            action: Some(WayAction::ToggleOffered),
            notes: vec![],
        };
        if automatic.is_empty() && ways.selected.network {
            automatic.push(missing(Source::Network))
        }
        if staged_direct_ways {
            for manual in &self.manual_ips {
                automatic.push(CandidateWay {
                    kind: CandidateKind::StagedExtra {
                        kind: DirectExtraKind::ManualIp,
                        label: manual.to_string(),
                    },
                    chosen: true,
                    withheld: None,
                    action: Some(WayAction::RemoveExtra),
                    notes: vec![ListNote {
                        text: "manual direct TCP endpoint".to_owned(),
                        failed: false,
                    }],
                });
            }
            for spec in &self.invite_only_hostnames {
                automatic.push(CandidateWay {
                    kind: CandidateKind::StagedExtra {
                        kind: DirectExtraKind::Hostname,
                        label: spec.to_string(),
                    },
                    chosen: true,
                    withheld: None,
                    action: Some(WayAction::RemoveExtra),
                    notes: vec![ListNote {
                        text: "invite-only hostname".to_owned(),
                        failed: false,
                    }],
                });
            }
        }
        let relays: Vec<CandidateWay> = ways
            .relays
            .held_relays()
            .iter()
            .map(|relay| {
                let way = Way::Relay(relay.address.clone());
                let withheld = RelayWithheld::of(relay);
                CandidateWay {
                    chosen: withheld.is_none() && ways.selected.relays.contains(&relay.address),
                    withheld,
                    action: WayAction::of(
                        withheld,
                        ways.relays.under_way(&relay.address).is_some(),
                    ),
                    notes: {
                        let mut notes = self.notes_on(&relay.address, withheld, ways.relays);
                        if relay.state == crate::protocol::RelayState::Unreachable {
                            notes.push(ListNote {
                                text: "Unreachable".into(),
                                failed: true,
                            })
                        }
                        notes
                    },
                    kind: CandidateKind::Way(way),
                }
            })
            .collect();
        let wsl = self.wsl.as_ref().map(|way| CandidateWay {
            chosen: ways.selected.wsl,
            kind: CandidateKind::Way(way.clone()),
            withheld: None,
            action: Some(WayAction::ToggleOffered),
            notes: vec![ListNote {
                text: invite_ways::HOST_ONLY.into(),
                failed: false,
            }],
        });
        let mut rows: Vec<_> = automatic.into_iter().chain(wsl).chain(relays).collect();
        if ways.selected.wsl && self.wsl.is_none() {
            rows.push(missing(Source::Wsl))
        }
        for a in &ways.selected.relays {
            if !ways
                .relays
                .held_relays()
                .iter()
                .any(|r| r.address == *a && invite_ways::eligible(r))
            {
                rows.push(missing(Source::Relay(a.clone())));
            }
        }
        if let Some(warning) = ways.selected.warning(
            ways.relays.held_relays(),
            !self.manual_ips.is_empty() || !self.invite_only_hostnames.is_empty(),
        ) && let Some(row) = rows.iter_mut().find(|r| r.chosen)
        {
            row.notes.push(ListNote {
                text: warning.into(),
                failed: true,
            });
        }
        rows
    }

    /// Builds the shared [`StagedInviteDraft`] snapshot for staged Phase 1
    /// invite validation and cutover readiness.
    fn staged_draft(&self, ways: ServeWays<'_>) -> StagedInviteDraft {
        let configured_hostnames = ways
            .configured_hostnames
            .iter()
            .filter_map(|raw| crate::protocol::HostnameSpec::parse(raw).ok())
            .collect();
        let relays = ways
            .relays
            .held_relays()
            .iter()
            .filter(|relay| {
                invite_ways::eligible(relay) && ways.selected.relays.contains(&relay.address)
            })
            .map(|relay| relay.address.clone())
            .collect();
        let wsl_port = self.wsl.as_ref().and_then(|way| match way {
            Way::Wsl { port } => Some(*port),
            _ => None,
        });
        StagedInviteDraft {
            listener: ways.listener.clone(),
            automatic_ips: self.live_addresses(ways),
            configured_hostnames,
            omit_automatic_direct: !ways.selected.network,
            invite_only_hostnames: self.invite_only_hostnames.clone(),
            manual_ips: self.manual_ips.clone(),
            relays,
            wsl_port,
            wsl_choice: Some(ways.selected.wsl),
        }
    }

    /// What the row of the Relay at `address` says beneath it, withheld as
    /// `withheld` says: what the Relay list last handed back of it, and then
    /// how a login it needs stands, if that says anything else.
    fn notes_on(
        &self,
        address: &str,
        withheld: Option<RelayWithheld>,
        relays: &RelayOverlay,
    ) -> Vec<ListNote> {
        let standing = (withheld == Some(RelayWithheld::LoginNeeded))
            .then(|| relays.login_standing(address))
            .flatten();
        self.relay_note
            .iter()
            .filter(|note| note.address == address)
            .flat_map(|note| note.notes.iter().cloned())
            .filter(|note| standing.as_ref() != Some(note))
            .chain(standing.clone())
            .collect()
    }

    /// Whether what is said is of a Relay added that has no row only because
    /// no picture has been taken since its listing failed.
    fn awaits_row(&self, relays: &RelayOverlay) -> bool {
        self.relay_note.as_ref().is_some_and(|note| {
            note.awaits_row_past == Some(relays.pictures_taken())
                && relays.held(&note.address).is_none()
        })
    }

    /// Whether a Relay the `relays` hold has a row for what is said of it.
    fn relay_note_has_a_row(&self, relays: &RelayOverlay) -> bool {
        self.relay_note
            .as_ref()
            .is_some_and(|note| relays.held(&note.address).is_some())
    }
}

/// A candidate row in `/serve`'s picker, and whether the reader has it offered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateWay {
    pub(super) kind: CandidateKind,
    pub(super) chosen: bool,
    /// Why an Invite cannot offer it, where it cannot.
    pub(super) withheld: Option<RelayWithheld>,
    /// What can be done on its row, where anything can.
    pub(super) action: Option<WayAction>,
    /// What its row says beneath it of what was done there and how a login
    /// there stands.
    pub(super) notes: Vec<ListNote>,
}

impl CandidateWay {
    /// Focus identity for this candidate row.
    pub(super) fn focus_key(&self) -> CandidateFocus {
        match &self.kind {
            CandidateKind::AutomaticDirect { .. } => CandidateFocus::AutomaticDirect,
            CandidateKind::StagedExtra { label, .. } => CandidateFocus::StagedExtra(label.clone()),
            CandidateKind::Unavailable(Source::Network) => CandidateFocus::AutomaticDirect,
            CandidateKind::Unavailable(Source::Relay(a)) => {
                CandidateFocus::Way(Way::Relay(a.clone()))
            }
            CandidateKind::Way(Way::Wsl { .. }) | CandidateKind::Unavailable(Source::Wsl) => {
                CandidateFocus::Host
            }
            CandidateKind::Way(way) => CandidateFocus::Way(way.clone()),
        }
    }

    /// Underlying single `Way` for WSL and Relay rows (`None` for the grouped
    /// automatic direct-ways toggle or staged extras).
    pub(super) fn single_way(&self) -> Option<&Way> {
        match &self.kind {
            CandidateKind::AutomaticDirect { .. }
            | CandidateKind::StagedExtra { .. }
            | CandidateKind::Unavailable(_) => None,
            CandidateKind::Way(way) => Some(way),
        }
    }

    /// Primary label rendered for this candidate row.
    pub(super) fn label(&self) -> String {
        match &self.kind {
            CandidateKind::AutomaticDirect {
                addresses,
                configured_hostnames,
            } => {
                if !self.chosen {
                    return "Automatic direct ways (omitted from this invite)".to_owned();
                }
                if addresses.len() == 1 && configured_hostnames.is_empty() {
                    return format!("Automatic direct ways ({})", addresses[0]);
                }
                let mut parts = Vec::new();
                if !addresses.is_empty() {
                    parts.push(if addresses.len() == 1 {
                        "1 address".to_owned()
                    } else {
                        format!("{} addresses", addresses.len())
                    });
                }
                if !configured_hostnames.is_empty() {
                    parts.push(if configured_hostnames.len() == 1 {
                        "1 configured hostname".to_owned()
                    } else {
                        format!("{} configured hostnames", configured_hostnames.len())
                    });
                }
                format!("Automatic direct ways ({})", parts.join(", "))
            }
            CandidateKind::StagedExtra { label, .. } => label.clone(),
            CandidateKind::Unavailable(source) => format!(
                "{} unavailable · clear selection",
                match source {
                    Source::Network => "Network addresses",
                    Source::Wsl => "Windows and WSL",
                    Source::Relay(a) => a,
                }
            ),
            CandidateKind::Way(way) => way.to_string(),
        }
    }

    /// What must be said on this row before its action can be taken.
    pub(super) fn statement(&self) -> Option<&'static str> {
        (self.action == Some(WayAction::ServeThrough)).then_some(REACHABLE)
    }
}

/// What can be done on a row of the picker, with what names it wherever it is
/// invoked from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WayAction {
    /// Offers a way left out, and leaves out one offered.
    ToggleOffered,
    /// Begins a login at the Relay.
    BeginLogin,
    /// Shows again the login under way at the Relay.
    ShowLogin,
    /// Serves through the Relay.
    ServeThrough,
    /// Removes an added one-invite hostname or manual IP endpoint.
    RemoveExtra,
}

impl WayAction {
    /// What can be done on the row of a Relay withheld as `withheld` says:
    /// nothing, where that is for the address it stands at.
    pub(super) fn of(withheld: Option<RelayWithheld>, login_under_way: bool) -> Option<Self> {
        match withheld {
            None => Some(Self::ToggleOffered),
            Some(RelayWithheld::AddressUnusable) => None,
            Some(RelayWithheld::LoginNeeded) if login_under_way => Some(Self::ShowLogin),
            Some(RelayWithheld::LoginNeeded) => Some(Self::BeginLogin),
            Some(RelayWithheld::NotServedThrough) => Some(Self::ServeThrough),
        }
    }

    /// The command that takes it.
    pub(super) fn command(self) -> SemanticCommandId {
        match self {
            Self::ToggleOffered | Self::RemoveExtra => SemanticCommandId::ServeToggleAddress,
            Self::BeginLogin | Self::ShowLogin => SemanticCommandId::ServeRelayLogin,
            Self::ServeThrough => SemanticCommandId::ServeRelayServeThrough,
        }
    }

    /// What the keys say it does.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::ToggleOffered => "toggle",
            Self::BeginLogin => "log in",
            Self::ShowLogin => "show login",
            Self::ServeThrough => "Serve through",
            Self::RemoveExtra => "remove",
        }
    }
}

/// How many Rows each part of the picker takes for a frame, wrapped.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ServePickerNeeds {
    /// The Rows inside the box.
    pub(super) height: usize,
    pub(super) listener: usize,
    /// The way the keys are on, its name wrapped whole.
    pub(super) focused_way: usize,
    /// What must be said on that row before its action can be taken.
    pub(super) statement: usize,
    /// Notes attached to the focused row, kept whole ahead of optional
    /// listener prose on ultra-tight boxes. Direct-address previews are capped
    /// to a single summary line so all-peer disclosure is never pushed out at
    /// 80 × 24 even with many addresses.
    pub(super) focused_notes: usize,
    pub(super) too_small: usize,
    /// That beginning the Invite turned Serving on.
    pub(super) turned_on: usize,
    /// What whoever redeems the Invite may do here.
    pub(super) grant: usize,
    /// Inline network-sharing disclosure and local eligible-relationships preview.
    pub(super) sharing_disclosure: usize,
    pub(super) no_relay: usize,
    pub(super) no_way: usize,
    /// What went wrong, and what has no row to be said on.
    pub(super) said: usize,
    pub(super) keys: usize,
}

/// How a frame shares its Rows among the parts of the picker. The row the keys
/// are on comes first, with what must be said on it if the box can hold both:
/// that is the one thing the key is not taken without. Each other part is
/// whole or not there, as a sentence cut short can mislead, and goes in the
/// order the reader can least do without it; what is left over goes to the
/// other ways.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ServePickerLayout {
    /// The Rows of the row the keys are on and all it must say, where it must
    /// say anything and the box can hold both.
    must_show: Option<usize>,
    /// The Rows given to saying the terminal is too small, which is cut short
    /// rather than left out.
    pub(super) too_small: usize,
    pub(super) keys: bool,
    pub(super) said: bool,
    pub(super) no_way: bool,
    pub(super) turned_on: bool,
    pub(super) grant: bool,
    pub(super) sharing_disclosure: bool,
    pub(super) heading: bool,
    pub(super) no_relay: bool,
    pub(super) listener: bool,
    /// The Rows given to the ways, the row the keys are on among them.
    pub(super) ways: usize,
}

impl ServePickerLayout {
    /// Whether a box `height` Rows tall can hold a way `focused_way` Rows long
    /// and the `statement` Rows beneath it, as [`Self::of`] would lay them out.
    /// A row with no statement has nothing that must fit.
    pub(super) fn statement_fits(focused_way: usize, statement: usize, height: usize) -> bool {
        statement == 0 || focused_way + statement <= height
    }

    /// Whether a frame showing `entries` from among those in `shown`, the keys
    /// on the one at `focused`, shows its name and all it must say.
    pub(super) fn shows_statement(
        &self,
        entries: &[WindowEntry],
        shown: &Range<usize>,
        focused: usize,
    ) -> bool {
        self.must_show.is_some_and(|must_show| {
            shown.contains(&focused)
                && entries[shown.start..focused]
                    .iter()
                    .map(|entry| entry.rows)
                    .sum::<usize>()
                    + must_show
                    <= self.ways
        })
    }

    pub(super) fn of(needs: ServePickerNeeds) -> Self {
        let statement_fits = Self::statement_fits(needs.focused_way, needs.statement, needs.height);
        let mut left = needs.height;
        let too_small = if statement_fits {
            0
        } else {
            needs.too_small.min(left)
        };
        left -= too_small;
        let held = if statement_fits {
            needs.focused_way + needs.statement
        } else {
            needs.focused_way
        }
        .min(left);
        left -= held;
        let mut whole = |rows: usize| {
            let fits = rows <= left;
            if fits {
                left -= rows;
            }
            fits
        };
        let keys = whole(needs.keys);
        let turned_on = whole(needs.turned_on);
        let said = whole(needs.said);
        let no_way = whole(needs.no_way);
        let grant = whole(needs.grant);
        let heading = whole(1);
        // Reserve pre-issuance listener disclosure before optional `no_relay`
        // prose so all-peer disclosure is never dropped at 80 × 24, yielding
        // only on ultra-narrow boxes where the focused row's notes and error
        // text need the remaining rows.
        let listener = if needs.listener + needs.focused_notes <= left {
            left -= needs.listener;
            true
        } else {
            false
        };
        let sharing_disclosure = if needs.sharing_disclosure <= left {
            left -= needs.sharing_disclosure;
            true
        } else {
            false
        };
        let no_relay = if needs.no_relay <= left {
            left -= needs.no_relay;
            true
        } else {
            false
        };
        Self {
            must_show: (needs.statement > 0 && statement_fits).then_some(held),
            too_small,
            keys,
            said,
            no_way,
            turned_on,
            grant,
            sharing_disclosure,
            heading,
            no_relay,
            listener,
            ways: held + left,
        }
    }
}

impl ServeOverlay {
    pub(super) fn invalidate_identity(&mut self) {
        let reopen = self.is_open();
        *self = Self {
            last_request: self.last_request,
            ..Self::default()
        };
        if reopen {
            self.open();
        }
    }
    /// Opens the view of the Peers, which asks nothing of the Server.
    pub(super) fn open(&mut self) {
        self.forget_frame();
        self.window.open();
        self.state = ServeOverlayState::Viewing(PeersView::default());
    }

    /// Begins an Invite, answering the preparation it asks for, which
    /// `turns_serving_on` where it is off.
    pub(super) fn begin_invite(&mut self, turns_serving_on: bool) -> ServeRequest {
        self.forget_frame();
        let request = self.issue();
        self.state = ServeOverlayState::Preparing {
            request,
            turns_serving_on,
        };
        request
    }

    /// Whether beginning the Invite whose ways are being chosen turned Serving
    /// on, so that going back leaves on what was off.
    pub(super) fn turned_serving_on(&self) -> bool {
        matches!(&self.state, ServeOverlayState::Choosing(choice) if choice.turned_serving_on)
    }

    /// The same of the one being prepared.
    fn turns_serving_on(&self) -> bool {
        matches!(
            self.state,
            ServeOverlayState::Preparing {
                turns_serving_on: true,
                ..
            }
        )
    }

    pub(super) fn issue(&mut self) -> ServeRequest {
        self.last_request += 1;
        ServeRequest(self.last_request)
    }

    /// Whether the preparation `request` asked for is the one awaited.
    pub(super) fn awaits_preparation(&self, request: ServeRequest) -> bool {
        matches!(self.state, ServeOverlayState::Preparing { request: awaited, .. } if awaited == request)
    }

    /// Steps back from issuing an Invite to the view, and closes that. An
    /// Invite that no longer works has been seen to have ended by then, so it
    /// goes with it.
    pub(super) fn back(&mut self) {
        match self.state {
            ServeOverlayState::Closed | ServeOverlayState::Viewing(_) => self.close(),
            ServeOverlayState::Preparing { .. }
            | ServeOverlayState::Issuing { .. }
            | ServeOverlayState::Choosing(_) => self.open(),
        }
    }

    pub(super) fn disconnect(&mut self) {
        self.invite = None;
        self.close();
    }

    fn close(&mut self) {
        self.state = ServeOverlayState::Closed;
        self.hide_qr_code();
        self.interactive = None;
        self.interactive_replacement = None;
        if self.invite_ended().is_some() {
            self.invite = None;
        }
    }

    /// What takes the keys, as `ways` stand now.
    pub(super) fn input_mode(&self, ways: ServeWays<'_>) -> ServeInputMode {
        match &self.state {
            ServeOverlayState::Closed
            | ServeOverlayState::Preparing { .. }
            | ServeOverlayState::Issuing { .. } => ServeInputMode::Waiting,
            _ if self.grant_editor().is_some() => ServeInputMode::Grant,
            ServeOverlayState::Choosing(choice) if choice.adding_extra.is_some() => {
                ServeInputMode::DirectExtraEntry(
                    choice.adding_extra.as_ref().expect("checked is_some").kind,
                )
            }
            ServeOverlayState::Choosing(_) => ServeInputMode::Ways(self.focused_action(ways)),
            ServeOverlayState::Viewing(_) if self.interactive.is_some() => {
                let session = self.interactive.as_ref().expect("checked is_some");
                if session.is_awaiting_code_input() {
                    ServeInputMode::InteractiveCode
                } else if session.is_uncertain_delivery() {
                    ServeInputMode::InteractiveUncertain
                } else {
                    ServeInputMode::InteractiveWaiting
                }
            }
            ServeOverlayState::Viewing(_) if self.qr_code().is_some() => ServeInputMode::QrCode,
            ServeOverlayState::Viewing(_) if self.ending_invite() => ServeInputMode::EndInviteArmed,
            ServeOverlayState::Viewing(view) if view.armed.is_some() => {
                ServeInputMode::RemovalArmed {
                    every: self.removes_every(),
                }
            }
            ServeOverlayState::Viewing(_) => ServeInputMode::Peers,
        }
    }

    /// Whether explicit interactive pairing can be opened for the currently
    /// shown invite (requires local `interactive_pairing` opt-in AND a live
    /// invite offering at least one relay).
    pub(super) fn can_open_interactive(&self, interactive_enabled: bool) -> bool {
        if !interactive_enabled || self.interactive.is_some() {
            return false;
        }
        let Some(shown) = self.shown() else {
            return false;
        };
        shown.ended.is_none()
            && shown
                .invite
                .ways
                .iter()
                .any(|way| matches!(way, Way::Relay(_)))
    }

    /// Explicitly opens ONE interactive pairing attempt on `D` for the live
    /// invite shown. Refuses cleanly when `interactive_pairing` is off or no
    /// live relay-offering invite stands.
    pub(super) fn open_interactive(
        &mut self,
        interactive_enabled: bool,
    ) -> Result<OpenInteractiveDesktopRequest, String> {
        if !interactive_enabled {
            return Err(
                "Interactive pairing is turned off in Experimental settings on this server."
                    .to_owned(),
            );
        }
        if self.interactive.is_some() {
            return Err(
                "An interactive pairing attempt is already open; cancel or finish it first."
                    .to_owned(),
            );
        }
        let Some(shown) = self.shown() else {
            return Err(
                "Issue an invite offering a relay before starting interactive pairing.".to_owned(),
            );
        };
        if shown.ended.is_some() {
            return Err("This invite is no longer live; issue a fresh invite first.".to_owned());
        }
        let offered_relays: Vec<String> = shown
            .invite
            .ways
            .iter()
            .filter_map(|way| match way {
                Way::Relay(address) => Some(address.clone()),
                _ => None,
            })
            .collect();
        if offered_relays.is_empty() {
            return Err(
                "Interactive pairing requires an invite offering at least one shared relay."
                    .to_owned(),
            );
        }
        let owner_id = Uuid::new_v4();
        let invite = InviteText(shown.fixed.invite().to_owned());
        self.interactive = Some(DesktopInteractiveSession::opening(
            owner_id,
            offered_relays.clone(),
        ));
        Ok(OpenInteractiveDesktopRequest {
            owner_id,
            invite,
            offered_relays,
        })
    }

    pub(super) fn interactive(&self) -> Option<&DesktopInteractiveSession> {
        self.interactive.as_ref()
    }

    pub(super) fn interactive_mut(&mut self) -> Option<&mut DesktopInteractiveSession> {
        self.interactive.as_mut()
    }

    /// Clears the interactive pairing screen (wiping displayed codes and typed
    /// input). Returns `None` if not in interactive mode,
    /// `Some(Some(owner_id))` if a live server attempt must be cancelled, or
    /// `Some(None)` if it was already concluded.
    pub(super) fn dismiss_interactive(&mut self) -> Option<Option<Uuid>> {
        let session = self.interactive.take()?;
        self.interactive_replacement = None;
        Some(session.is_live().then(|| session.owner_id()))
    }

    pub(super) fn set_view_error(&mut self, error: String) {
        if let Some(view) = self.view_mut() {
            view.error = Some(error);
        }
    }

    /// All-peer disclosure notice shown before issuance whenever the serving
    /// listener is open on the network (ADR-0119, #1176).
    pub(super) fn disclosure_notice(&self, ways: ServeWays<'_>) -> Option<&'static str> {
        (self.is_choosing() && ways.listener.reachable_by_others()).then_some(ALL_PEER_DISCLOSURE)
    }

    /// Updates the overlay's live direct-address snapshot (for stale-invite
    /// detection without mutating an already-issued fixed invite string) and
    /// keeps an open picker's automatic direct addresses in sync.
    pub(super) fn refresh_sources(&mut self, sources: crate::protocol::InviteSources) {
        self.update_live_direct_addresses(sources.addresses);
        if let ServeOverlayState::Choosing(c) | ServeOverlayState::Issuing { choice: c, .. } =
            &mut self.state
        {
            c.wsl = sources.wsl_port.map(|port| Way::Wsl { port });
            c.error = sources.scan_error;
        }
    }
    pub(super) fn update_live_direct_addresses(&mut self, addresses: Vec<SocketAddr>) {
        let mut clean: Vec<SocketAddr> = addresses
            .into_iter()
            .filter_map(|addr| {
                DirectAddressPolicy::STANDARD
                    .normalize_socket_addr(addr)
                    .ok()
            })
            .collect();
        clean.sort_unstable();
        clean.dedup();
        self.live_direct_addresses = clean.clone();
        if let ServeOverlayState::Choosing(choice) | ServeOverlayState::Issuing { choice, .. } =
            &mut self.state
        {
            choice.addresses = clean.into_iter().map(Way::Direct).collect();
        }
    }

    /// Enables or disables Phase 1 direct ways in `/serve` (defaults to `true`
    /// after the coordinated Phase 1 cutover, #1177).
    pub(super) fn set_staged_direct_ways(&mut self, enabled: bool) {
        self.staged_direct_ways = enabled;
    }

    /// Active inline direct extra prompt, when entering an invite-only
    /// hostname or manual IP endpoint in `/serve`.
    pub(super) fn direct_extra_prompt(&self) -> Option<&DirectExtraPrompt> {
        match &self.state {
            ServeOverlayState::Choosing(choice) => choice.adding_extra.as_ref(),
            _ => None,
        }
    }

    /// Opens the inline prompt to add a one-invite hostname or manual IP
    /// endpoint when the serving listener is reachable on the network.
    pub(super) fn begin_direct_extra(&mut self, kind: DirectExtraKind, ways: ServeWays<'_>) {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return;
        };
        if !self.staged_direct_ways {
            return;
        }
        if !ways.listener.reachable_by_others() {
            choice.error = Some(
                "the serving listener is off or local-only; turn it on before adding a direct \
                 hostname or manual address"
                    .to_owned(),
            );
            return;
        }
        choice.error = None;
        choice.adding_extra = Some(DirectExtraPrompt {
            kind,
            buffer: String::new(),
        });
    }

    /// Inserts typed or pasted text into the active `/serve` direct extra prompt.
    pub(super) fn insert_direct_extra(&mut self, text: &str) {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return;
        };
        let Some(prompt) = choice.adding_extra.as_mut() else {
            return;
        };
        for ch in text.chars() {
            if !ch.is_control() {
                prompt.buffer.push(ch);
            }
        }
        choice.error = None;
    }

    /// Deletes one character from the active `/serve` direct extra prompt.
    pub(super) fn backspace_direct_extra(&mut self) {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return;
        };
        if let Some(prompt) = choice.adding_extra.as_mut() {
            prompt.buffer.pop();
            choice.error = None;
        }
    }

    /// Cancels the active `/serve` direct extra prompt without modifying the draft.
    pub(super) fn cancel_direct_extra(&mut self) {
        if let ServeOverlayState::Choosing(choice) = &mut self.state {
            choice.adding_extra = None;
            choice.error = None;
        }
    }

    /// Validates and adds the active `/serve` direct extra prompt value,
    /// closing the prompt on success or surfacing the validation error inline.
    pub(super) fn confirm_direct_extra(&mut self) {
        let (kind, raw) = {
            let ServeOverlayState::Choosing(choice) = &self.state else {
                return;
            };
            let Some(prompt) = choice.adding_extra.as_ref() else {
                return;
            };
            (prompt.kind, prompt.buffer.trim().to_owned())
        };
        let result = match kind {
            DirectExtraKind::Hostname => self.add_staged_invite_hostname(&raw),
            DirectExtraKind::ManualIp => self.add_staged_manual_ip(&raw),
        };
        if let ServeOverlayState::Choosing(choice) = &mut self.state {
            match result {
                Ok(()) => {
                    choice.adding_extra = None;
                    choice.error = None;
                }
                Err(err) => {
                    choice.error = Some(err);
                }
            }
        }
    }

    /// Adds a validated invite-only hostname to the active staged `/serve`
    /// choice.
    pub(super) fn add_staged_invite_hostname(&mut self, raw: &str) -> Result<(), String> {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return Err("Open invite creation before adding a hostname.".to_owned());
        };
        let mut draft = StagedInviteDraft {
            invite_only_hostnames: choice.invite_only_hostnames.clone(),
            ..Default::default()
        };
        draft.add_invite_only_hostname(raw)?;
        choice.invite_only_hostnames = draft.invite_only_hostnames;
        choice.error = None;
        Ok(())
    }

    /// Adds a validated manual IP endpoint to the active staged `/serve`
    /// choice.
    pub(super) fn add_staged_manual_ip(&mut self, raw: &str) -> Result<(), String> {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return Err("Open invite creation before adding a manual address.".to_owned());
        };
        let mut draft = StagedInviteDraft {
            manual_ips: choice.manual_ips.clone(),
            ..Default::default()
        };
        draft.add_manual_ip(raw)?;
        choice.manual_ips = draft.manual_ips;
        choice.error = None;
        Ok(())
    }

    /// Returns the active [`StagedInviteDraft`] when `/serve` is choosing ways.
    pub(super) fn staged_draft(&self, ways: ServeWays<'_>) -> Option<StagedInviteDraft> {
        let ServeOverlayState::Choosing(choice) = &self.state else {
            return None;
        };
        Some(choice.staged_draft(ways))
    }

    /// Current live direct-offer fingerprint for stale-invite checks.
    fn current_fingerprint(&self, ways: ServeWays<'_>) -> DirectOfferFingerprint {
        let ips = match ways.listener {
            ListenerState::Open { address } if ways.listener.reachable_by_others() => self
                .live_direct_addresses
                .iter()
                .map(|ip| {
                    let mut stamped = *ip;
                    stamped.set_port(address.port());
                    stamped
                })
                .collect(),
            _ => Vec::new(),
        };
        let hostnames = if self.staged_direct_ways {
            ways.configured_hostnames.to_vec()
        } else {
            Vec::new()
        };
        DirectOfferFingerprint::new(ways.listener, ips, hostnames)
    }

    /// Fingerprint of the direct ways actually encoded in `invite.ways`.
    fn fingerprint_for_invite(
        &self,
        invite: &IssuedInvite,
        ways: ServeWays<'_>,
    ) -> DirectOfferFingerprint {
        let ips = invite
            .ways
            .iter()
            .filter_map(|way| match way {
                Way::Direct(addr) => DirectAddressPolicy::STANDARD
                    .normalize_socket_addr(*addr)
                    .ok(),
                _ => None,
            })
            .collect();
        let hostnames = if self.staged_direct_ways {
            ways.configured_hostnames.to_vec()
        } else {
            Vec::new()
        };
        DirectOfferFingerprint::new(ways.listener, ips, hostnames)
    }

    /// Whether the currently displayed live invite has gone stale because the
    /// serving listener or direct ways changed since it was issued.
    pub(super) fn is_invite_stale(&self, ways: ServeWays<'_>) -> bool {
        let Some(shown) = self.shown() else {
            return false;
        };
        if shown.ended.is_some() {
            return false;
        }
        shown.fixed.is_stale(&self.current_fingerprint(ways))
    }

    /// Stale-invite warning text when [`Self::is_invite_stale`] is true.
    pub(super) fn stale_warning(&self, ways: ServeWays<'_>) -> Option<&'static str> {
        let shown = self.shown()?;
        if shown.ended.is_some() {
            return None;
        }
        shown.fixed.stale_warning(&self.current_fingerprint(ways))
    }

    /// Immediately issues a replacement invite with the same ways and grant
    /// after uncertain delivery, superseding the uncertain original invite.
    pub(super) fn begin_interactive_replacement(
        &mut self,
    ) -> Option<(ServeRequest, IssueInviteRequest)> {
        if !self
            .interactive
            .as_ref()
            .is_some_and(DesktopInteractiveSession::is_uncertain_delivery)
        {
            return None;
        }
        let shown = self.invite.as_ref()?;
        let ways = shown.invite.ways.clone();
        let grant = shown.grant.clone();
        let request = self.issue();
        self.interactive_replacement = Some((request, grant.clone()));
        if let Some(session) = self.interactive.as_mut() {
            session.mark_replacing();
        }
        Some((request, IssueInviteRequest::offering(ways).granting(grant)))
    }

    /// Whether the line saying how this Server's identity key is kept is drawn
    /// with the overlay as it stands.
    pub(super) fn says_the_identity_key(&self) -> bool {
        self.grant_editor().is_none()
            && self.qr_code().is_none()
            && matches!(
                self.state,
                ServeOverlayState::Viewing(_) | ServeOverlayState::Choosing(_)
            )
    }

    pub(super) fn is_open(&self) -> bool {
        !matches!(self.state, ServeOverlayState::Closed)
    }

    pub(super) fn is_preparing(&self) -> bool {
        matches!(
            self.state,
            ServeOverlayState::Preparing { .. } | ServeOverlayState::Issuing { .. }
        )
    }

    /// Offers the machine's `addresses` the preparation `request` found —
    /// listed at the port the Serving listener listens on, whichever they
    /// were found at — where it is the one awaited.
    pub(super) fn load_candidates(
        &mut self,
        request: ServeRequest,
        mut candidates: Vec<Way>,
        addresses_unavailable: Option<String>,
        ways: ServeWays<'_>,
    ) -> Option<Choices> {
        if !self.awaits_preparation(request) {
            return None;
        }
        candidates.sort_unstable();
        candidates.dedup();
        let mut addresses = Vec::new();
        let mut live_direct = Vec::new();
        let mut wsl = None;
        for way in candidates {
            match way {
                Way::Wsl { .. } => wsl = Some(way),
                Way::Direct(addr) => {
                    if let Ok(clean) = DirectAddressPolicy::STANDARD.normalize_socket_addr(addr) {
                        live_direct.push(clean);
                        addresses.push(Way::Direct(clean));
                    }
                }
                other => addresses.push(other),
            }
        }
        self.update_live_direct_addresses(live_direct);
        // Preparation may precede the listener event when activation just finished.
        let network = !addresses.is_empty()
            || (self.staged_direct_ways && !ways.configured_hostnames.is_empty());
        let open = ways.listener.reachable_by_others();
        let selected = Choices::enter(network && open, wsl.is_some(), ways.relays.held_relays())
            .awaiting_listener(network && !open);
        self.state = ServeOverlayState::Choosing(Choice {
            addresses,
            wsl,
            error: addresses_unavailable,
            turned_serving_on: self.turns_serving_on(),
            ..Choice::default()
        });
        self.window.open();
        Some(selected)
    }

    pub(super) fn fail_preparation(&mut self, request: ServeRequest, error: String) {
        if !self.awaits_preparation(request) {
            return;
        }
        self.state = ServeOverlayState::Choosing(Choice {
            error: Some(error),
            turned_serving_on: self.turns_serving_on(),
            ..Choice::default()
        });
        self.window.open();
    }

    /// The ways the picker lists, as `ways` stand now.
    pub(super) fn candidates(&self, ways: ServeWays<'_>) -> Vec<CandidateWay> {
        match &self.state {
            ServeOverlayState::Choosing(choice) => {
                choice
                    .drawn
                    .replace(Some(choice.observed(ways, self.staged_direct_ways)));
                choice.candidates(ways, self.staged_direct_ways)
            }
            _ => Vec::new(),
        }
    }

    /// Why an Invite has no way at all to offer, as `ways` stand now, where
    /// it has none for want of the Serving listener: every Relay listed, if
    /// any, withheld, and the listener off or not listening.
    pub(super) fn nothing_to_offer(&self, ways: ServeWays<'_>) -> Option<&'static str> {
        let ServeOverlayState::Choosing(choice) = &self.state else {
            return None;
        };
        let offerable = choice
            .candidates(ways, self.staged_direct_ways)
            .iter()
            .any(|candidate| candidate.withheld.is_none());
        if offerable {
            return None;
        }
        match ways.listener {
            ListenerState::Open { .. } if ways.listener.reachable_by_others() => {
                Some(invite_ways::NO_WAYS)
            }
            ListenerState::Open { .. } => Some(NO_WAY_FROM_LOOPBACK),
            ListenerState::Off => Some(NO_WAY),
            ListenerState::Failed { .. } => Some(NO_WAY_UNTIL_LISTENING),
        }
    }

    /// What the picker says where the Server, as `ways` stand now, holds no
    /// Relay — unless one added has yet to have a picture show it.
    pub(super) fn no_relay(&self, ways: ServeWays<'_>) -> Option<&'static str> {
        let ServeOverlayState::Choosing(choice) = &self.state else {
            return None;
        };
        (ways.relays.held_relays().is_empty() && !choice.awaits_row(ways.relays))
            .then_some(NO_RELAY)
    }

    /// Whether the reader is choosing among the ways.
    pub(super) fn is_choosing(&self) -> bool {
        matches!(self.state, ServeOverlayState::Choosing(_))
    }

    /// What can be done on the row the keys are on, as `ways` stand now, where
    /// anything can.
    pub(super) fn focused_action(&self, ways: ServeWays<'_>) -> Option<WayAction> {
        let ServeOverlayState::Choosing(choice) = &self.state else {
            return Some(WayAction::ToggleOffered);
        };
        let candidates = choice.candidates(ways, self.staged_direct_ways);
        candidates
            .get(choice.focused(&candidates))
            .map_or(Some(WayAction::ToggleOffered), |candidate| candidate.action)
    }

    /// The way the keys are on, stood on from here on however the ways move,
    /// where nothing stands over the picker.
    fn pin_focus(&mut self, ways: ServeWays<'_>) -> Option<CandidateWay> {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return None;
        };
        if ways.relays.is_open() {
            return None;
        }
        let candidates = choice.candidates(ways, self.staged_direct_ways);
        let index = choice.focused(&candidates);
        choice.focus_on(&candidates, index);
        candidates.into_iter().nth(index)
    }

    /// The address of the Relay the keys are on, where a login there is what
    /// its row offers. Only looking at one under way asks nothing more.
    pub(super) fn relay_to_log_in(&mut self, ways: ServeWays<'_>) -> Option<String> {
        let candidate = self.pin_focus(ways)?;
        let Some(Way::Relay(address)) = candidate.single_way() else {
            return None;
        };
        let address = address.clone();
        match candidate.action {
            Some(WayAction::BeginLogin | WayAction::ShowLogin) => {}
            Some(WayAction::ToggleOffered | WayAction::ServeThrough | WayAction::RemoveExtra)
            | None => return None,
        }
        Some(address)
    }

    /// The address of the Relay the keys are on, where Serving through it is
    /// what its row offers and the frame the reader last saw said what that
    /// does. Asking for it having seen anything less does nothing.
    pub(super) fn relay_to_serve_through(&mut self, ways: ServeWays<'_>) -> Option<String> {
        let candidate = self.pin_focus(ways)?;
        let Some(Way::Relay(address)) = candidate.single_way() else {
            return None;
        };
        let way = Way::Relay(address.clone());
        if candidate.action != Some(WayAction::ServeThrough)
            || self.statement_drawn.borrow().as_ref() != Some(&way)
        {
            return None;
        }
        self.window.reveal();
        Some(address.clone())
    }

    /// Takes what the Relay list did at a Relay for the picker, the keys going
    /// to one it added.
    pub(super) fn take_relay_outcome(&mut self, outcome: RelayOutcome) {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return;
        };
        if outcome.added {
            let way = Way::Relay(outcome.address.clone());

            choice.focus = Some(CandidateFocus::Way(way));
            self.window.reveal();
        }
        choice.relay_note = (!outcome.notes.is_empty()).then_some(RelayNote {
            address: outcome.address,
            notes: outcome.notes,
            awaits_row_past: outcome.awaits_row_past,
        });
    }

    /// Puts down what the Relay list last handed back, which every key does
    /// unless it is of a Relay added whose row is still to come, answering
    /// whether there was anything to put down.
    pub(super) fn put_down_relay_note(&mut self, ways: ServeWays<'_>) -> bool {
        match &mut self.state {
            ServeOverlayState::Choosing(choice) if !choice.awaits_row(ways.relays) => {
                choice.relay_note.take().is_some()
            }
            _ => false,
        }
    }

    /// What the Relay list last handed back of a Relay with no row to say it
    /// on, as `ways` stand now.
    pub(super) fn notes_with_no_row(&self, ways: ServeWays<'_>) -> &[ListNote] {
        match &self.state {
            ServeOverlayState::Choosing(choice) if !choice.relay_note_has_a_row(ways.relays) => {
                choice
                    .relay_note
                    .as_ref()
                    .map_or(&[], |note| note.notes.as_slice())
            }
            _ => &[],
        }
    }

    /// Gives up what the last frame drew, as a frame begins.
    pub(super) fn forget_frame(&self) {
        *self.statement_drawn.borrow_mut() = None;
    }

    /// Notes that this frame drew `way`'s row whole, with what its action does.
    pub(super) fn drew_statement(&self, way: &Way) {
        *self.statement_drawn.borrow_mut() = Some(way.clone());
    }

    pub(super) fn reveal_focus(&self) {
        self.window.reveal();
    }

    /// Where among `candidates` — the ways listed — the keys stand.
    pub(super) fn focused(&self, candidates: &[CandidateWay]) -> usize {
        match &self.state {
            ServeOverlayState::Choosing(choice) => choice.focused(candidates),
            _ => 0,
        }
    }

    /// Where among `peers` the keys stand.
    pub(super) fn selected(&self, peers: &[Peer]) -> Option<usize> {
        self.view()?.focused(peers)
    }

    pub(super) fn error(&self) -> Option<&str> {
        match &self.state {
            ServeOverlayState::Choosing(choice) => choice.error.as_deref(),
            ServeOverlayState::Viewing(view) => view.error.as_deref(),
            ServeOverlayState::Closed
            | ServeOverlayState::Preparing { .. }
            | ServeOverlayState::Issuing { .. } => None,
        }
    }

    const fn view(&self) -> Option<&PeersView> {
        match &self.state {
            ServeOverlayState::Viewing(view) => Some(view),
            _ => None,
        }
    }

    const fn view_mut(&mut self) -> Option<&mut PeersView> {
        match &mut self.state {
            ServeOverlayState::Viewing(view) => Some(view),
            _ => None,
        }
    }

    /// Moves the keys `step` rows on, round past either end: in a Grant's
    /// editor where one stands, and otherwise among the ways or `peers`.
    pub(super) fn step(&mut self, ways: ServeWays<'_>, peers: &[Peer], step: isize) {
        match &mut self.state {
            ServeOverlayState::Viewing(PeersView {
                editing: Some((_, focus)),
                ..
            })
            | ServeOverlayState::Choosing(Choice {
                granting: Some((_, focus, _)),
                ..
            }) => focus.step(step),
            ServeOverlayState::Choosing(choice) => {
                let candidates = choice.candidates(ways, self.staged_direct_ways);
                if !candidates.is_empty() {
                    let index = (choice.focused(&candidates).cast_signed() + step)
                        .rem_euclid(candidates.len().cast_signed())
                        .cast_unsigned();
                    choice.focus_on(&candidates, index);
                }
            }
            ServeOverlayState::Viewing(view) => view.step(peers, step),
            ServeOverlayState::Closed
            | ServeOverlayState::Preparing { .. }
            | ServeOverlayState::Issuing { .. } => return,
        }
        self.window.reveal();
    }

    /// Opens the editor of what the Peer the keys are on may do here.
    pub(super) fn edit_peer(&mut self, peers: &[Peer]) {
        let Some(view) = self.view_mut().filter(|view| view.removing.is_none()) else {
            return;
        };
        let Some(peer) = view.focused(peers).map(|index| &peers[index]) else {
            return;
        };
        view.focus = Some(peer.id.clone());
        view.error = None;
        view.armed = None;
        view.editing = PeerEdit::of(peer).map(|edit| (edit, GrantFocus::default()));
        if view.editing.is_some() {
            self.window.open();
        }
    }

    /// Opens the editor of what whoever redeems the Invite being begun may do.
    pub(super) fn edit_invite_grant(&mut self) {
        if let ServeOverlayState::Choosing(choice) = &mut self.state {
            choice.granting = Some((choice.grant.clone(), GrantFocus::default(), false));
            self.window.open();
        }
    }

    /// The editor of a Grant, where one stands.
    pub(super) fn grant_editor(&self) -> Option<GrantEditorView<'_>> {
        match &self.state {
            ServeOverlayState::Viewing(PeersView {
                editing: Some((edit, focus)),
                confirm_selected,
                ..
            }) => Some(GrantEditorView {
                confirm_selected: *confirm_selected,
                peer_id: Some(edit.peer_id()),
                draft: edit.draft(),
                focus: *focus,
                edit: Some(edit),
                network_read_review: edit.draft().network_read_review(),
                network_read_review_armed: edit.network_read_reviewed(),
                refusal: edit.refusal(),
                saving: edit.is_saving(),
            }),
            ServeOverlayState::Choosing(Choice {
                granting: Some((draft, focus, reviewed)),
                ..
            }) => Some(GrantEditorView {
                confirm_selected: false,
                peer_id: None,
                draft,
                focus: *focus,
                edit: None,
                network_read_review: draft.network_read_review(),
                network_read_review_armed: draft.expands_network_read() && *reviewed,
                refusal: None,
                saving: false,
            }),
            _ => None,
        }
    }

    /// What whoever redeems the Invite being begun may do, as its picker says.
    pub(super) fn invite_grant(&self) -> Option<PeerGrant> {
        match &self.state {
            ServeOverlayState::Choosing(choice) => Some(choice.grant.grant()),
            _ => None,
        }
    }

    /// Takes the choice `step` from the one the editor's row stands at.
    pub(super) fn change_grant(&mut self, step: isize) {
        match &mut self.state {
            ServeOverlayState::Viewing(PeersView {
                editing: Some((edit, focus)),
                confirm_selected,
                ..
            }) => {
                if edit.confirming() {
                    *confirm_selected = !*confirm_selected;
                    return;
                }
                edit.change_draft(|draft| focus.change(draft, step));
            }
            ServeOverlayState::Choosing(Choice {
                granting: Some((draft, focus, reviewed)),
                ..
            }) => {
                focus.change(draft, step);
                *reviewed = false;
            }
            _ => {}
        }
    }

    /// Saves what the editor holds: an Invite's is kept for it to be issued
    /// with, and a Peer's answers the one change to ask of the Server. An
    /// editor that changed nothing closes. Expanding `network:read` requires
    /// deliberate review confirmation before keeping or saving (#1290).
    pub(super) fn save_grant(&mut self) -> Option<SavedGrant> {
        let request = self.issue();
        match &mut self.state {
            ServeOverlayState::Choosing(choice) => {
                if let Some((draft, _, reviewed)) = choice.granting.as_mut()
                    && draft.expands_network_read()
                    && !*reviewed
                {
                    *reviewed = true;
                    return None;
                }
                if let Some((draft, _, _)) = choice.granting.take() {
                    if choice.grant.grant().reads_network() != draft.grant().reads_network() {
                        choice.network_read_explicit = true;
                    }
                    choice.grant = GrantDraft::new(draft.grant());
                    self.window.open();
                }
                None
            }
            ServeOverlayState::Viewing(PeersView {
                editing: Some((edit, _)),
                confirm_selected,
                ..
            }) => {
                if edit.confirming() && !*confirm_selected {
                    self.cancel_grant();
                    return None;
                }
                *confirm_selected = false;
                if edit.needs_network_read_review() {
                    edit.confirm_network_read_review();
                    return None;
                }
                if let Some(update) = edit.save(request.0) {
                    return Some(SavedGrant {
                        request,
                        peer_id: edit.peer_id().to_owned(),
                        update,
                    });
                }
                if !edit.is_saving() && !edit.confirming() && !edit.can_save() {
                    self.cancel_grant();
                }
                None
            }
            _ => None,
        }
    }

    /// Closes the editor, changing nothing. What a Peer's was already asked to
    /// save is the Server's to answer, and is heard in the listing.
    pub(super) fn cancel_grant(&mut self) {
        match &mut self.state {
            ServeOverlayState::Choosing(choice) => choice.granting = None,
            ServeOverlayState::Viewing(view) => view.editing = None,
            _ => return,
        }
        self.window.open();
    }

    /// Takes what came of the change `request` asked for: saved, its editor
    /// closes, and refused, the editor says why, or the view does where the
    /// reader has left that editor.
    pub(super) fn grant_answered(&mut self, request: ServeRequest, result: Result<(), String>) {
        let Some(view) = self.view_mut() else {
            return;
        };
        let refusal = result.as_ref().err().cloned();
        let answered = match &mut view.editing {
            Some((edit, _)) => edit.answered(request.0, result),
            None => PeerEditAnswered::NotAwaited,
        };
        match answered {
            PeerEditAnswered::Saved => self.cancel_grant(),
            PeerEditAnswered::Refused => {}
            PeerEditAnswered::NotAwaited => {
                if refusal.is_some() {
                    view.error = refusal;
                }
            }
        }
    }

    /// Offers the row the keys are on where it is left out, and leaves it out
    /// where it is offered. On the automatic direct-ways row, toggles omission
    /// of automatic direct ways from this invite alone (replaces per-IP
    /// checkboxes).
    pub(super) fn toggle_selected(&mut self, ways: ServeWays<'_>) -> Option<Source> {
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return None;
        };
        let candidates = choice.candidates(ways, self.staged_direct_ways);
        let index = choice.focused(&candidates);
        choice.focus_on(&candidates, index);
        let candidate = candidates.get(index)?;
        if candidate.withheld.is_some() {
            return None;
        }
        choice.error = None;
        match &candidate.kind {
            CandidateKind::AutomaticDirect { .. } => Some(Source::Network),
            CandidateKind::StagedExtra { kind, label } => {
                match kind {
                    DirectExtraKind::Hostname => {
                        choice
                            .invite_only_hostnames
                            .retain(|spec| spec.to_string() != *label);
                    }
                    DirectExtraKind::ManualIp => {
                        choice
                            .manual_ips
                            .retain(|manual| manual.to_string() != *label);
                    }
                }
                None
            }
            CandidateKind::Way(Way::Wsl { .. }) => Some(Source::Wsl),
            CandidateKind::Unavailable(source) => Some(source.clone()),
            CandidateKind::Way(Way::Relay(a)) => Some(Source::Relay(a.clone())),
            CandidateKind::Way(_) => None,
        }
    }

    /// Resets whether the network-sharing disclosure and local preview were
    /// drawn in the previous frame.
    pub(super) fn forget_disclosure_frame(&self) {
        self.disclosure_drawn.set(false);
    }

    /// Records that this frame drew the inline network-sharing disclosure,
    /// sharing choice, and local eligible-relationships preview.
    pub(super) fn drew_disclosure(&self) {
        self.disclosure_drawn.set(true);
    }

    /// Current serving-side sharing choice when choosing an invite's ways.
    pub(super) fn network_sharing(&self) -> Option<bool> {
        match &self.state {
            ServeOverlayState::Choosing(choice) => Some(choice.network_sharing),
            _ => None,
        }
    }

    /// Toggles the serving-side connection-sharing preference on `/serve`
    /// invite creation (#1274, #1292).
    pub(super) fn toggle_network_sharing(&mut self) -> bool {
        if let ServeOverlayState::Choosing(choice) = &mut self.state
            && choice.granting.is_none()
            && choice.adding_extra.is_none()
        {
            choice.network_sharing = !choice.network_sharing;
            choice.network_sharing_explicit = true;
            return true;
        }
        false
    }

    /// Asks for an Invite offering exactly the ways chosen among those
    /// `ways` leave an Invite able to offer, answering the request that
    /// asks.
    pub(super) fn issue_request(
        &mut self,
        ways: ServeWays<'_>,
    ) -> Option<(ServeRequest, IssueInviteRequest)> {
        let nothing_to_offer = self.nothing_to_offer(ways);
        let ServeOverlayState::Choosing(choice) = &mut self.state else {
            return None;
        };
        let observed = choice.observed(ways, self.staged_direct_ways);
        if choice.drawn.borrow().as_ref().is_some_and(|last| {
            (ways.selected.network
                && (last.addresses != observed.addresses || last.names != observed.names))
                || ((ways.selected.network
                    || !choice.invite_only_hostnames.is_empty()
                    || !choice.manual_ips.is_empty())
                    && (last.listener != observed.listener || last.udp != observed.udp))
                || (ways.selected.wsl && last.host != observed.host)
        }) {
            choice.error =
                Some("The selected ways changed. Review them before creating the invite.".into());
            return None;
        }
        let sources = crate::protocol::InviteSources {
            addresses: observed.addresses,
            wsl_port: match choice.wsl {
                Some(Way::Wsl { port }) => Some(port),
                _ => None,
            },
            udp: ways.sources.and_then(|s| s.udp),
            ..Default::default()
        };
        let mut extras = invite_ways::Extras::default();
        let names = if self.staged_direct_ways {
            extras.names.clone_from(&choice.invite_only_hostnames);
            extras.manual.clone_from(&choice.manual_ips);
            ways.configured_hostnames
        } else {
            &[]
        };
        let offer = match ways.selected.request(
            ways.listener,
            &sources,
            names,
            ways.relays.held_relays(),
            &extras,
        ) {
            Ok(request) => request,
            Err(reason) => {
                if nothing_to_offer.is_none() {
                    choice.error = Some(reason);
                }
                return None;
            }
        };
        let choice = std::mem::take(choice);
        let reviewed = self.disclosure_drawn.get();
        let request = self.issue();
        let issuance = IssueInviteRequest {
            grant: if reviewed {
                choice.grant.grant().into()
            } else {
                // If the disclosure and local eligible-relationships preview
                // could not be shown, stay private without network:read (#1292).
                let caps: Vec<crate::protocol::PeerCapability> = choice
                    .grant
                    .grant()
                    .capabilities()
                    .iter()
                    .copied()
                    .filter(|cap| *cap != crate::protocol::PeerCapability::NetworkRead)
                    .collect();
                PeerGrant::new(caps, choice.grant.grant().posture_ceiling()).into()
            },
            network_sharing_reviewed: reviewed,
            network_sharing: reviewed.then_some(choice.network_sharing),
            network_sharing_explicit: reviewed && choice.network_sharing_explicit,
            network_read_explicit: reviewed && choice.network_read_explicit,
            ..offer
        };
        self.state = ServeOverlayState::Issuing { request, choice };
        Some((request, issuance))
    }

    /// Shows the Invite the Server issued for the request awaited, beside the
    /// Peers.
    pub(super) fn show_invite(
        &mut self,
        request: ServeRequest,
        invite: IssuedInvite,
        ways: ServeWays<'_>,
    ) {
        let fingerprint = self.fingerprint_for_invite(&invite, ways);
        if let Some((awaited, grant)) = self.interactive_replacement.take() {
            if awaited == request {
                let included_direct = invite
                    .ways
                    .iter()
                    .any(|w| matches!(w, Way::Direct(_) | Way::Hostname { .. }));
                let fixed =
                    FixedIssuedInvite::new(invite.invite.0.clone(), fingerprint, included_direct);
                self.invite = Some(ShownInvite {
                    invite,
                    grant,
                    fixed,
                    ended: None,
                    paired: None,
                    qr_code: None,
                });
                self.interactive = None;
                return;
            }
            self.interactive_replacement = Some((awaited, grant));
        }
        let ServeOverlayState::Issuing {
            request: awaited,
            choice,
        } = &self.state
        else {
            return;
        };
        if *awaited != request {
            return;
        }
        let fixed =
            FixedIssuedInvite::new(invite.invite.0.clone(), fingerprint, ways.selected.network);
        self.invite = Some(ShownInvite {
            invite,
            grant: choice.grant.grant(),
            fixed,
            ended: None,
            paired: None,
            qr_code: None,
        });
        self.interactive = None;
        self.open();
    }

    /// Draws the Invite shown as a QR code in place of the overlay, where it
    /// still works.
    pub(super) fn show_qr_code(&mut self) {
        if self.view().is_some()
            && let Some(shown) = &mut self.invite
            && shown.ended.is_none()
        {
            shown.qr_code = Some(InviteQrCode::of(shown.fixed.invite()));
        }
    }

    /// Takes the QR code down, back to the overlay.
    pub(super) fn hide_qr_code(&mut self) {
        if let Some(shown) = &mut self.invite {
            shown.qr_code = None;
        }
    }

    /// What stands in place of the overlay, where the reader has the Invite
    /// shown as a QR code.
    pub(super) fn qr_code(&self) -> Option<QrCodeView<'_>> {
        let shown = self.shown()?;
        Some(match (shown.ended, shown.qr_code.as_ref()?) {
            (Some(ended), _) => QrCodeView::Ended(ended),
            (None, Ok(code)) => QrCodeView::Code(code),
            (None, Err(why)) => QrCodeView::Undrawable(why),
        })
    }

    /// The Invite the view shows, where it shows one.
    fn shown(&self) -> Option<&ShownInvite> {
        self.view().and(self.invite.as_ref())
    }

    /// The Peer that redeemed the Invite shown, where one has.
    pub(super) fn paired(&self) -> Option<&Peer> {
        self.shown()?.paired.as_ref().map(|paired| &paired.peer)
    }

    /// What whoever redeems the Invite shown may do here.
    pub(super) fn shown_grant(&self) -> Option<&PeerGrant> {
        self.shown().map(|shown| &shown.grant)
    }

    /// Takes how the Server's latest Invite stands, which may end the one shown.
    /// One it says of later than that replaced it; of an earlier one, it says
    /// nothing of this, having only yet to hear of it.
    /// Redeemed, it closes a QR code shown on the overlay, with the keys on the
    /// Peer that paired.
    pub(super) fn hear_invite_standing(&mut self, standing: &InviteStanding) {
        // Discard can follow replacement by another client while the old
        // screen still holds an interactive attempt. Ignore older serials.
        if standing.state == InviteState::Discarded
            && self
                .invite
                .as_ref()
                .is_none_or(|shown| standing.serial >= shown.invite.serial)
        {
            self.dismiss_interactive();
            self.interactive_replacement = None;
        }
        let open = self.is_open();
        let Some(shown) = &mut self.invite else {
            return;
        };
        if shown.ended.is_some() || standing.serial < shown.invite.serial {
            return;
        }
        shown.ended = if standing.serial > shown.invite.serial {
            Some(InviteEnded::Replaced)
        } else {
            match standing.state {
                InviteState::Standing => None,
                InviteState::Expired => Some(InviteEnded::Expired),
                InviteState::Spent => Some(InviteEnded::Spent),
                InviteState::Discarded => Some(InviteEnded::Discarded),
            }
        };
        let Some(ended) = shown.ended else {
            return;
        };
        if !open {
            // One that ended unseen has nothing left to say.
            self.invite = None;
            return;
        }
        if ended != InviteEnded::Spent {
            return;
        }
        shown.qr_code = None;
        let Some(peer) = &standing.redeemed_by else {
            return;
        };
        shown.paired = Some(PairedPeer {
            peer: peer.clone(),
            listed: false,
        });
        if let Some(view) = self.view_mut()
            && view.editing.is_none()
            && view.armed.is_none()
        {
            view.focus = Some(peer.id.clone());
            self.window.reveal();
        }
    }

    /// Whether an Invite stands that the view does not show: one this Client
    /// did not issue, or let go of.
    pub(super) fn another_stands(&self, standing: &InviteStanding) -> bool {
        self.view().is_some()
            && standing.is_standing()
            && self
                .invite
                .as_ref()
                .is_none_or(|shown| shown.invite.serial < standing.serial)
    }

    /// What ended the Invite shown, where something has.
    pub(super) fn invite_ended(&self) -> Option<InviteEnded> {
        self.invite.as_ref()?.ended
    }

    /// What the picker says of the last Invite, while it stands. Enter would
    /// replace it.
    pub(super) fn last_invite_said(&self, invite: &InviteStanding) -> Option<String> {
        if !self.is_choosing() {
            return None;
        }
        invite
            .is_standing()
            .then(|| "The invite issued last still stands, until Enter replaces it".to_owned())
    }

    /// Takes that the Server that issued what is shown has gone. The Invite
    /// is held in memory alone and went with it, so what is shown here can no
    /// longer be redeemed.
    pub(super) fn server_replaced(&mut self) {
        if !self.is_open() {
            self.invite = None;
        }
        self.interactive = None;
        self.interactive_replacement = None;
        if let Some(shown) = &mut self.invite {
            shown.ended = Some(InviteEnded::ServerGone);
        }
    }

    /// Returns the picker to the ways as the reader chose them, with why the
    /// Server issued no Invite for the request awaited.
    pub(super) fn issuance_failed(&mut self, request: ServeRequest, error: String) {
        if let Some((awaited, grant)) = self.interactive_replacement.take() {
            if awaited == request {
                if let Some(session) = self.interactive.as_mut() {
                    session.apply_replace_failed(error);
                }
                return;
            }
            self.interactive_replacement = Some((awaited, grant));
        }
        if !self.awaits_issuance(request) {
            return;
        }
        let ServeOverlayState::Issuing { mut choice, .. } = std::mem::take(&mut self.state) else {
            return;
        };
        choice.error = Some(error);
        self.state = ServeOverlayState::Choosing(choice);
    }

    /// Whether the issuance `request` asked for is the one awaited.
    pub(super) fn awaits_issuance(&self, request: ServeRequest) -> bool {
        matches!(self.state, ServeOverlayState::Issuing { request: awaited, .. } if awaited == request)
    }

    pub(super) fn window(&self) -> &ListWindow {
        &self.window
    }

    pub(super) fn invite(&self) -> Option<&IssuedInvite> {
        self.shown().map(|shown| &shown.invite)
    }

    /// The Invite shown, for copying. One that has ended is neither shown nor
    /// copied, whatever the clipboard held staying as it was: the screen says
    /// why, and a dead string on a clipboard would only be sent to someone.
    pub(super) fn copy_text(&self) -> Option<String> {
        if self.invite_ended().is_some() {
            return None;
        }
        self.shown().map(|shown| shown.fixed.invite().to_owned())
    }

    /// Ending a Pairing is asked for twice, as it is for a Remote: the first
    /// press arms the removal of the Peer among `peers` the keys are on, and
    /// only the second performs it.
    pub(super) fn remove_selected<'a>(
        &mut self,
        peers: &'a [Peer],
    ) -> Option<(ServeRequest, &'a Peer)> {
        let view = self.view_mut()?;
        let peer = &peers[view.focused(peers)?];
        let peer_id = peer.id.clone();
        // The keys stay on it however the Peers move before the second press.
        view.focus = Some(peer_id.clone());
        self.press_removal(Removal::One(peer_id, peer.paired_at))
            .map(|request| (request, peer))
    }

    /// The same for every one of `peers`, answering whether to.
    pub(super) fn remove_every(
        &mut self,
        every: Box<shaman_protocol::InboundReview>,
    ) -> Option<ServeRequest> {
        if every.is_empty() {
            self.disarm_removal();
            return None;
        }
        self.press_removal(Removal::Every(every))
    }

    /// Arms `removal`, or answers to perform it where it is armed already.
    pub(super) fn ending_invite(&self) -> bool {
        self.view()
            .is_some_and(|v| matches!(v.armed, Some(Removal::Invite(_))))
    }

    pub(super) fn end_invite(&mut self, serial: u64) -> Option<ServeRequest> {
        self.press_removal(Removal::Invite(serial))
    }

    fn press_removal(&mut self, removal: Removal) -> Option<ServeRequest> {
        let view = self
            .view_mut()
            .filter(|view| view.removing.is_none() && view.editing.is_none())?;
        view.error = None;
        if view.armed.as_ref() != Some(&removal) {
            view.armed = Some(removal);
            return None;
        }
        view.armed = None;
        let request = self.issue();
        self.view_mut()?.removing = Some(request);
        Some(request)
    }

    /// Puts down an armed removal, which every key but the one that arms it
    /// does, answering whether there was one to put down.
    pub(super) fn disarm_removal(&mut self) -> bool {
        self.view_mut()
            .is_some_and(|view| view.armed.take().is_some())
    }

    /// What asks for the armed removal's second press, where one is armed.
    pub(super) fn removal_asked(
        &self,
        peers: &[Peer],
    ) -> Option<(shaman_client_model::access::RemovalTarget, RemovalWords)> {
        let target = self.view()?.armed.clone()?;
        let words = target.words(peers)?;
        Some((target, words))
    }

    /// Whether the removal armed is every Peer's.
    pub(super) fn removes_every(&self) -> bool {
        self.view()
            .is_some_and(|view| matches!(view.armed, Some(Removal::Every(_))))
    }

    /// Whether a removal asked of the Server is still to be answered.
    pub(super) fn is_removing(&self) -> bool {
        self.view().is_some_and(|view| view.removing.is_some())
    }

    /// Recheck the full reviewed set after the model has applied local news.
    pub(super) fn reconcile_removal(&mut self, model: &ClientModel) {
        if let Some(view) = self.view_mut() {
            view.armed.take_if(|target| !model.removal_current(target));
        }
    }

    /// Keeps the edit and the just-paired peer in sync with the listing.
    pub(super) fn hear_peers(&mut self, peers: &[Peer]) {
        let lists = |id: &str| peers.iter().any(|peer| peer.id == id);
        if let Some(shown) = &mut self.invite
            && let Some(paired) = &mut shown.paired
        {
            let listed = lists(&paired.peer.id);
            if std::mem::replace(&mut paired.listed, listed) && !listed {
                shown.paired = None;
            }
        }
        let Some(view) = self.view_mut() else {
            return;
        };
        if let Some((edit, _)) = &mut view.editing
            && !edit.follow(peers)
        {
            view.error = Some("That peer is no longer paired with this machine".to_owned());
            self.cancel_grant();
        }
    }

    /// An answer belongs only to the confirmation that issued it.
    pub(super) fn removal_answered(&mut self, request: ServeRequest, result: Result<(), String>) {
        if let Some(view) = self
            .view_mut()
            .filter(|view| view.removing == Some(request))
        {
            view.removing = None;
            view.error = result.err();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(rows: &[usize]) -> Vec<WindowEntry> {
        rows.iter()
            .map(|rows| WindowEntry::focusable(*rows))
            .collect()
    }

    fn laid_out(height: usize, focused_way: usize, statement: usize) -> ServePickerLayout {
        ServePickerLayout::of(ServePickerNeeds {
            height,
            focused_way,
            statement,
            ..ServePickerNeeds::default()
        })
    }

    #[test]
    fn a_statement_is_shown_only_where_the_focused_row_is_drawn_whole() {
        // Six Rows for the ways, beneath the heading.
        let layout = laid_out(7, 1, 2);
        assert!(layout.shows_statement(&entries(&[3]), &(0..1), 0));
        assert!(layout.shows_statement(&entries(&[3, 3]), &(0..2), 1));
        assert!(
            !layout.shows_statement(&entries(&[4, 3]), &(0..2), 1),
            "pushed past the foot of the ways"
        );
        assert!(
            !layout.shows_statement(&entries(&[3, 3]), &(0..1), 1),
            "outside the window"
        );
    }

    #[test]
    fn a_statement_is_not_shown_where_there_is_none_or_it_cannot_fit() {
        assert!(!laid_out(6, 1, 0).shows_statement(&entries(&[1]), &(0..1), 0));
        assert!(!laid_out(2, 1, 2).shows_statement(&entries(&[1]), &(0..1), 0));
    }

    #[test]
    fn wsl_way_is_preselected_only_when_it_is_the_only_way_and_opt_in_otherwise() {
        let lan_addr: std::net::SocketAddr = "192.168.1.20:7777".parse().unwrap();
        let wsl_way = Way::Wsl { port: 0x5348_0042 };
        let relays = RelayOverlay::default();

        // When LAN is open alongside WSL, WSL is opt-in (unchecked by default) and toggleable.
        let mut overlay = ServeOverlay::default();
        let req = overlay.begin_invite(false);
        let open_listener = ListenerState::Open { address: lan_addr };
        let ways_with_lan = ServeWays::of(&open_listener, &relays);
        let selection = overlay
            .load_candidates(
                req,
                vec![Way::Direct(lan_addr), wsl_way.clone()],
                None,
                ways_with_lan,
            )
            .unwrap();
        let ways_with_lan = ways_with_lan.selecting(&selection);
        let candidates = overlay.candidates(ways_with_lan);
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            candidates[0].kind,
            CandidateKind::AutomaticDirect {
                addresses: vec![lan_addr],
                configured_hostnames: Vec::new(),
            }
        );
        assert!(candidates[0].chosen);
        assert_eq!(candidates[1].kind, CandidateKind::Way(wsl_way.clone()));
        assert!(
            !candidates[1].chosen,
            "Way::Wsl must be unchecked by default when LAN is also enabled"
        );

        // Selecting the WSL row and toggling opts it in.
        overlay.step(ways_with_lan, &[], 1);
        let mut updated = selection.clone();
        updated.toggle(overlay.toggle_selected(ways_with_lan).unwrap());
        let ways_with_lan = ways_with_lan.selecting(&updated);
        let toggled = overlay.candidates(ways_with_lan);
        assert!(toggled[1].chosen, "Space toggles Way::Wsl on");
        let (_, issued) = overlay
            .issue_request(ways_with_lan)
            .expect("issues invite with both LAN and toggled-on WSL");
        assert_eq!(issued.ways, vec![Way::Direct(lan_addr), wsl_way.clone()]);

        // When WSL is the only enabled way (LAN listener off, no relays), it is pre-selected.
        let mut wsl_only = ServeOverlay::default();
        let req = wsl_only.begin_invite(false);
        let off_listener = ListenerState::Off;
        let ways_wsl_only = ServeWays::of(&off_listener, &relays);
        let selection = wsl_only
            .load_candidates(req, vec![wsl_way.clone()], None, ways_wsl_only)
            .unwrap();
        let ways_wsl_only = ways_wsl_only.selecting(&selection);
        assert_eq!(wsl_only.nothing_to_offer(ways_wsl_only), None);
        let only_candidates = wsl_only.candidates(ways_wsl_only);
        assert_eq!(only_candidates.len(), 1);
        assert_eq!(only_candidates[0].kind, CandidateKind::Way(wsl_way.clone()));
        assert!(
            only_candidates[0].chosen,
            "Way::Wsl must be automatically selected when it is the only enabled way"
        );
        let (_, issued_only) = wsl_only
            .issue_request(ways_wsl_only)
            .expect("issues WSL-only invite");
        assert_eq!(issued_only.ways, vec![wsl_way]);
    }

    #[test]
    fn addresses_unavailable_preserves_wsl_and_relay_candidates_with_error_reason() {
        let wsl_way = Way::Wsl { port: 0x5348_0042 };
        let open_listener = ListenerState::Open {
            address: "0.0.0.0:7777".parse().unwrap(),
        };
        let relays = RelayOverlay::default();
        let reason = "could not find this machine's addresses: machine has 65 eligible direct \
                      addresses (limit 64)"
            .to_owned();

        let mut overlay = ServeOverlay::default();
        let req = overlay.begin_invite(false);

        let ways = ServeWays::of(&open_listener, &relays);
        let selection = overlay
            .load_candidates(req, vec![wsl_way.clone()], Some(reason.clone()), ways)
            .unwrap();
        let ways = ways.selecting(&selection);
        assert_eq!(overlay.error(), Some(reason.as_str()));
        let candidates = overlay.candidates(ways);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].kind, CandidateKind::Way(wsl_way.clone()));
        assert!(
            candidates[0].chosen,
            "WSL way stays preserved and selectable when direct addresses are unavailable"
        );
        let (_, issued) = overlay
            .issue_request(ways)
            .expect("picker can still issue WSL invite when direct scan failed/overflowed");
        assert_eq!(issued.ways, vec![wsl_way]);
    }

    #[test]
    fn automatic_direct_toggle_replaces_per_ip_selection_and_detects_stale_invites() {
        let addr_a: SocketAddr = "192.168.1.20:7777".parse().unwrap();
        let addr_b: SocketAddr = "10.0.0.8:7777".parse().unwrap();
        let open_listener = ListenerState::Open {
            address: "[::]:7777".parse().unwrap(),
        };
        let relays = RelayOverlay::default();
        let hostnames = vec!["Workstation.Example".to_owned()];

        let mut overlay = ServeOverlay::default();
        let req = overlay.begin_invite(false);

        let ways = ServeWays::with_hostnames(&open_listener, &relays, &hostnames);
        let selection = overlay
            .load_candidates(
                req,
                vec![Way::Direct(addr_a), Way::Direct(addr_b)],
                None,
                ways,
            )
            .unwrap();
        let ways = ways.selecting(&selection);
        // Disclosure is shown before issuance when the listener is open.
        assert_eq!(overlay.disclosure_notice(ways), Some(ALL_PEER_DISCLOSURE));

        // Live `/serve` includes configured hostnames alongside automatic
        // direct addresses in the offered-ways picker (#1177).
        let live_candidates = overlay.candidates(ways);
        assert_eq!(live_candidates.len(), 1);
        assert!(live_candidates[0].chosen);
        assert_eq!(
            live_candidates[0].kind,
            CandidateKind::AutomaticDirect {
                addresses: vec![addr_b, addr_a],
                configured_hostnames: hostnames.clone(),
            }
        );

        // Phase 1 direct ways are enabled by default in `/serve`: configured
        // hostnames, invite-only hostnames, and manual IP endpoints flow into
        // both the `StagedInviteDraft` and live `IssueInviteRequest` (#1177).
        overlay
            .add_staged_invite_hostname("edge.example:443")
            .unwrap();
        overlay.add_staged_manual_ip("198.51.100.10:8443").unwrap();
        let draft = overlay.staged_draft(ways).unwrap();
        let offered = draft.materialize_ways().unwrap();
        assert!(
            offered
                .iter()
                .any(|w| w.address == "Workstation.Example:7777")
        );
        assert!(offered.iter().any(|w| w.address == "edge.example:443"));
        assert!(offered.iter().any(|w| w.address == "198.51.100.10:8443"));

        // Toggling omits all automatic direct ways from this invite alone and explains why.
        let mut updated = selection.clone();
        updated.toggle(overlay.toggle_selected(ways).unwrap());
        let selection = updated;
        let ways = ways.selecting(&selection);
        let omitted = overlay.candidates(ways);
        assert!(!omitted[0].chosen);
        assert!(
            omitted[0]
                .notes
                .iter()
                .any(|note| note.text == OMIT_AUTOMATIC_DIRECT_NOTE)
        );
        // With invite-only hostname + manual IP still present, issuing succeeds even with automatic direct omitted.
        let mut omitted_only_overlay = overlay.clone();
        omitted_only_overlay.set_staged_direct_ways(false);
        assert!(omitted_only_overlay.issue_request(ways).is_none());

        // Toggling back on issues all live eligible addresses, configured hostnames,
        // invite-only hostnames, and manual addresses together.
        let mut updated = selection.clone();
        updated.toggle(overlay.toggle_selected(ways).unwrap());
        let selection = updated;
        let ways = ways.selecting(&selection);
        let (issue_req, issuance) = overlay.issue_request(ways).unwrap();
        assert_eq!(
            issuance.ways,
            vec![Way::Direct(addr_b), Way::Direct(addr_a)]
        );
        assert_eq!(issuance.configured_hostnames, hostnames);
        assert_eq!(
            issuance.invite_only_hostnames,
            vec!["edge.example:443".to_owned()]
        );
        assert_eq!(
            issuance.manual_addresses,
            vec!["198.51.100.10:8443".to_owned()]
        );

        let fixed_string = "shaman-v2-FIXEDINVITE".to_owned();
        overlay.show_invite(
            issue_req,
            IssuedInvite {
                invite: InviteText(fixed_string.clone()),
                serial: 1,
                ways: issuance.ways.clone(),
            },
            ways,
        );
        assert!(!overlay.is_invite_stale(ways));
        assert_eq!(overlay.copy_text().as_deref(), Some(fixed_string.as_str()));

        // Moving live addresses marks the issued invite stale without changing its fixed string.
        overlay.update_live_direct_addresses(vec!["10.0.0.99:7777".parse().unwrap()]);
        assert!(overlay.is_invite_stale(ways));
        assert_eq!(
            overlay.stale_warning(ways),
            Some(shaman_client_model::connectivity::STALE_INVITE_WARNING)
        );
        assert_eq!(overlay.copy_text().as_deref(), Some(fixed_string.as_str()));
    }

    #[test]
    fn staged_serve_and_preview_fixtures_cover_persistent_invite_only_bare_and_explicit_ports() {
        use shaman_pairing::{
            DirectAddressPolicy, DirectPorts, HostnameProvenance, HostnameSpec, ManualIpEndpoint,
            StagedDirectWay, StagedInvitePreview, StagedOffer, StagedOfferInput, StagedWay,
            invite_v2::IdentityPin,
        };

        // Persistent configured hostnames in `/serve`:
        // - bare `Büro.Example` follows listener rebinds (7777 -> 9001)
        // - explicit `Edge.Example.:443` stays TCP-only on 443 and never infers UDP
        let persistent = vec![
            HostnameSpec::parse("Büro.Example").unwrap(),
            HostnameSpec::parse("Edge.Example.:443").unwrap(),
        ];
        // One-invite manual extras:
        // - bare `workstation.local` takes the listener port at issuance
        // - explicit manual IP `198.51.100.10:8443` stays TCP-only
        let invite_only = vec![HostnameSpec::parse("workstation.local").unwrap()];
        let manual_ips = vec![
            ManualIpEndpoint::parse("198.51.100.10:8443", DirectAddressPolicy::STANDARD).unwrap(),
        ];

        let offer_at_7777 = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(DirectPorts::from_tcp(7777).unwrap()),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: persistent.clone(),
            omit_automatic_direct: false,
            invite_only_hostnames: invite_only.clone(),
            manual_ips: manual_ips.clone(),
            relays: vec!["https://relay.example".to_owned()],
            wsl_port: Some(4096),
            policy: DirectAddressPolicy::STANDARD,
        })
        .unwrap();

        let displayed = offer_at_7777.display_entries();
        assert_eq!(displayed[0].address, "192.168.1.20:7777");
        assert_eq!(displayed[0].provenance, "automatic");
        assert_eq!(displayed[1].address, "Büro.Example:7777");
        assert_eq!(displayed[1].provenance, "persistent");
        assert_eq!(displayed[1].port_note, Some("follows listener"));
        assert_eq!(displayed[2].address, "Edge.Example.:443");
        assert_eq!(displayed[2].provenance, "persistent");
        assert_eq!(displayed[2].port_note, Some("explicit TCP"));
        assert_eq!(displayed[3].address, "198.51.100.10:8443");
        assert_eq!(displayed[3].provenance, "manual");
        assert_eq!(displayed[3].port_note, Some("explicit TCP"));
        assert_eq!(displayed[4].address, "workstation.local:7777");
        assert_eq!(displayed[4].provenance, "invite_only");
        assert_eq!(displayed[4].port_note, Some("follows listener"));

        // After a listener rebind to 9001 (even if future Phase 2 UDP 9002 opens),
        // bare names follow the listener while explicit forwarded ports stay fixed
        // and TCP-only.
        let offer_at_9001 = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(DirectPorts::from_dual(9001, 9002).unwrap()),
            automatic_ips: vec!["192.168.1.20:9001".parse().unwrap()],
            persistent_hostnames: persistent,
            omit_automatic_direct: false,
            invite_only_hostnames: invite_only,
            manual_ips,
            relays: vec![],
            wsl_port: None,
            policy: DirectAddressPolicy::STANDARD,
        })
        .unwrap();
        assert!(matches!(
            &offer_at_9001.ways[1],
            StagedWay::Direct(StagedDirectWay::Hostname(ep))
                if ep.host.display() == "Büro.Example"
                    && ep.provenance == HostnameProvenance::Persistent
                    && ep.ports == DirectPorts::from_dual(9001, 9002).unwrap()
        ));
        assert!(matches!(
            &offer_at_9001.ways[2],
            StagedWay::Direct(StagedDirectWay::Hostname(ep))
                if ep.host.display() == "Edge.Example."
                    && ep.provenance == HostnameProvenance::Persistent
                    && ep.ports == DirectPorts::from_tcp(443).unwrap()
                    && !ep.ports.has_udp()
        ));

        // Invite preview preserves spelling and keeps the suggested display name
        // strictly display-only (never added to dialable ways).
        let pin = IdentityPin::from_bytes([0x55; 32]);
        let preview =
            StagedInvitePreview::from_offer("machine-display.example", pin, &offer_at_7777);
        assert_eq!(preview.suggested_name, "machine-display.example");
        assert!(
            preview
                .ways
                .iter()
                .all(|w| !w.address.contains("machine-display.example"))
        );
        assert!(
            preview
                .ways
                .iter()
                .any(|w| w.address == "Büro.Example:7777")
        );
    }
}
