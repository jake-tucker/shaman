//! View state for pairing with and browsing Remotes.
//!
//! An Invite's preview and its redemption each name themselves with a
//! [`ConnectRequest`], and only the answer to the one awaited is taken. A
//! redemption the Server refuses for want of a login at a Relay waits on that
//! login instead — begun there, or shown again where one is under way — and
//! carries on with the same redemption, asked afresh, once the Server holds a
//! Login there however it came to: that login done, or another Server of the
//! Account restoring it. It is carried on so once: refused for want of a
//! login again, it stops there, saying why, as one whose login ended without
//! a Login does, and the reader tries again.
//!
//! Every way an Invite offers is the reader's to read whole before trusting
//! it, so the preview and a refusal too long for the box scroll rather than
//! lose anything.
//!
//! `/pair` opens on Invite entry and on the machines found at the Server's
//! Relays together ([`FoundMachines`]), so whatever the Relays answer, and
//! however late, an Invite pasted or typed goes where it always did.
//!
//! Choosing a machine waiting to be reached asks for the code its `/serve`
//! shows, in a field of its own. Nothing is sent until what was typed is a code
//! (ADR-0065), since the code gets one try, and a try that fails is not made
//! again: it is taken from the field, and the reader told to get a new one. What
//! the code delivers goes on as any Invite does, through the preview.
//!
//! Configure Remote offers to pair back as well, off by default, by whichever way
//! of delivering an Invite the reader came, saying why where it cannot be offered
//! (ADR-0066). The offers the Server holds stand in the picker as rows of their
//! own until answered, and one it made stands with the Remote it was made to,
//! until it is withdrawn or settled.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::protocol::{
    InvitePreview, InviteText, Outlook, PairBackOffers, RedeemInviteRequest, RelayLogin,
    RelayLoginOutcome, Remote, RemoteHealth, RemoteStatus, UnreachableReason, Way,
    interactive_pairing::StartInteractiveLaptopRequest,
};

use super::{
    found_machines::{FoundMachines, MachineChoice},
    interactive_pairing::LaptopInteractiveSession,
    list_window::ListWindow,
    pair_back::{Accepting, OfferBook, PairBackChoice, PickerRow, PickerRows},
    pointer_targets::PointerTargets,
    relay_overlay::{RelayOutcome, RelayRequest},
    unreachable_reason,
};

/// Maximum complete encoded Invite length in bytes (32 KiB, ADR-0118).
const MAX_INVITE_ENCODED_BYTES: usize = 32 * 1024;

/// One request the Connect overlay sent the Client's own Server — an
/// Invite's preview, or its redemption — told apart from every other so its
/// answer reaches only what asked for it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ConnectRequest(u64);

impl ConnectRequest {
    #[cfg(test)]
    pub(super) fn numbered(number: u64) -> Self {
        Self(number)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ConnectOverlay {
    state: ConnectOverlayState,
    known_names: Vec<String>,
    known_remotes: Vec<Remote>,
    remote_statuses: HashMap<String, RemoteProbeStatus>,
    /// Remotes currently undergoing an explicit bounded Check connectivity
    /// probe; coalesces duplicate Check connectivity requests per remote.
    checking_remotes: HashSet<String>,
    /// The window over the paired Remotes the picker offers.
    remotes_window: ListWindow,
    /// The window over the ways of reaching the Remote being configured.
    ways_window: ListWindow,
    /// The window over what the preview says, Row by Row, where it says
    /// more than the box holds.
    preview_window: ListWindow,
    /// The window over why a redemption was refused, Row by Row, where it
    /// says more than the Remote's details leave room for.
    refusal_window: ListWindow,
    /// The login a redemption waited on that the reader left while it was
    /// under way, at the Relay its first names, by its code.
    left_login: Option<(String, uuid::Uuid)>,
    /// The Relay a login the reader left came to stand at since, for Invite
    /// entry and the Remote's details to say the Invite now pairs.
    logged_in_at: Option<String>,
    /// The machines found at the Server's Relays, beside Invite entry.
    machines: FoundMachines,
    last_request: u64,
    /// The offers to pair back the Server holds and has made.
    offers: OfferBook,
    /// Clickable `"Set up a WSL2 distro…"` shortcut target on Windows `/pair`.
    pub(super) wsl_shortcut_target: PointerTargets<()>,
}

#[derive(Clone, Debug, Default)]
enum ConnectOverlayState {
    #[default]
    Closed,
    Loading,
    InviteEntry {
        invite: InviteText,
        /// Set when pasted or typed input exceeded [`MAX_INVITE_ENCODED_BYTES`]
        /// so [`ConnectOverlay::begin_preview`] always rejects oversize input
        /// without unbounded allocation or silent truncation.
        oversize: bool,
        error: Option<String>,
    },
    /// Experimental post-quantum interactive pairing on `L` through a shared
    /// relay (ADR-0118, #1144).
    Interactive(InteractiveEntry),
    Inspecting {
        request: ConnectRequest,
    },
    Confirming {
        invite: InviteText,
        preview: InvitePreview,
    },
    Preparing {
        request: ConnectRequest,
        invite: InviteText,
        preview: InvitePreview,
    },
    Details(ConnectDraft),
    Redeeming {
        draft: ConnectDraft,
        request: ConnectRequest,
        /// Whether it was carried on of itself once the Server held a Login
        /// at a Relay it was refused for want of one at.
        resumed: bool,
    },
    /// The redemption of `draft` waits on a login at the Relay at `relay`,
    /// which the Server refused it for want of, saying so as `refusal`.
    LoggingIn {
        draft: ConnectDraft,
        relay: String,
        refusal: String,
        step: LoginStep,
    },
    RemotePicker {
        selected: usize,
        /// Whether the selected Remote's removal has been asked for once and
        /// awaits the second press that performs it.
        armed: bool,
        note: Option<PickerNote>,
    },
    Removing {
        selected: usize,
    },
    /// An offer the Server holds being accepted, its Remote being named.
    Accepting(Accepting),
}

/// Active or concluded interactive pairing on `L` alongside the Invite entry
/// state to restore when stepping back.
#[derive(Clone, Debug)]
struct InteractiveEntry {
    session: LaptopInteractiveSession,
    invite: InviteText,
    invite_oversize: bool,
}

/// The one line a finished removal leaves on the picker, standing until the
/// next key the reader presses.
#[derive(Clone, Debug)]
struct PickerNote {
    text: String,
    failed: bool,
}

#[derive(Clone, Debug)]
enum RemoteProbeStatus {
    Checking,
    Available,
    /// Older than this Server still speaks with: Shaman there needs
    /// updating.
    Behind,
    /// No longer speaking with a Server as old as this one: Shaman here
    /// needs updating.
    Ahead,
    Unavailable(String),
    /// Unavailable for a reason its user can do something about.
    Unreachable(UnreachableReason),
    /// An endpoint answered TLS with a different server identity pin; this
    /// attempt failed alone without revoking the saved pairing (ADR-0120).
    WrongPin,
    Revoked,
}

impl RemoteProbeStatus {
    fn remembered(status: RemoteStatus) -> Self {
        match status {
            RemoteStatus::Available => Self::Available,
            RemoteStatus::Unavailable => Self::Unavailable("could not reach remote".to_owned()),
            RemoteStatus::Revoked => Self::Revoked,
            RemoteStatus::Behind => Self::Behind,
            RemoteStatus::Ahead => Self::Ahead,
        }
    }

    fn probed(health: RemoteHealth) -> Self {
        if health.wrong_pin {
            return Self::WrongPin;
        }
        match (health.status, health.unreachable) {
            (RemoteStatus::Unavailable, Some(reason)) => Self::Unreachable(reason),
            (status, _) => Self::remembered(status),
        }
    }
}

/// Where the login a redemption waits on stands.
#[derive(Clone, Debug)]
pub(super) enum LoginStep {
    /// Adding the Relay, which the Server holds no entry for, under this
    /// request, to log in there once it is added.
    Adding(RelayRequest),
    /// Beginning a login there under this request.
    Beginning(RelayRequest),
    /// Waiting for the reader to finish `login` where it says.
    Waiting(RelayLogin),
    /// The login ended, or could not be had, without a Login: why.
    Stopped(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConnectFocus {
    Name,
    Ways,
    PairBack,
}

#[derive(Clone, Debug)]
struct ConnectDraft {
    invite: InviteText,
    name: String,
    ways: Vec<Way>,
    selected: usize,
    focus: ConnectFocus,
    error: Option<String>,
    /// Whether the Remote is offered this machine too.
    pair_back: PairBackChoice,
    /// Authenticated `Prepare` result when the two-phase prepare-before-commit
    /// flow succeeded (#1274, #1292).
    prepared: Option<crate::protocol::PreparedInvite>,
    /// This machine's reviewed local connection-sharing choice for the forward
    /// pairing (initialized from `prepared.initial_local_share`).
    network_sharing: bool,
    /// Independently chosen reverse `network:read` preference when offering to
    /// pair back.
    pair_back_network_read: bool,
    /// Independently chosen reverse connection-sharing preference when offering
    /// to pair back.
    pair_back_network_sharing: bool,
}

/// The name field, the rows of ways and the option to pair back are one column
/// the arrows walk, so a reader who never reaches for Tab still arrives at
/// each, and walking off either end leads around. An Invite carrying no way to
/// order leaves the keys in the name field, where the only thing left to say
/// is the Remote's name.
impl ConnectDraft {
    fn select_previous(&mut self) {
        let Some(last) = self.ways.len().checked_sub(1) else {
            return;
        };
        match self.focus {
            ConnectFocus::Name => self.focus = ConnectFocus::PairBack,
            ConnectFocus::PairBack => {
                self.focus = ConnectFocus::Ways;
                self.selected = last;
            }
            ConnectFocus::Ways if self.selected == 0 => self.focus = ConnectFocus::Name,
            ConnectFocus::Ways => self.selected -= 1,
        }
    }

    fn select_next(&mut self) {
        if self.ways.is_empty() {
            return;
        }
        match self.focus {
            ConnectFocus::Name => {
                self.focus = ConnectFocus::Ways;
                self.selected = 0;
            }
            ConnectFocus::Ways if self.selected + 1 >= self.ways.len() => {
                self.focus = ConnectFocus::PairBack;
            }
            ConnectFocus::Ways => self.selected += 1,
            ConnectFocus::PairBack => self.focus = ConnectFocus::Name,
        }
    }
}

pub(super) struct ConnectDetails<'a> {
    pub(super) name: &'a str,
    pub(super) ways: &'a [Way],
    pub(super) selected: usize,
    pub(super) name_focused: bool,
    pub(super) ways_focused: bool,
    pub(super) pair_back_focused: bool,
    pub(super) pair_back: &'a PairBackChoice,
    pub(super) prepared: Option<&'a crate::protocol::PreparedInvite>,
    pub(super) network_sharing: bool,
    pub(super) pair_back_network_read: bool,
    pub(super) pair_back_network_sharing: bool,
    pub(super) error: Option<&'a str>,
    /// What has changed since the reader left a login the redemption waited
    /// on, where anything has.
    pub(super) note: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnectInputMode {
    Waiting,
    Invite,
    /// Choosing which shared relay to lock interactive pairing to.
    InteractiveRelay,
    /// Typing the `D -> L` verification code in Step 1 of interactive pairing.
    InteractiveCode,
    /// Handshaking, showing `L -> D` in Step 2, or concluded interactive
    /// pairing (`Esc` cancels or steps back).
    InteractiveWaiting,
    Confirm,
    Name,
    Ways,
    /// The option to pair back, whose row takes a key of its own.
    PairBack,
    Picker,
    /// The picker, on an offer held, which takes keys of its own.
    PickerOnOffer,
    /// The login a redemption waits on, shown or stopped.
    Login,
}

/// Result of choosing the highlighted machine row at Invite entry when
/// `interactive_pairing` is enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum InteractiveMachineChoice {
    /// No machine was highlighted or the overlay is not at Invite entry.
    Nothing,
    /// A non-serving or already-paired machine was highlighted and its status
    /// note is now shown; do not fall through to Invite preview.
    Told,
    /// A `Serving` peer was chosen; `Some(req)` starts immediately on a single
    /// shared relay, while `None` waits for the user to pick among relays.
    Started(Option<StartInteractiveLaptopRequest>),
}

impl ConnectOverlay {
    pub(super) fn open(&mut self) {
        self.leave_login();
        self.machines.end();
        self.state = ConnectOverlayState::Loading;
    }

    /// Opens straight on Invite entry, as `/pair` asks, answering the request
    /// the machines at the Server's Relays are looked for under. The Remote
    /// listing is still asked for behind it, so a duplicate name is refused
    /// and a successful redemption has a picker to land on.
    pub(super) fn open_invite_entry(&mut self) -> ConnectRequest {
        self.leave_login();
        self.state = ConnectOverlayState::InviteEntry {
            invite: InviteText::default(),
            oversize: false,
            error: None,
        };
        let asked = self.issue();
        self.machines.begin(asked);
        asked
    }

    pub(super) fn close(&mut self) {
        self.leave_login();
        self.machines.end();
        self.state = ConnectOverlayState::Closed;
    }

    /// The machines found at the Server's Relays.
    pub(super) fn machines(&self) -> &FoundMachines {
        &self.machines
    }

    /// The same, to take what the Relays answer.
    pub(super) fn machines_mut(&mut self) -> &mut FoundMachines {
        &mut self.machines
    }

    /// Asks the Server's Relays again where the machines are shown and all they
    /// were last asked is answered, answering the request it is asked under.
    pub(super) fn look_again(&mut self) -> Option<ConnectRequest> {
        if !matches!(self.state, ConnectOverlayState::InviteEntry { .. })
            || self.machines.is_looking()
        {
            return None;
        }
        let asked = self.issue();
        self.machines.look_again(asked);
        Some(asked)
    }

    /// Chooses the machine Row Focus stands on at Invite entry when
    /// `interactive_pairing` is off: explains how to pair by pasting a full
    /// invite or enabling experimental interactive pairing.
    pub(super) fn choose_machine(&mut self) -> bool {
        let ConnectOverlayState::InviteEntry { error, .. } = &mut self.state else {
            return false;
        };
        match self.machines.choose() {
            MachineChoice::Nothing => false,
            MachineChoice::Told => true,
            MachineChoice::AsksForItsCode(_) => {
                *error = Some(
                    "Paste an invite from /serve on that machine, or turn on interactive pairing \
                     in Experimental settings"
                        .to_owned(),
                );
                true
            }
        }
    }

    /// Chooses the machine Row Focus stands on at Invite entry when
    /// `interactive_pairing` is enabled: begins experimental two-code
    /// interactive pairing through the selected peer's shared relay(s).
    ///
    /// Returns [`InteractiveMachineChoice::Started`] when a `Serving` peer was
    /// chosen, [`InteractiveMachineChoice::Told`] when a non-serving or
    /// already-paired peer reported its status note, and
    /// [`InteractiveMachineChoice::Nothing`] when no machine was chosen.
    pub(super) fn choose_machine_interactive(&mut self) -> InteractiveMachineChoice {
        let ConnectOverlayState::InviteEntry {
            invite, oversize, ..
        } = &self.state
        else {
            return InteractiveMachineChoice::Nothing;
        };
        let invite = invite.clone();
        let invite_oversize = *oversize;
        match self.machines.choose() {
            MachineChoice::Nothing => InteractiveMachineChoice::Nothing,
            MachineChoice::Told => InteractiveMachineChoice::Told,
            MachineChoice::AsksForItsCode(machine) => {
                let owner_id = Uuid::new_v4();
                let (session, start_req) = LaptopInteractiveSession::begin(
                    owner_id,
                    machine.fingerprint,
                    machine.waiting_at,
                );
                self.state = ConnectOverlayState::Interactive(InteractiveEntry {
                    session,
                    invite,
                    invite_oversize,
                });
                InteractiveMachineChoice::Started(start_req)
            }
        }
    }

    pub(super) fn interactive(&self) -> Option<&LaptopInteractiveSession> {
        match &self.state {
            ConnectOverlayState::Interactive(entry) => Some(&entry.session),
            _ => None,
        }
    }

    pub(super) fn interactive_mut(&mut self) -> Option<&mut LaptopInteractiveSession> {
        match &mut self.state {
            ConnectOverlayState::Interactive(entry) => Some(&mut entry.session),
            _ => None,
        }
    }

    /// Returns the owning `Uuid` of any currently live interactive pairing
    /// exchange before tearing down the overlay (e.g. closing `/pair`).
    pub(super) fn live_interactive_owner(&self) -> Option<Uuid> {
        self.interactive()
            .filter(|session| session.is_live())
            .map(LaptopInteractiveSession::owner_id)
    }

    /// Transitions from interactive pairing straight to the ordinary Invite
    /// preview & confirmation screen once `L` receives a validated Invite.
    /// Delivery alone grants nothing; the user must still confirm and redeem.
    pub(super) fn interactive_delivered(
        &mut self,
        owner_id: Uuid,
        invite: InviteText,
        preview: InvitePreview,
    ) {
        if self
            .interactive()
            .is_some_and(|session| session.owner_id() == owner_id)
        {
            self.state = ConnectOverlayState::Confirming { invite, preview };
            self.preview_window.scroll_to(0);
        }
    }

    /// Leaves the interactive pairing screen back to Invite entry, wiping any
    /// displayed code. Returns `None` if not in interactive pairing,
    /// `Some(Some(owner_id))` if a live exchange must be cancelled on the
    /// Server, or `Some(None)` if it was not live (e.g. choosing relay or
    /// already closed).
    pub(super) fn leave_interactive(&mut self) -> Option<Option<Uuid>> {
        if !matches!(self.state, ConnectOverlayState::Interactive(_)) {
            return None;
        }
        let ConnectOverlayState::Interactive(entry) = std::mem::take(&mut self.state) else {
            return None;
        };
        let live_owner = entry.session.is_live().then(|| entry.session.owner_id());
        self.state = ConnectOverlayState::InviteEntry {
            invite: entry.invite,
            oversize: entry.invite_oversize,
            error: None,
        };
        Some(live_owner)
    }

    /// Remembers the login on display as one the reader left while it was
    /// under way, which goes on at the Server all the same.
    fn leave_login(&mut self) {
        if let Some((relay, login)) = self.awaited_login() {
            self.left_login = Some((relay.to_owned(), login.attempt));
        }
    }

    pub(super) fn is_open(&self) -> bool {
        !matches!(self.state, ConnectOverlayState::Closed)
    }

    pub(super) fn loading_label(&self) -> Option<&'static str> {
        match &self.state {
            ConnectOverlayState::Loading => Some("Loading remotes…"),
            ConnectOverlayState::Inspecting { .. } => Some("Inspecting invite…"),
            ConnectOverlayState::Preparing { .. } => Some("Preparing pairing…"),
            ConnectOverlayState::Redeeming { .. } => Some("Pairing remote…"),
            ConnectOverlayState::Removing { .. } => Some("Removing remote…"),
            ConnectOverlayState::Accepting(accepting) if accepting.asked() => {
                Some("Accepting the offer…")
            }
            _ => None,
        }
    }

    pub(super) fn load_remotes(&mut self, remotes: Vec<Remote>, outlook: &Outlook) {
        self.known_names = remotes.iter().map(|remote| remote.name.clone()).collect();
        // Opening `/connect` is strictly passive (ADR-0124, #1176): display
        // locally remembered standing without initiating network probes.
        self.checking_remotes.clear();
        self.remote_statuses = remotes
            .iter()
            .map(|remote| {
                (
                    remote.name.clone(),
                    RemoteProbeStatus::remembered(remote.status),
                )
            })
            .collect();
        self.known_remotes = remotes;
        // A listing that lands behind Invite entry is only what that screen
        // needs to refuse a duplicate name; the reader stays where they are.
        if !matches!(self.state, ConnectOverlayState::Loading) {
            return;
        }
        self.remotes_window.open();
        self.state = ConnectOverlayState::RemotePicker {
            selected: outlook
                .remote_name()
                .and_then(|name| {
                    self.known_remotes
                        .iter()
                        .position(|remote| remote.name == name)
                })
                .map_or(0, |index| index + 1),
            armed: false,
            note: None,
        };
    }

    /// Refreshes the Remotes the overlay lists from a pushed listing, so an
    /// open `/connect` picker never keeps a stale row for a Remote renamed or
    /// removed elsewhere and never misses one gained elsewhere.
    pub(super) fn take_remotes(
        &mut self,
        remotes: Vec<Remote>,
        changed: &shaman_client_model::remotes::RemotesChanged,
    ) {
        let old_len = self.known_remotes.len();
        let selected_fingerprint = match &self.state {
            ConnectOverlayState::RemotePicker { selected, .. } => selected
                .checked_sub(1)
                .and_then(|index| self.known_remotes.get(index))
                .map(|remote| (remote.fingerprint.clone(), remote.name.clone())),
            _ => None,
        };

        // Drop removed Remotes' probe statuses BEFORE preserving renamed ones
        // atomically, so a coalesced `remove(X) + rename(Y -> X)` keeps Y's
        // status rather than dead X's.
        let removed: std::collections::HashSet<&str> =
            changed.removed.iter().map(String::as_str).collect();
        let renames = shaman_client_model::remotes::RemoteRenames::from_renamed(&changed.renamed);
        let mut previous_statuses: HashMap<String, RemoteProbeStatus> =
            std::mem::take(&mut self.remote_statuses)
                .into_iter()
                .filter(|(name, _)| !removed.contains(name.as_str()))
                .map(|(name, status)| {
                    let name = renames.renamed_name(&name).map_or(name, str::to_owned);
                    (name, status)
                })
                .collect();
        self.checking_remotes = std::mem::take(&mut self.checking_remotes)
            .into_iter()
            .filter(|name| !removed.contains(name.as_str()))
            .map(|name| renames.renamed_name(&name).map_or(name, str::to_owned))
            .collect();
        self.remote_statuses = remotes
            .iter()
            .map(|remote| {
                let previous = self
                    .known_remotes
                    .iter()
                    .find(|known| known.fingerprint == remote.fingerprint);
                let ways_changed = previous.map(|known| &known.ways) != Some(&remote.ways);
                let prev_listed_status = previous.map(|known| known.status);
                let prev_probe = previous_statuses.remove(&remote.name);
                let status = if ways_changed || previous.is_none() {
                    RemoteProbeStatus::remembered(remote.status)
                } else {
                    match remote.status {
                        // Preserve active wrong-pin / remedy / in-flight check
                        // evidence when the server's `Remotes` push reflects
                        // the same `Unavailable` status discovered by Check
                        // connectivity.
                        RemoteStatus::Unavailable => match prev_probe {
                            Some(
                                kept @ (RemoteProbeStatus::WrongPin
                                | RemoteProbeStatus::Unreachable(_)
                                | RemoteProbeStatus::Checking),
                            ) => kept,
                            _ => RemoteProbeStatus::remembered(remote.status),
                        },
                        // Keep an existing probe observation only when the
                        // listed status itself stayed `Available`; a transition
                        // back to `Available` clears prior unreachable/wrong-pin
                        // check results.
                        RemoteStatus::Available
                            if prev_listed_status == Some(RemoteStatus::Available) =>
                        {
                            prev_probe
                                .unwrap_or_else(|| RemoteProbeStatus::remembered(remote.status))
                        }
                        _ => RemoteProbeStatus::remembered(remote.status),
                    }
                };
                (remote.name.clone(), status)
            })
            .collect();
        self.known_names = remotes.iter().map(|remote| remote.name.clone()).collect();
        self.known_remotes = remotes;

        match &mut self.state {
            ConnectOverlayState::RemotePicker {
                selected, armed, ..
            } => {
                let last = self.offers.rows(&self.known_remotes).last();
                if *selected == 0 {
                    *armed = false;
                } else if let Some((fingerprint, old_name)) = selected_fingerprint {
                    if let Some(index) = self
                        .known_remotes
                        .iter()
                        .position(|remote| remote.fingerprint == fingerprint)
                    {
                        let renamed = self.known_remotes[index].name != old_name;
                        *selected = index + 1;
                        if renamed {
                            *armed = false;
                        }
                    } else {
                        *selected = (*selected).min(last);
                        *armed = false;
                    }
                } else {
                    // Selection was on an offer row after the Remotes list.
                    let offer_offset = selected.saturating_sub(old_len + 1);
                    *selected = (self.known_remotes.len() + 1 + offer_offset).min(last);
                    *armed = false;
                }
            }
            ConnectOverlayState::Removing { selected } => {
                let last = self.offers.rows(&self.known_remotes).last();
                *selected = (*selected).min(last);
            }
            _ => {}
        }
    }

    pub(super) fn input_mode(&self) -> ConnectInputMode {
        match &self.state {
            ConnectOverlayState::InviteEntry { .. } => ConnectInputMode::Invite,
            ConnectOverlayState::Interactive(entry) => {
                if entry.session.is_choosing_relay() {
                    ConnectInputMode::InteractiveRelay
                } else if entry.session.is_awaiting_code_input() {
                    ConnectInputMode::InteractiveCode
                } else {
                    ConnectInputMode::InteractiveWaiting
                }
            }
            ConnectOverlayState::Confirming { .. } => ConnectInputMode::Confirm,
            ConnectOverlayState::Details(draft) => match draft.focus {
                ConnectFocus::Name => ConnectInputMode::Name,
                ConnectFocus::Ways => ConnectInputMode::Ways,
                ConnectFocus::PairBack => ConnectInputMode::PairBack,
            },
            ConnectOverlayState::Accepting(accepting) if !accepting.asked() => {
                ConnectInputMode::Name
            }
            ConnectOverlayState::RemotePicker { .. } => {
                if matches!(self.selected_row(), Some(PickerRow::Offer(_))) {
                    ConnectInputMode::PickerOnOffer
                } else {
                    ConnectInputMode::Picker
                }
            }
            ConnectOverlayState::LoggingIn {
                step: LoginStep::Waiting(_) | LoginStep::Stopped(_),
                ..
            } => ConnectInputMode::Login,
            ConnectOverlayState::Closed
            | ConnectOverlayState::Loading
            | ConnectOverlayState::Inspecting { .. }
            | ConnectOverlayState::Preparing { .. }
            | ConnectOverlayState::Redeeming { .. }
            | ConnectOverlayState::LoggingIn { .. }
            | ConnectOverlayState::Accepting(_)
            | ConnectOverlayState::Removing { .. } => ConnectInputMode::Waiting,
        }
    }

    /// Opens Invite entry from the picker, as `/pair` opens it, answering the
    /// request the machines are looked for under.
    pub(super) fn pair_another(&mut self) -> Option<ConnectRequest> {
        if !matches!(self.state, ConnectOverlayState::RemotePicker { .. }) {
            return None;
        }
        Some(self.open_invite_entry())
    }

    /// Says why the Remotes could not be listed on Invite entry, keeping
    /// whatever the reader has already put there: this lands as it lands, and
    /// never takes a paste with it.
    pub(super) fn fail_invite_entry(&mut self, message: String) {
        let (invite, oversize) = match &mut self.state {
            ConnectOverlayState::InviteEntry {
                invite, oversize, ..
            } => (std::mem::take(invite), *oversize),
            _ => (InviteText::default(), false),
        };
        self.state = ConnectOverlayState::InviteEntry {
            invite,
            oversize,
            error: Some(message),
        };
    }

    pub(super) fn insert(&mut self, text: &str) {
        match &mut self.state {
            ConnectOverlayState::InviteEntry {
                invite,
                oversize,
                error,
            } => {
                push_bounded_invite(&mut invite.0, oversize, text);
                *error = None;
                self.machines.focus_invite();
            }
            ConnectOverlayState::Interactive(entry) => {
                entry.session.insert_text(text);
            }
            ConnectOverlayState::Details(draft) if draft.focus == ConnectFocus::Name => {
                draft
                    .name
                    .extend(text.chars().filter(|character| !character.is_control()));
                draft.error = None;
            }
            ConnectOverlayState::Accepting(accepting) if !accepting.asked() => {
                accepting.insert(text);
            }
            _ => {}
        }
    }

    pub(super) fn delete_backward(&mut self) {
        match &mut self.state {
            ConnectOverlayState::InviteEntry {
                invite,
                oversize,
                error,
            } => {
                invite.0.pop();
                if invite.0.is_empty() {
                    *oversize = false;
                }
                *error = None;
                self.machines.focus_invite();
            }
            ConnectOverlayState::Interactive(entry) => {
                entry.session.delete_backward();
            }
            ConnectOverlayState::Details(draft) if draft.focus == ConnectFocus::Name => {
                draft.name.pop();
                draft.error = None;
            }
            ConnectOverlayState::Accepting(accepting) if !accepting.asked() => {
                accepting.delete_backward();
            }
            _ => {}
        }
    }

    /// Inspects the Invite pasted, answering the request that asks.
    pub(super) fn begin_preview(&mut self) -> Option<(ConnectRequest, InviteText)> {
        let ConnectOverlayState::InviteEntry {
            invite,
            oversize,
            error,
        } = &mut self.state
        else {
            return None;
        };
        self.machines.focus_invite();
        if *oversize || invite.0.len() > MAX_INVITE_ENCODED_BYTES {
            *error = Some("Invite exceeds the 32 KiB size limit".to_owned());
            return None;
        }
        let invite = invite.trim().to_owned();
        if invite.is_empty() {
            *error = Some("Paste an invite first".to_owned());
            return None;
        }
        let request = self.issue();
        self.state = ConnectOverlayState::Inspecting { request };
        Some((request, InviteText(invite)))
    }

    fn awaits_preview(&self, request: ConnectRequest) -> bool {
        matches!(self.state, ConnectOverlayState::Inspecting { request: awaited } if awaited == request)
    }

    /// Shows what the preview `request` asked for found, where it is the one
    /// awaited, opening on its head.
    pub(super) fn show_preview(
        &mut self,
        request: ConnectRequest,
        invite: InviteText,
        preview: InvitePreview,
    ) {
        if self.awaits_preview(request) {
            self.state = ConnectOverlayState::Confirming { invite, preview };
            self.preview_window.scroll_to(0);
        }
    }

    pub(super) fn fail_preview(
        &mut self,
        request: ConnectRequest,
        invite: InviteText,
        error: String,
    ) {
        if self.awaits_preview(request) {
            self.state = ConnectOverlayState::InviteEntry {
                invite,
                oversize: false,
                error: Some(error),
            };
        }
    }

    /// Scrolls what overflows the step the reader is on — the preview, or why
    /// a redemption was refused — by `rows`.
    pub(super) fn scroll_by(&mut self, rows: isize) {
        if let Some(window) = self.scrolled() {
            window.scroll_to(window.first().saturating_add_signed(rows));
        }
    }

    /// Scrolls what overflows the step the reader is on by `pages` of what
    /// the last frame showed of it.
    pub(super) fn page_by(&mut self, pages: isize) {
        if let Some(window) = self.scrolled() {
            let page = isize::try_from(window.capacity().saturating_sub(1).max(1)).unwrap_or(1);
            window.scroll_to(
                window
                    .first()
                    .saturating_add_signed(pages.saturating_mul(page)),
            );
        }
    }

    fn scrolled(&self) -> Option<&ListWindow> {
        match &self.state {
            ConnectOverlayState::Confirming { .. } => Some(&self.preview_window),
            ConnectOverlayState::Details(_) => Some(&self.refusal_window),
            _ => None,
        }
    }

    pub(super) fn preview_window(&self) -> &ListWindow {
        &self.preview_window
    }

    pub(super) fn refusal_window(&self) -> &ListWindow {
        &self.refusal_window
    }

    /// Begins authenticated `Prepare` from the offline preview confirmation
    /// without spending the invite or modifying permissions (#1274, #1292).
    pub(super) fn begin_prepare(
        &mut self,
    ) -> Option<(ConnectRequest, crate::protocol::PrepareInviteRequest)> {
        let ConnectOverlayState::Confirming { invite, preview } = &self.state else {
            return None;
        };
        let invite = invite.clone();
        let preview = preview.clone();
        let request = self.issue();
        let prepare = crate::protocol::PrepareInviteRequest {
            invite: invite.clone(),
            ways: preview.ways.clone(),
        };
        self.state = ConnectOverlayState::Preparing {
            request,
            invite,
            preview,
        };
        Some((request, prepare))
    }

    /// Lands the authenticated `Prepare` answer into the post-preparation
    /// review and confirmation screen (#1274, #1292).
    pub(super) fn show_prepared(
        &mut self,
        request: ConnectRequest,
        prepared: crate::protocol::PreparedInvite,
    ) {
        let ConnectOverlayState::Preparing {
            request: awaited,
            invite,
            preview,
        } = &self.state
        else {
            return;
        };
        if *awaited != request {
            return;
        }
        let initial_share = prepared.initial_local_share;
        let name = if prepared.hostname.trim().is_empty() {
            preview.hostname.clone()
        } else {
            prepared.hostname.clone()
        };
        self.state = ConnectOverlayState::Details(ConnectDraft {
            invite: invite.clone(),
            name,
            ways: preview.ways.clone(),
            selected: 0,
            focus: ConnectFocus::Name,
            error: None,
            pair_back: PairBackChoice::off_for(preview.reaches_here),
            prepared: Some(prepared),
            network_sharing: initial_share,
            pair_back_network_read: true,
            pair_back_network_sharing: true,
        });
        self.ways_window.open();
    }

    /// Handles a failed authenticated `Prepare`, falling back to `Details`
    /// with the error displayed (leaving the invite unspent and unreviewed).
    pub(super) fn fail_prepare(&mut self, request: ConnectRequest, error: String) {
        let ConnectOverlayState::Preparing {
            request: awaited,
            invite,
            preview,
        } = &self.state
        else {
            return;
        };
        if *awaited != request {
            return;
        }
        self.state = ConnectOverlayState::Details(ConnectDraft {
            invite: invite.clone(),
            name: preview.hostname.clone(),
            ways: preview.ways.clone(),
            selected: 0,
            focus: ConnectFocus::Name,
            error: Some(error),
            pair_back: PairBackChoice::off_for(preview.reaches_here),
            prepared: None,
            network_sharing: false,
            pair_back_network_read: false,
            pair_back_network_sharing: false,
        });
        self.ways_window.open();
    }

    /// Toggles this machine's reviewed local sharing choice on `Details`.
    pub(super) fn toggle_network_sharing(&mut self) -> bool {
        if let ConnectOverlayState::Details(draft) = &mut self.state
            && draft
                .prepared
                .as_ref()
                .is_some_and(|p| p.supports_network_sharing_review)
        {
            draft.network_sharing = !draft.network_sharing;
            return true;
        }
        if let ConnectOverlayState::Accepting(accepting) = &mut self.state {
            return accepting.toggle_network_sharing();
        }
        false
    }

    /// Toggles the reverse pair-back `network:read` choice on `Details`.
    pub(super) fn toggle_pair_back_network_read(&mut self) -> bool {
        if let ConnectOverlayState::Details(draft) = &mut self.state
            && draft.pair_back.chosen()
            && draft
                .prepared
                .as_ref()
                .is_some_and(|p| p.supports_network_sharing_review)
        {
            draft.pair_back_network_read = !draft.pair_back_network_read;
            return true;
        }
        false
    }

    /// Toggles the reverse pair-back connection-sharing choice on `Details`.
    pub(super) fn toggle_pair_back_network_sharing(&mut self) -> bool {
        if let ConnectOverlayState::Details(draft) = &mut self.state
            && draft.pair_back.chosen()
            && draft
                .prepared
                .as_ref()
                .is_some_and(|p| p.supports_network_sharing_review)
        {
            draft.pair_back_network_sharing = !draft.pair_back_network_sharing;
            return true;
        }
        false
    }

    pub(super) fn focus_next(&mut self) {
        match &mut self.state {
            ConnectOverlayState::Details(draft) => {
                draft.focus = match draft.focus {
                    ConnectFocus::Name => ConnectFocus::Ways,
                    ConnectFocus::Ways => ConnectFocus::PairBack,
                    ConnectFocus::PairBack => ConnectFocus::Name,
                };
            }
            ConnectOverlayState::Accepting(accepting) => {
                accepting.toggle_network_sharing();
            }
            ConnectOverlayState::InviteEntry { .. } => self.machines.focus_next(),
            _ => {}
        }
    }

    pub(super) fn select_previous(&mut self) {
        match &mut self.state {
            ConnectOverlayState::InviteEntry { .. } => self.machines.walk(false),
            ConnectOverlayState::Interactive(entry) => entry.session.select_previous_relay(),
            ConnectOverlayState::Details(draft) => {
                draft.select_previous();
                self.ways_window.reveal();
            }
            ConnectOverlayState::RemotePicker { selected, .. } => {
                let last = self.offers.rows(&self.known_remotes).last();
                *selected = selected.checked_sub(1).unwrap_or(last);
                self.remotes_window.reveal();
            }
            _ => {}
        }
    }

    pub(super) fn select_next(&mut self) {
        match &mut self.state {
            ConnectOverlayState::InviteEntry { .. } => self.machines.walk(true),
            ConnectOverlayState::Interactive(entry) => entry.session.select_next_relay(),
            ConnectOverlayState::Details(draft) => {
                draft.select_next();
                self.ways_window.reveal();
            }
            ConnectOverlayState::RemotePicker { selected, .. } => {
                let rows = self.offers.rows(&self.known_remotes).last() + 1;
                *selected = (*selected + 1) % rows;
                self.remotes_window.reveal();
            }
            _ => {}
        }
    }

    /// Reordering acts on the marked way from either field. The cursor is
    /// drawn whether or not the ways hold the keys, so a reader who reads the
    /// priority off the screen and reaches straight for Shift+↑↓ moves the row
    /// they are looking at rather than pressing a dead key.
    pub(super) fn move_way_up(&mut self) {
        if let ConnectOverlayState::Details(draft) = &mut self.state
            && draft.selected > 0
        {
            draft.ways.swap(draft.selected, draft.selected - 1);
            draft.selected -= 1;
            self.ways_window.reveal();
        }
    }

    pub(super) fn move_way_down(&mut self) {
        if let ConnectOverlayState::Details(draft) = &mut self.state
            && draft.selected + 1 < draft.ways.len()
        {
            draft.ways.swap(draft.selected, draft.selected + 1);
            draft.selected += 1;
            self.ways_window.reveal();
        }
    }

    pub(super) fn begin_redemption(&mut self) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        let ConnectOverlayState::Details(draft) = &mut self.state else {
            return None;
        };
        let name = draft.name.trim().to_owned();
        if name.is_empty() {
            draft.error = Some("Remote name cannot be empty".to_owned());
            return None;
        }
        if self.known_names.iter().any(|known| known == &name) {
            draft.error = Some(format!("A remote named `{name}` already exists"));
            return None;
        }
        let draft = draft.clone();
        Some(self.redeem(draft, false))
    }

    /// Asks afresh for the redemption a login stopped, answering the request
    /// that asks: the Server says again what it needs, if anything.
    pub(super) fn redeem_again(&mut self) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        let ConnectOverlayState::LoggingIn {
            step: LoginStep::Stopped(_),
            ..
        } = &self.state
        else {
            return None;
        };
        let ConnectOverlayState::LoggingIn { draft, .. } = std::mem::take(&mut self.state) else {
            return None;
        };
        Some(self.redeem(draft, false))
    }

    /// Redeems the Invite as `draft` says, under a request of its own —
    /// `resumed` where it is carried on of itself.
    fn redeem(
        &mut self,
        draft: ConnectDraft,
        resumed: bool,
    ) -> (ConnectRequest, RedeemInviteRequest) {
        let request = self.issue();
        let (
            network_sharing,
            network_sharing_reviewed,
            acked_serving_share,
            pair_back_grant,
            pair_back_network_sharing,
            pair_back_reviewed,
        ) = match &draft.prepared {
            Some(prepared) => {
                let reviewed = prepared.supports_network_sharing_review;
                let pb_reviewed = draft.pair_back.chosen() && reviewed;
                let pb_grant = pb_reviewed.then(|| {
                    if draft.pair_back_network_read {
                        crate::protocol::PeerGrantPreset::Operate.grant().into()
                    } else {
                        crate::protocol::PeerGrantPreset::Operate
                            .unreviewed_grant()
                            .into()
                    }
                });
                (
                    reviewed.then_some(draft.network_sharing),
                    reviewed,
                    reviewed.then_some(prepared.serving_share).flatten(),
                    pb_grant,
                    pb_reviewed.then_some(draft.pair_back_network_sharing),
                    pb_reviewed,
                )
            }
            None => (None, false, None, None, None, false),
        };
        let redemption = RedeemInviteRequest {
            invite: draft.invite.clone(),
            name: Some(draft.name.trim().to_owned()),
            ways: draft.ways.clone(),
            pair_back: draft.pair_back.chosen(),
            network_sharing,
            network_sharing_reviewed,
            acked_serving_share,
            pair_back_grant,
            pair_back_network_sharing,
            pair_back_reviewed,
        };
        self.logged_in_at = None;
        self.left_login = None;
        self.state = ConnectOverlayState::Redeeming {
            draft,
            request,
            resumed,
        };
        (request, redemption)
    }

    fn issue(&mut self) -> ConnectRequest {
        self.last_request += 1;
        ConnectRequest(self.last_request)
    }

    /// Whether the redemption `request` asked for is the one awaited.
    pub(super) fn awaits_redemption(&self, request: ConnectRequest) -> bool {
        matches!(self.state, ConnectOverlayState::Redeeming { request: awaited, .. } if awaited == request)
    }

    pub(super) fn redemption_failed(&mut self, request: ConnectRequest, error: String) {
        if !self.awaits_redemption(request) {
            return;
        }
        let ConnectOverlayState::Redeeming { mut draft, .. } = std::mem::take(&mut self.state)
        else {
            return;
        };
        draft.error = Some(error);
        self.refusal_window.scroll_to(0);
        self.state = ConnectOverlayState::Details(draft);
    }

    /// Takes the awaited redemption's refusal, as `refusal`, for want of a
    /// login at the Relay at `relay` where it was carried on of itself
    /// already: it stops there rather than log in again, and the reader
    /// tries again. Answers whether it was one.
    pub(super) fn refused_again(
        &mut self,
        request: ConnectRequest,
        relay: &str,
        refusal: &str,
    ) -> bool {
        if !matches!(
            self.state,
            ConnectOverlayState::Redeeming { request: awaited, resumed: true, .. } if awaited == request
        ) {
            return false;
        }
        let why = format!("Pairing was refused again: {refusal}");
        self.await_login(
            relay.to_owned(),
            refusal.to_owned(),
            LoginStep::Stopped(why),
        );
        true
    }

    /// Carries the redemption awaited on at once, refused for want of a
    /// login at a Relay this Client has since heard the Server holds a Login
    /// at, answering it asked afresh.
    pub(super) fn redeem_resumed(
        &mut self,
        request: ConnectRequest,
    ) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        if !self.awaits_redemption(request) {
            return None;
        }
        let ConnectOverlayState::Redeeming { draft, .. } = std::mem::take(&mut self.state) else {
            return None;
        };
        Some(self.redeem(draft, true))
    }

    /// Has the redemption awaited, refused as `refusal` for want of a login at
    /// the Relay at `relay`, wait on that login, which stands as `step`.
    pub(super) fn await_login(&mut self, relay: String, refusal: String, step: LoginStep) {
        let ConnectOverlayState::Redeeming { draft, .. } = std::mem::take(&mut self.state) else {
            return;
        };
        self.state = ConnectOverlayState::LoggingIn {
            draft,
            relay,
            refusal,
            step,
        };
    }

    /// The Relay whose addition `request` asked for, where a redemption waits
    /// on it.
    pub(super) fn awaited_addition(&self, request: RelayRequest) -> Option<&str> {
        match &self.state {
            ConnectOverlayState::LoggingIn {
                relay,
                step: LoginStep::Adding(awaited),
                ..
            } if *awaited == request => Some(relay),
            _ => None,
        }
    }

    /// The Relay a redemption waits on a login at was added: the login
    /// begins there under `request`.
    pub(super) fn begin_login(&mut self, request: RelayRequest) {
        if let ConnectOverlayState::LoggingIn { step, .. } = &mut self.state {
            *step = LoginStep::Beginning(request);
        }
    }

    pub(super) fn addition_failed(&mut self, request: RelayRequest, error: &str) {
        self.stop_where(
            |step| matches!(step, LoginStep::Adding(awaited) if *awaited == request),
            |relay| format!("Could not add the relay at {relay}: {error}"),
        );
    }

    /// The Relay whose login `request` asked to begin, where a redemption
    /// waits on it.
    pub(super) fn awaited_beginning(&self, request: RelayRequest) -> Option<&str> {
        match &self.state {
            ConnectOverlayState::LoggingIn {
                relay,
                step: LoginStep::Beginning(awaited),
                ..
            } if *awaited == request => Some(relay),
            _ => None,
        }
    }

    /// Takes the login the Server began for the beginning awaited, answering
    /// the Relay it is at, for it to be followed.
    pub(super) fn login_begun(
        &mut self,
        request: RelayRequest,
        login: &RelayLogin,
    ) -> Option<String> {
        let ConnectOverlayState::LoggingIn { relay, step, .. } = &mut self.state else {
            return None;
        };
        if !matches!(step, LoginStep::Beginning(awaited) if *awaited == request) {
            return None;
        }
        *step = LoginStep::Waiting(login.clone());
        Some(relay.clone())
    }

    pub(super) fn login_not_begun(&mut self, request: RelayRequest, error: &str) {
        self.stop_where(
            |step| matches!(step, LoginStep::Beginning(awaited) if *awaited == request),
            |relay| format!("Could not begin a login at {relay}: {error}"),
        );
    }

    /// Takes how a login at the Relay at `address` ended, as a picture of the
    /// Relay shows it. Where it is the very login the redemption waits on, a
    /// Login formed carries the redemption on — answering it, asked afresh —
    /// and any other end stops it there, saying why. A picture's other login
    /// there may be one from before, so it says nothing of this one.
    pub(super) fn login_ended(
        &mut self,
        address: &str,
        login: &RelayLogin,
    ) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        if self.left(address, login) {
            return None;
        }
        if !self
            .awaited_login()
            .is_some_and(|(relay, shown)| relay == address && shown.attempt == login.attempt)
        {
            return None;
        }
        self.login_over(address, login, None)
    }

    /// Takes how the login the follower of the login on display at the Relay
    /// at `address` followed ended. A follower follows the latest login there
    /// as it reaches the Server, so one that ends on another than the login
    /// on display ends on a later one, which replaced it: a Login it formed
    /// carries the redemption on all the same, and any other end stops the
    /// redemption there, saying so — nothing is left waiting on a login no
    /// follower follows.
    pub(super) fn followed_login_ended(
        &mut self,
        address: &str,
        login: &RelayLogin,
    ) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        if self.left(address, login) {
            return None;
        }
        let shown = self
            .awaited_login()
            .filter(|(relay, _)| *relay == address)
            .map(|(_, shown)| shown.attempt)?;
        let replaced = (shown != login.attempt)
            .then(|| format!("Another login begun at {address} replaced this one. "));
        self.login_over(address, login, replaced)
    }

    /// Carries the redemption on where `login` formed a Login, and otherwise
    /// stops it there, saying why — after `replaced`, where it ended in the
    /// place of the one on display.
    fn login_over(
        &mut self,
        address: &str,
        login: &RelayLogin,
        replaced: Option<String>,
    ) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        match &login.outcome {
            RelayLoginOutcome::Pending => None,
            RelayLoginOutcome::Done { .. } => self.carry_on(),
            outcome => {
                let why = super::relay_overlay::login_refused(address, outcome)?;
                let why = format!("{}{why}", replaced.unwrap_or_default());
                self.stop_where(|_| true, |_| why);
                None
            }
        }
    }

    /// Takes a login at the Relay at `address` that ended as `login`, where it
    /// is the one the reader left: once it formed a Login, the Invite pairs
    /// through the Relay, and the overlay says so. Answers whether it was.
    fn left(&mut self, address: &str, login: &RelayLogin) -> bool {
        let left = self
            .left_login
            .as_ref()
            .is_some_and(|(relay, code)| relay == address && *code == login.attempt);
        if !left {
            return false;
        }
        if matches!(login.outcome, RelayLoginOutcome::Done { .. }) {
            self.logged_in(address);
        } else if login.outcome.is_settled() {
            self.left_login = None;
        }
        true
    }

    /// The Server has come to hold a Login that stands at the Relay at
    /// `address`, however it came to. Where the redemption waits on a login
    /// there — whichever step that login stands at — it carries on,
    /// answering the redemption asked afresh; where the reader left that
    /// login, the overlay says the Invite now pairs.
    pub(super) fn relay_logged_in(
        &mut self,
        address: &str,
    ) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        if self
            .left_login
            .as_ref()
            .is_some_and(|(relay, _)| relay == address)
        {
            self.logged_in(address);
            return None;
        }
        if self.pending_login() != Some(address) {
            return None;
        }
        self.carry_on()
    }

    /// Says the Invite now pairs through the Relay at `address`, at whose
    /// login the reader left it: the refusal the Remote's details showed for
    /// want of it no longer stands.
    fn logged_in(&mut self, address: &str) {
        self.left_login = None;
        self.logged_in_at = Some(address.to_owned());
        if let ConnectOverlayState::Details(draft) = &mut self.state {
            draft.error = None;
        }
    }

    /// The Relay a redemption waits on a login at, where that login is yet
    /// to be had: the Relay being added, the login being begun, or the login
    /// shown — not one stopped, which waits on the reader.
    pub(super) fn pending_login(&self) -> Option<&str> {
        match &self.state {
            ConnectOverlayState::LoggingIn {
                relay,
                step: LoginStep::Adding(_) | LoginStep::Beginning(_) | LoginStep::Waiting(_),
                ..
            } => Some(relay),
            _ => None,
        }
    }

    /// The Relay whose Login, coming to stand, moves anything here: the one a
    /// redemption waits on a login at, or the one whose login the reader
    /// left.
    pub(super) fn watched_relay(&self) -> Option<&str> {
        self.pending_login()
            .or_else(|| self.left_login.as_ref().map(|(relay, _)| relay.as_str()))
    }

    /// The Relay a login the reader left came to stand at since.
    pub(super) fn logged_in_at(&self) -> Option<&str> {
        self.logged_in_at.as_deref()
    }

    /// Following the login the redemption waits on at the Relay at `address`
    /// ended before the login did: the redemption stops there, and trying
    /// again follows it afresh.
    pub(super) fn login_lost(&mut self, address: &str, error: &str) {
        if self
            .awaited_login()
            .is_some_and(|(relay, _)| relay == address)
        {
            self.stop_where(
                |_| true,
                |relay| format!("Stopped following the login at {relay}: {error}"),
            );
        }
    }

    /// The Relay a redemption waits on its reader to log in at, and the login
    /// on display there.
    pub(super) fn awaited_login(&self) -> Option<(&str, &RelayLogin)> {
        match &self.state {
            ConnectOverlayState::LoggingIn {
                relay,
                step: LoginStep::Waiting(login),
                ..
            } => Some((relay, login)),
            _ => None,
        }
    }

    /// The address the login a redemption waits on has its reader visit.
    pub(super) fn copy_login_address(&self) -> Option<String> {
        self.awaited_login().and_then(|(_, login)| {
            login
                .instructions
                .as_ref()
                .map(|i| i.verification_uri.clone())
        })
    }

    /// The code the login a redemption waits on has its reader enter.
    pub(super) fn copy_login_code(&self) -> Option<String> {
        self.awaited_login()
            .and_then(|(_, login)| login.instructions.as_ref().map(|i| i.user_code.clone()))
    }

    /// The Relay a redemption waits on a login at, and where that login
    /// stands.
    pub(super) fn login_step(&self) -> Option<(&str, &LoginStep)> {
        match &self.state {
            ConnectOverlayState::LoggingIn { relay, step, .. } => Some((relay, step)),
            _ => None,
        }
    }

    /// Redeems afresh, of itself, the Invite whose redemption waited on a
    /// login.
    pub(super) fn carry_on(&mut self) -> Option<(ConnectRequest, RedeemInviteRequest)> {
        let ConnectOverlayState::LoggingIn { .. } = &self.state else {
            return None;
        };
        let ConnectOverlayState::LoggingIn { draft, .. } = std::mem::take(&mut self.state) else {
            return None;
        };
        Some(self.redeem(draft, true))
    }

    /// Stops the login a redemption waits on where its step is as `stopping`
    /// says, saying why as `why` has it of the Relay.
    fn stop_where(
        &mut self,
        stopping: impl FnOnce(&LoginStep) -> bool,
        why: impl FnOnce(&str) -> String,
    ) {
        if let ConnectOverlayState::LoggingIn { relay, step, .. } = &mut self.state
            && stopping(step)
        {
            *step = LoginStep::Stopped(why(relay));
        }
    }

    /// Steps back from the login a redemption waits on to the Remote's
    /// details, which say why it was refused — the login goes on at the
    /// Server all the same — and closes the overlay from anywhere else.
    pub(super) fn back(&mut self) {
        self.leave_login();
        self.state = match std::mem::take(&mut self.state) {
            ConnectOverlayState::LoggingIn {
                mut draft, refusal, ..
            } => {
                draft.error = Some(refusal);
                self.refusal_window.scroll_to(0);
                ConnectOverlayState::Details(draft)
            }
            ConnectOverlayState::Accepting(accepting) if accepting.asked() => {
                ConnectOverlayState::Accepting(accepting)
            }
            ConnectOverlayState::Accepting(accepting) => ConnectOverlayState::RemotePicker {
                selected: accepting.selected(),
                armed: false,
                note: None,
            },
            _ => ConnectOverlayState::Closed,
        };
    }

    pub(super) fn remote_redeemed(&mut self, request: ConnectRequest, remote: Remote) {
        if !self.awaits_redemption(request) {
            return;
        }
        self.known_names.push(remote.name.clone());
        self.remote_statuses
            .insert(remote.name.clone(), RemoteProbeStatus::Available);
        self.known_remotes.push(remote);
        self.remotes_window.open();
        self.state = ConnectOverlayState::RemotePicker {
            selected: self.known_remotes.len(),
            armed: false,
            note: None,
        };
    }

    /// Ending a Pairing is asked for twice: the first press arms the selected
    /// Remote's removal and only the second performs it. Local is the one row
    /// no press removes.
    pub(super) fn remove_remote(&mut self) -> Option<String> {
        let ConnectOverlayState::RemotePicker {
            selected, armed, ..
        } = &self.state
        else {
            return None;
        };
        let (selected, armed) = (*selected, *armed);
        let name = selected
            .checked_sub(1)
            .and_then(|index| self.known_remotes.get(index))
            .map(|remote| remote.name.clone());
        let Some(name) = name else {
            self.disarm_removal();
            return None;
        };
        if !armed {
            self.state = ConnectOverlayState::RemotePicker {
                selected,
                armed: true,
                note: None,
            };
            return None;
        }
        self.state = ConnectOverlayState::Removing { selected };
        Some(name)
    }

    /// Puts down an armed removal and clears the note a finished one left,
    /// which every key but the one that arms removal does.
    pub(super) fn disarm_removal(&mut self) -> bool {
        match &mut self.state {
            ConnectOverlayState::RemotePicker { armed, note, .. } => {
                std::mem::take(armed) | note.take().is_some()
            }
            _ => false,
        }
    }

    pub(super) fn remote_removed(&mut self, name: &str, acknowledged: bool) {
        self.known_names.retain(|known| known != name);
        self.known_remotes.retain(|remote| remote.name != name);
        self.remote_statuses.remove(name);
        self.settle_removal(PickerNote {
            text: if acknowledged {
                format!("Removed {name}")
            } else {
                format!("Removed {name} here; it did not answer")
            },
            failed: false,
        });
    }

    pub(super) fn removal_failed(&mut self, error: String) {
        self.settle_removal(PickerNote {
            text: error,
            failed: true,
        });
    }

    fn settle_removal(&mut self, note: PickerNote) {
        let selected = match &self.state {
            ConnectOverlayState::Removing { selected, .. } => *selected,
            _ => return,
        };
        self.state = ConnectOverlayState::RemotePicker {
            selected: selected.min(self.offers.rows(&self.known_remotes).last()),
            armed: false,
            note: Some(note),
        };
    }

    pub(super) fn removal_armed(&self) -> bool {
        matches!(
            self.state,
            ConnectOverlayState::RemotePicker { armed: true, .. }
        )
    }

    /// The finished removal's one line, and whether it failed.
    pub(super) fn picker_note(&self) -> Option<(&str, bool)> {
        match &self.state {
            ConnectOverlayState::RemotePicker {
                note: Some(note), ..
            } => Some((note.text.as_str(), note.failed)),
            _ => None,
        }
    }

    /// Explicitly starts a bounded connectivity check for the currently
    /// selected Remote, coalescing duplicate presses while a check for that
    /// Remote is already in flight (ADR-0124, #1176).
    pub(super) fn begin_check_connectivity(&mut self) -> Option<String> {
        let ConnectOverlayState::RemotePicker { selected, .. } = &self.state else {
            return None;
        };
        let remote = selected
            .checked_sub(1)
            .and_then(|index| self.known_remotes.get(index))?;
        if !self.checking_remotes.insert(remote.name.clone()) {
            return None;
        }
        self.remote_statuses
            .insert(remote.name.clone(), RemoteProbeStatus::Checking);
        Some(remote.name.clone())
    }

    pub(super) fn is_checking_remote(&self, name: &str) -> bool {
        self.checking_remotes.contains(name)
    }

    pub(super) fn remote_probed(&mut self, name: &str, result: Result<RemoteHealth, String>) {
        self.checking_remotes.remove(name);
        let Some(status) = self.remote_statuses.get_mut(name) else {
            return;
        };
        *status = result.map_or_else(RemoteProbeStatus::Unavailable, RemoteProbeStatus::probed);
    }

    pub(super) fn remote_failed(&mut self, name: &str, status: RemoteStatus) {
        self.remote_statuses
            .insert(name.to_owned(), RemoteProbeStatus::remembered(status));
    }

    pub(super) fn invite_entry(&self) -> Option<(&str, Option<&str>)> {
        match &self.state {
            ConnectOverlayState::InviteEntry { invite, error, .. } => {
                Some((invite, error.as_deref()))
            }
            _ => None,
        }
    }

    pub(super) fn confirmation(&self) -> Option<&InvitePreview> {
        match &self.state {
            ConnectOverlayState::Confirming { preview, .. } => Some(preview),
            _ => None,
        }
    }

    pub(super) fn details(&self) -> Option<ConnectDetails<'_>> {
        match &self.state {
            ConnectOverlayState::Details(draft) => Some(ConnectDetails {
                name: &draft.name,
                ways: &draft.ways,
                selected: draft.selected,
                name_focused: draft.focus == ConnectFocus::Name,
                ways_focused: draft.focus == ConnectFocus::Ways,
                pair_back_focused: draft.focus == ConnectFocus::PairBack,
                pair_back: &draft.pair_back,
                prepared: draft.prepared.as_ref(),
                network_sharing: draft.network_sharing,
                pair_back_network_read: draft.pair_back_network_read,
                pair_back_network_sharing: draft.pair_back_network_sharing,
                error: draft.error.as_deref(),
                note: self
                    .logged_in_at
                    .as_ref()
                    .map(|relay| format!("Logged in at {relay}; Enter pairs through it now")),
            }),
            _ => None,
        }
    }

    /// Takes how the offers to pair back stand. An offer being accepted that no
    /// longer stands has its reader told so, back at the picker; where its
    /// answer is awaited, that answer says.
    pub(super) fn take_offers(&mut self, offers: PairBackOffers) {
        self.offers.take(offers);
        let gone = matches!(
            &self.state,
            ConnectOverlayState::Accepting(accepting)
                if !accepting.asked() && !self.offers.holds(accepting.offer().id)
        );
        if gone {
            let ConnectOverlayState::Accepting(accepting) = std::mem::take(&mut self.state) else {
                return;
            };
            self.state = ConnectOverlayState::RemotePicker {
                selected: accepting.selected(),
                armed: false,
                note: Some(PickerNote {
                    text: "That offer no longer stands".to_owned(),
                    failed: true,
                }),
            };
        }
        self.keep_selection_on_a_row();
    }

    /// Gives up what was last said of the offers, as the Server is connected
    /// to again, leaving whatever the reader has in hand as it is.
    pub(super) fn forget_offers(&mut self) {
        self.offers.forget();
        self.keep_selection_on_a_row();
    }

    fn keep_selection_on_a_row(&mut self) {
        let last = self.offers.rows(&self.known_remotes).last();
        if let ConnectOverlayState::RemotePicker { selected, .. } = &mut self.state {
            *selected = (*selected).min(last);
        }
    }

    /// The offers to pair back, as they stand.
    pub(super) fn offers(&self) -> &OfferBook {
        &self.offers
    }

    /// The rows the picker walks, where it stands.
    pub(super) fn picker_rows(&self) -> Option<PickerRows<'_>> {
        matches!(self.state, ConnectOverlayState::RemotePicker { .. })
            .then(|| self.offers.rows(&self.known_remotes))
    }

    /// The row the picker's keys are on.
    pub(super) fn selected_row(&self) -> Option<PickerRow<'_>> {
        let ConnectOverlayState::RemotePicker { selected, .. } = self.state else {
            return None;
        };
        self.offers.rows(&self.known_remotes).at(selected)
    }

    /// Begins accepting the offer the selected row is, its name offered for the
    /// reader to change.
    pub(super) fn begin_accepting(&mut self) {
        let Some(PickerRow::Offer(offer)) = self.selected_row() else {
            return;
        };
        let offer = offer.clone();
        self.state = ConnectOverlayState::Accepting(Accepting::of(offer, self.selected()));
    }

    /// The offer being accepted, its name still being typed.
    pub(super) fn accepting(&self) -> Option<&Accepting> {
        match &self.state {
            ConnectOverlayState::Accepting(accepting) if !accepting.asked() => Some(accepting),
            _ => None,
        }
    }

    /// Asks for the offer being accepted to be, under the name typed, where it
    /// names anything, carrying the reviewed reverse sharing choice.
    pub(super) fn accept_offer(&mut self) -> Option<(uuid::Uuid, String, Option<bool>)> {
        let ConnectOverlayState::Accepting(accepting) = &mut self.state else {
            return None;
        };
        accepting.ask(&self.known_names)
    }

    /// Takes the Server's answer to accepting or declining `id`, back at the
    /// picker where it took and on the name where it did not.
    pub(super) fn offer_answered(&mut self, id: uuid::Uuid, error: Option<String>) {
        if let ConnectOverlayState::Accepting(accepting) = &mut self.state
            && accepting.offer().id == id
        {
            if let Some(error) = error {
                accepting.refused(error);
                return;
            }
            let selected = accepting.selected();
            self.state = ConnectOverlayState::RemotePicker {
                selected,
                armed: false,
                note: None,
            };
            return;
        }
        if let (Some(error), ConnectOverlayState::RemotePicker { note, .. }) =
            (error, &mut self.state)
        {
            *note = Some(PickerNote {
                text: error,
                failed: true,
            });
        }
    }

    /// Declining is asked for twice, as ending a Pairing is: the first press
    /// arms it, and the second answers the offer the selected row is.
    pub(super) fn decline_selected(&mut self) -> Option<uuid::Uuid> {
        let Some(PickerRow::Offer(offer)) = self.selected_row() else {
            return None;
        };
        let id = offer.id;
        let ConnectOverlayState::RemotePicker { armed, .. } = &mut self.state else {
            return None;
        };
        if std::mem::replace(armed, true) {
            *armed = false;
            return Some(id);
        }
        None
    }

    /// The offer the selected Remote was made, where it stands to be withdrawn.
    pub(super) fn offer_to_withdraw(&self) -> Option<uuid::Uuid> {
        let Some(PickerRow::Remote(remote)) = self.selected_row() else {
            return None;
        };
        self.offers
            .made_to(&remote.name)
            .filter(|offer| !offer.withdrawn)
            .map(|offer| offer.id)
    }

    /// Says what came of withdrawing an offer.
    pub(super) fn offer_withdrawn(&mut self, error: Option<String>) {
        if let ConnectOverlayState::RemotePicker { note, .. } = &mut self.state {
            *note = Some(match error {
                Some(error) => PickerNote {
                    text: error,
                    failed: true,
                },
                None => PickerNote {
                    text: "Offer withdrawn".to_owned(),
                    failed: false,
                },
            });
        }
    }

    /// The option to pair back on the draft, where its row has the keys.
    pub(super) fn pair_back_with_keys(&mut self) -> Option<&mut PairBackChoice> {
        match &mut self.state {
            ConnectOverlayState::Details(draft) if draft.focus == ConnectFocus::PairBack => {
                draft.error = None;
                Some(&mut draft.pair_back)
            }
            _ => None,
        }
    }

    /// Whether the machine being paired with reaches this one already.
    pub(super) fn reaches_here(&self) -> bool {
        matches!(&self.state, ConnectOverlayState::Details(draft) if draft.pair_back.reaches_here())
    }

    /// Takes what the Relay list did for the option to pair back, to say so.
    pub(super) fn take_relay_outcome(&mut self, outcome: RelayOutcome) {
        if let ConnectOverlayState::Details(draft) = &mut self.state {
            draft.pair_back.take_relay_outcome(outcome);
        }
    }

    /// Puts down what the Relay list last handed back of the option.
    pub(super) fn put_down_relay_notes(&mut self) -> bool {
        match &mut self.state {
            ConnectOverlayState::Details(draft) => draft.pair_back.put_down_notes(),
            _ => false,
        }
    }

    /// Says a change to a Setting was refused where it was asked for by the
    /// option to pair back having the keys, answering whether it was.
    pub(super) fn setting_refused(&mut self, error: &str) -> bool {
        match self.pair_back_with_keys() {
            Some(choice) => {
                choice.refused(error);
                true
            }
            None => false,
        }
    }

    pub(super) fn remotes_window(&self) -> &ListWindow {
        &self.remotes_window
    }

    pub(super) fn ways_window(&self) -> &ListWindow {
        &self.ways_window
    }

    pub(super) fn remotes(&self) -> &[Remote] {
        match &self.state {
            ConnectOverlayState::RemotePicker { .. } => &self.known_remotes,
            _ => &[],
        }
    }

    pub(super) fn status_label(&self, name: &str) -> String {
        let ConnectOverlayState::RemotePicker { .. } = &self.state else {
            return String::new();
        };
        match self.remote_statuses.get(name) {
            Some(RemoteProbeStatus::Checking) | None => "Checking…".to_owned(),
            Some(RemoteProbeStatus::Available) => "Available".to_owned(),
            Some(RemoteProbeStatus::Behind) => "Too old · update Shaman there".to_owned(),
            Some(RemoteProbeStatus::Ahead) => {
                "Too new for this Shaman · update Shaman here".to_owned()
            }
            Some(RemoteProbeStatus::Unavailable(error)) => format!("Unavailable · {error}"),
            Some(RemoteProbeStatus::Unreachable(reason)) => {
                format!("Unavailable · {}", unreachable_reason::brief(reason))
            }
            Some(RemoteProbeStatus::WrongPin) => "Unavailable · wrong server identity".to_owned(),
            Some(RemoteProbeStatus::Revoked) => "Revoked".to_owned(),
        }
    }

    /// Whether the most recent explicit Check connectivity for `name` observed
    /// a mismatched server identity pin (attempt-scoped; never revoked).
    pub(super) fn is_wrong_pin(&self, name: &str) -> bool {
        matches!(
            self.remote_statuses.get(name),
            Some(RemoteProbeStatus::WrongPin)
        )
    }

    /// Why the selected Remote cannot be reached, in full, where its user can
    /// do something about it: more than its row has room to say.
    pub(super) fn selected_detail(&self) -> Option<String> {
        let ConnectOverlayState::RemotePicker { selected, .. } = self.state else {
            return None;
        };
        let remote = self.known_remotes.get(selected.checked_sub(1)?)?;
        match self.remote_statuses.get(&remote.name)? {
            RemoteProbeStatus::Unreachable(reason) => Some(unreachable_reason::in_full(reason)),
            RemoteProbeStatus::WrongPin => {
                Some(shaman_client_model::connectivity::WRONG_PIN_ATTEMPT_MESSAGE.to_owned())
            }
            _ => None,
        }
    }

    /// The Relays the selected Remote Serves through, as it last told this
    /// Server, by address: listed with it whether or not this Server holds an
    /// entry for them, and used only where it does.
    pub(super) fn selected_relays(&self) -> Vec<&str> {
        let ConnectOverlayState::RemotePicker { selected, .. } = self.state else {
            return Vec::new();
        };
        selected
            .checked_sub(1)
            .and_then(|index| self.known_remotes.get(index))
            .map_or_else(Vec::new, |remote| {
                remote
                    .ways
                    .iter()
                    .filter_map(|way| match way {
                        Way::Relay(address) => Some(address.as_str()),
                        Way::Direct(_) | Way::Hostname { .. } | Way::Wsl { .. } => None,
                        Way::Unknown => None,
                    })
                    .collect()
            })
    }

    pub(super) fn selected(&self) -> usize {
        match self.state {
            ConnectOverlayState::RemotePicker { selected, .. } => selected,
            _ => 0,
        }
    }

    pub(super) fn selected_outlook(&self) -> Option<Outlook> {
        let ConnectOverlayState::RemotePicker { selected, .. } = self.state else {
            return None;
        };
        if selected == 0 {
            return Some(Outlook::Local);
        }
        let remote = self.known_remotes.get(selected - 1)?;
        matches!(
            self.remote_statuses.get(&remote.name),
            Some(RemoteProbeStatus::Available)
        )
        .then(|| Outlook::Remote(remote.name.clone()))
    }
}

/// Appends user-pasted or typed invite text to `dest` without exceeding
/// [`MAX_INVITE_ENCODED_BYTES`], setting `*oversize = true` as soon as any
/// character would cross the 32 KiB byte limit (including multi-byte UTF-8
/// characters at the boundary) so input is never silently truncated.
///
/// Interior whitespace is preserved so submission trims surrounding whitespace
/// alone (ADR-0118).
fn push_bounded_invite(dest: &mut String, oversize: &mut bool, text: &str) {
    if *oversize {
        return;
    }
    for character in text.chars() {
        if dest.len() + character.len_utf8() > MAX_INVITE_ENCODED_BYTES {
            *oversize = true;
            break;
        }
        dest.push(character);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_entry_flags_oversize_at_multibyte_utf8_boundaries() {
        // 32,767 ASCII bytes + 2-byte UTF-8 char ('é') = 32,769 > 32,768.
        let mut overlay = ConnectOverlay::default();
        overlay.open_invite_entry();
        let almost_full = format!(
            "shaman-v2-{}",
            "A".repeat(MAX_INVITE_ENCODED_BYTES - "shaman-v2-".len() - 1)
        );
        assert_eq!(almost_full.len(), MAX_INVITE_ENCODED_BYTES - 1);
        overlay.insert(&almost_full);
        overlay.insert("é");
        assert!(overlay.begin_preview().is_none());
        let (_, error) = overlay.invite_entry().unwrap();
        assert_eq!(error, Some("Invite exceeds the 32 KiB size limit"));

        // 32,766 ASCII bytes + 3-byte UTF-8 char ('€') = 32,769 > 32,768.
        let mut overlay = ConnectOverlay::default();
        overlay.open_invite_entry();
        let two_short = format!(
            "shaman-v2-{}",
            "A".repeat(MAX_INVITE_ENCODED_BYTES - "shaman-v2-".len() - 2)
        );
        assert_eq!(two_short.len(), MAX_INVITE_ENCODED_BYTES - 2);
        overlay.insert(&two_short);
        overlay.insert("€");
        assert!(overlay.begin_preview().is_none());
        let (_, error) = overlay.invite_entry().unwrap();
        assert_eq!(error, Some("Invite exceeds the 32 KiB size limit"));

        // 32,766 ASCII bytes + 2-byte UTF-8 char ('é') = exact 32,768 fits.
        let mut overlay = ConnectOverlay::default();
        overlay.open_invite_entry();
        overlay.insert(&two_short);
        overlay.insert("é");
        assert!(overlay.begin_preview().is_some());
    }

    #[test]
    fn v2_paste_preserves_interior_whitespace_and_trims_only_surrounding() {
        let mut overlay = ConnectOverlay::default();
        overlay.open_invite_entry();
        overlay.insert("  shaman-v2-AAA BBB\r\n ");
        let (_, invite) = overlay.begin_preview().expect("submitted for preview");
        assert_eq!(invite.0, "shaman-v2-AAA BBB");
    }
}
