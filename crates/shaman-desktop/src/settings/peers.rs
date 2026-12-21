//! "Paired machines", beneath the Serving rows of the settings view's Remote access group: the machines and phones that
//! may reach this machine's Server, as it tells them live, what each may do here and how to change or end that.
//!
//! What a row says, the Grant being edited and what asks before a removal are the model's
//! (`shaman_client_model::paired_peers`), the TUI's too; how they are laid out is here
//! ([`PeersView`]). An edit is kept apart until "Save", which asks for the whole of it at once, since narrowing a Peer
//! part by part would cut what it follows and stop what its Agents have running more than once. Each request is the
//! window's own ([`crate::run::own`]); what it changed arrives with the Peers the Server tells next, so an answer here
//! only says whether it was done. Invite actions open the shared serving review.

use rune::{Cursor, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit, SegmentedControl};
use shaman_client_model::access::{MachineAccess, OfferRoute, PendingOffer};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::paired_peers::{
    ALLOWED, CUSTOM_GRANT_ABOUT, ChoiceWords, GrantChoice, GrantDraft, PAUSED_NETWORK_READ_NOTE,
    POSTURE_LIMIT, PRESET, PeerEdit, PeerEditAnswered, PeerNetworkReadRight, PeerReading,
    capability_words, ceiling_words, eligible_relationships_summary,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{Peer, PeerCapability, PostureCeiling};

use super::MAIN_TAB_INDEX;
use crate::run::Ask;
use crate::run::own::{OwnRequest, PeersAnswer, PeersRequest};
use crate::theme;
use crate::window::Window;

pub(crate) mod offers;
pub(crate) mod removal;
#[cfg(test)]
mod tests;

/// What heads the section.
pub(crate) const HEADING: &str = "Paired machines";

/// What the section says where no Peer is paired, and how one comes to be.
pub(crate) const NONE_PAIRED: &str = "No machine or phone is paired with this one. Pair to use another computer from here. To let a computer or phone access this machine, turn on serving and create a one-use invite.";

/// What opens a Peer's editor, and what it ends by.
pub(crate) const EDIT_ACCESS: &str = "Edit access";
pub(crate) const SAVE: &str = "Save";
pub(crate) const CANCEL: &str = "Cancel";

/// What opens each confirmation.
pub(crate) const REMOVE_PEER: &str = "Remove peer…";
pub(crate) const REMOVE_ALL_PEERS: &str = "Remove all peers…";

/// What a Peer's fingerprint says once its whole was copied.
const COPIED: &str = "Copied";

/// What the keys of everything in the section begin with, by which the sheet leaves Return to the controls there.
pub(crate) const KEY_PREFIX: &str = "settings-peer";

pub(crate) const SECTION_KEY: &str = "settings-peers";
pub(crate) const HEADING_KEY: &str = "settings-peers-heading";
pub(crate) const COUNT_KEY: &str = "settings-peers-count";
pub(crate) const EMPTY_KEY: &str = "settings-peers-empty";
pub(crate) const REMOVE_ALL_KEY: &str = "settings-peers-remove-all";
pub(crate) const PRESETS_KEY: &str = "settings-peer-presets";
pub(crate) const CEILINGS_KEY: &str = "settings-peer-ceilings";
pub(crate) const WARNING_KEY: &str = "settings-peer-warning";
pub(crate) const NETWORK_REVIEW_KEY: &str = "settings-peer-network-review";
pub(crate) const NETWORK_REVIEW_ELIGIBLE_KEY: &str = "settings-peer-network-review-eligible";
pub(crate) const NETWORK_REVIEW_CONFIRM_KEY: &str = "settings-peer-network-review-confirm";
pub(crate) const REFUSAL_KEY: &str = "settings-peer-refusal";
pub(crate) const SAVE_KEY: &str = "settings-peer-save";
pub(crate) const CHANGES_KEY: &str = "settings-peer-changes";
pub(crate) const CANCEL_KEY: &str = "settings-peer-cancel";

/// The key of the Peer `id`'s row, and of `part` of it.
pub(crate) fn peer_key(id: &str) -> String {
    format!("{KEY_PREFIX}-{id}")
}

pub(crate) fn part_key(id: &str, part: &str) -> String {
    format!("{KEY_PREFIX}-{id}-{part}")
}

/// The key of the checkbox that allows `capability` in the editor open.
pub(crate) fn capability_key(capability: PeerCapability) -> String {
    format!("{KEY_PREFIX}-allow-{}", capability.wire_name())
}

/// What the window holds of the section beside the Peers the model has.
#[derive(Clone, Debug, Default)]
pub(crate) struct PeersView {
    withdrawing: Option<(uuid::Uuid, String)>,
    withdrawal_pending: Option<(uuid::Uuid, String)>,
    offer: Option<offers::Review>,
    offer_message: Option<(String, String)>,
    #[cfg(any(debug_assertions, test))]
    pub(crate) preview_editor: bool,
    #[cfg(any(debug_assertions, test))]
    pub(crate) preview_machines: bool,
    /// Expanded machine rows follow the pin across local renames.
    managing: std::collections::HashSet<String>,
    /// Rows opened from inside the sheet. Direct routes start at their own root.
    opened_here: Vec<String>,
    /// The Peer whose access is being edited, under its own row.
    edit: Option<PeerEdit>,
    /// The removal asked about, while its confirmation stands.
    pub(super) removal: Option<removal::RemovalDialog>,
    /// The Peer whose fingerprint was copied last.
    copied: Option<String>,
    /// The Peer whose saved identity details (full 64-hex fingerprint, algorithm,
    /// and attributed storage claim) are currently expanded.
    expanded_details: Option<String>,
    /// Incoming Peer whose connection-sharing expansion review panel is open,
    /// together with whether the owner has ticked the review confirmation.
    sharing_review: Option<(String, bool)>,
    /// Last refusal returned by `PUT /v1/pairing/peers/{id}/network-sharing`.
    sharing_refusal: Option<(String, String)>,
    next_request_id: u64,
}

impl PeersView {
    /// Lets go of everything the reader has open here.
    pub(super) fn clear(&mut self) {
        *self = Self {
            next_request_id: self.next_request_id,
            ..Self::default()
        };
    }

    /// An interruption discards drafts, but preserves expanded machine rows.
    pub(super) fn clear_transient(&mut self) {
        let managing = std::mem::take(&mut self.managing);
        self.clear();
        self.managing = managing;
    }

    pub(crate) fn manage(&mut self, pin: String) {
        self.managing.insert(pin);
    }

    pub(crate) fn retain_paired(&mut self, peers: &[Peer], remotes: &[shaman_protocol::Remote]) {
        self.managing.retain(|pin| {
            peers.iter().any(|p| p.fingerprint == *pin)
                || remotes.iter().any(|r| r.fingerprint == *pin)
        });
        self.opened_here.retain(|pin| self.managing.contains(pin));
    }

    pub(super) fn take_request_id(&mut self) -> u64 {
        self.next_request_id += 1;
        self.next_request_id
    }

    /// Opens `peer`'s editor with `change` made, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_edit(&mut self, peer: &Peer, change: impl FnOnce(&mut GrantDraft)) {
        self.edit = PeerEdit::of(peer);
        if let Some(edit) = self.edit.as_mut() {
            edit.change_draft(change);
        }
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_remote_removal(&mut self, remote: &shaman_protocol::Remote) {
        self.removal = Some(removal::RemovalDialog::of(removal::Target::Remote(
            remote.into(),
        )));
    }
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_end_invite(&mut self) {
        self.removal = Some(removal::RemovalDialog::of(removal::Target::Invite(1)));
    }

    /// Stands the confirmation for removing the Peer `id`, or every one, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_removal(
        &mut self,
        peer: Option<&Peer>,
        review: Box<shaman_protocol::InboundReview>,
    ) {
        self.removal = Some(removal::RemovalDialog::of(
            peer.map_or(removal::Target::Every(review), |p| {
                removal::Target::One(p.id.clone(), p.paired_at)
            }),
        ));
    }

    /// Opens the connection-sharing expansion review panel for Peer `id`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_sharing_review(&mut self, id: String, confirmed: bool) {
        self.sharing_review = Some((id, confirmed));
        self.sharing_refusal = None;
    }

    /// Shows a connection-sharing refusal banner on Peer `id`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_sharing_refusal(&mut self, id: String, message: String) {
        self.sharing_review = None;
        self.sharing_refusal = Some((id, message));
    }

    pub(super) fn has_input(&self) -> bool {
        self.edit
            .as_ref()
            .is_some_and(|edit| !edit.is_saving() && edit.draft().request().is_some())
            || self.offer.as_ref().is_some_and(offers::Review::has_input)
            || matches!(self.sharing_review, Some((_, true)))
    }

    pub(super) fn discard_input(&mut self) {
        self.withdrawing = None;
        self.offer.take_if(|f| !f.busy);
        self.edit.take_if(|edit| !edit.is_saving());
        self.sharing_review = None;
    }

    /// The edit open, where one is.
    pub(crate) fn edit(&self) -> Option<&PeerEdit> {
        self.edit.as_ref()
    }

    fn edits(&self, peer: &Peer) -> Option<&PeerEdit> {
        self.edit.as_ref().filter(|edit| edit.peer_id() == peer.id)
    }
}

/// `request`, as the window asks it.
pub(super) fn peers_ask(request: PeersRequest) -> Ask {
    Ask::Own(OwnRequest::Peers(request))
}

pub(crate) struct FocusedMachine {
    outbound: Option<String>,
    index: usize,
    fingerprint: String,
}

impl Window {
    /// Keep the row position only as a fallback when the pin disappears.
    pub(crate) fn focused_machine(&self, tx: &Tx) -> Option<FocusedMachine> {
        if !self.settings.is_open()
            || self.settings.group != shaman_protocol::settings::SettingGroup::RemoteAccess
        {
            return None;
        }
        // A remote name can itself start with another name and a hyphen.
        let outbound = tx.focused().and_then(|key| {
            self.model
                .remotes()
                .listed()
                .iter()
                .filter(|remote| {
                    key.starts_with(&super::serving::remote_part_key(&remote.name, ""))
                })
                .max_by_key(|remote| remote.name.len())
        });
        let machines = self.model.machines();
        let index = machines
            .iter()
            .position(|machine| {
                outbound.is_some_and(|remote| remote.fingerprint == machine.fingerprint)
                    || tx.focused().is_some_and(|key| {
                        key == part_key(machine.fingerprint, "manage")
                            || machine.peer.is_some_and(|peer| {
                                key.starts_with(&format!("{}-", peer_key(&peer.id)))
                            })
                    })
            })
            .or_else(|| {
                machines.iter().position(|machine| {
                    machine
                        .peer
                        .is_some_and(|peer| self.settings.peers.edits(peer).is_some())
                })
            })?;
        Some(FocusedMachine {
            index,
            fingerprint: machines[index].fingerprint.to_owned(),
            outbound: outbound.map(|remote| remote.name.clone()),
        })
    }

    pub(crate) fn restore_machine(&mut self, focus: FocusedMachine, tx: &mut Tx) {
        let FocusedMachine {
            index,
            fingerprint: pin,
            outbound,
        } = focus;
        let machines = self.model.machines();
        if let Some(machine) = machines.iter().find(|machine| machine.fingerprint == pin) {
            if let Some(name) = outbound
                && !machine.remotes.iter().any(|remote| remote.name == name)
            {
                self.focus_machine(Some(pin), false, tx);
            }
            return;
        }
        let next = machines
            .get(index)
            .or_else(|| machines.last())
            .map(|machine| machine.fingerprint.to_owned());
        self.focus_machine(next, false, tx);
    }

    pub(super) fn focus_machine(&mut self, pin: Option<String>, expand: bool, tx: &mut Tx) {
        let key = if let Some(pin) = pin {
            let key = part_key(&pin, "manage");
            if expand {
                self.settings.peers.manage(pin);
            }
            key
        } else {
            SECTION_KEY.to_owned()
        };
        tx.focus_when_shown(key.clone(), true);
        tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, key);
    }

    pub(super) fn back_in_access(&mut self, tx: &mut Tx) -> bool {
        if self.settings.group != shaman_protocol::settings::SettingGroup::RemoteAccess {
            return false;
        }
        if self.model.access_reading().editor.draft().is_some() {
            self.cancel_remote_edit(tx);
            return true;
        }
        if self.settings.peers.disarm_offer(tx) {
            return true;
        }
        if self.cancel_peer_edit(tx) {
            return true;
        }
        let peers = &mut self.settings.peers;
        let key = if let Some(review) = peers.offer.take_if(|f| !f.busy) {
            part_key(&review.offer.fingerprint, "review-offer")
        } else if let Some((id, _)) = peers.sharing_review.take() {
            part_key(&id, "sharing-toggle")
        } else if let Some(id) = peers.expanded_details.take() {
            part_key(&id, "details")
        } else if let Some(key) = self.settings.serving.back_in_remote() {
            key
        } else if self.model.issuance().showing_qr {
            self.model.show_invite_qr(false, self.invite_now());
            "invite-toggle-qr".to_owned()
        } else if self.model.issuance().revealed {
            self.model.reveal_invite(false);
            "invite-reveal".to_owned()
        } else if self.model.invite_choices().is_some() {
            self.model.cancel_invite_ways();
            "invite-ways".to_owned()
        } else if let Some(pin) = peers.opened_here.pop() {
            self.toggle_machine(&pin);
            part_key(&pin, "manage")
        } else {
            return false;
        };
        tx.focus_when_shown(key.clone(), true);
        tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, key);
        true
    }

    fn toggle_machine(&mut self, pin: &str) {
        let view = &mut self.settings.peers;
        if !view.managing.remove(pin) {
            view.manage(pin.to_owned());
            view.opened_here.push(pin.to_owned());
            return;
        }
        view.withdrawing.take_if(|(_, p)| p == pin);
        view.opened_here.retain(|opened| opened != pin);
        view.offer
            .take_if(|form| form.offer.fingerprint == pin && !form.busy);

        if self.model.access_reading().editor.editing(pin) {
            self.model.remote_editor().close();
        }
        // Closing one machine abandons only its private drafts. An accepted
        // save still needs to receive its own answer.
        if let Some(peer) = self.model.peers().iter().find(|p| p.fingerprint == pin) {
            if view.edits(peer).is_some_and(|edit| !edit.is_saving()) {
                view.edit = None;
            }
            if view
                .sharing_review
                .as_ref()
                .is_some_and(|(id, _)| *id == peer.id)
            {
                view.sharing_review = None;
            }
            if view.expanded_details.as_ref() == Some(&peer.id) {
                view.expanded_details = None;
            }
        }
        for remote in self
            .model
            .remotes()
            .listed()
            .iter()
            .filter(|r| r.fingerprint == pin)
        {
            self.settings.serving.close_remote_details(&remote.name);
        }
    }

    /// Opens the editor of what the Peer `id` may do.
    pub(crate) fn edit_peer(&mut self, id: &str, tx: &mut Tx) {
        if !self.model.access_reading().ready {
            return;
        }
        let Some(peer) = self.model.peers().iter().find(|p| p.id == id) else {
            return;
        };
        if self
            .settings
            .peers
            .edit
            .as_ref()
            .is_some_and(|edit| edit.is_saving() || edit.peer_id() == id)
            || self.guard_access_switch(
                super::switch::Destination::Peer {
                    id: id.to_owned(),
                    fingerprint: peer.fingerprint.clone(),
                },
                tx,
            )
        {
            return;
        }
        let view = &mut self.settings.peers;
        let peer = self.model.peers().iter().find(|peer| peer.id == id);
        view.edit = peer.and_then(PeerEdit::of);
        if view.edit.is_some() {
            tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, SAVE_KEY);
        }
    }

    /// Changes the Grant being edited by `change`, where one is and is not being saved.
    fn change_peer_grant(&mut self, change: impl FnOnce(&mut GrantDraft)) {
        if let Some(edit) = self.settings.peers.edit.as_mut() {
            edit.change_draft(change);
        }
    }

    /// Toggles the owner's deliberate review confirmation for granting
    /// `network:read` in the open Peer editor.
    fn toggle_peer_network_read_review(&mut self) {
        if let Some(edit) = self.settings.peers.edit.as_mut() {
            edit.set_network_read_reviewed(!edit.network_read_reviewed());
        }
    }

    /// Lets go of the edit open, unless it is being saved, and answers whether one was open.
    pub(crate) fn cancel_peer_edit(&mut self, tx: &mut Tx) -> bool {
        let view = &mut self.settings.peers;
        let Some(edit) = &view.edit else {
            return false;
        };
        if !edit.is_saving() {
            tx.focus_when_shown(part_key(edit.peer_id(), "edit"), false);
            view.edit = None;
        }
        true
    }

    /// Asks the Server for the whole of the edit open, in one request.
    pub(crate) fn save_peer_edit(&mut self) {
        if !self.model.access_reading().ready {
            return;
        }
        let request_id = self.settings.peers.take_request_id();
        let view = &mut self.settings.peers;
        let Some((peer_id, request)) = view.edit.as_mut().and_then(|edit| {
            let request = edit.save(request_id)?;
            Some((edit.peer_id().to_owned(), request))
        }) else {
            return;
        };
        self.reply(vec![peers_ask(PeersRequest::Update {
            request_id,
            peer_id,
            request,
        })]);
    }

    /// Copies the whole of the Peer `id`'s fingerprint.
    fn copy_peer_fingerprint(&mut self, id: &str, tx: &mut Tx) {
        let Some(peer) = self.model.peers().iter().find(|peer| peer.id == id) else {
            return;
        };
        self.services.clipboard.copy(tx, peer.fingerprint.clone());
        self.settings.peers.copied = Some(id.to_owned());
    }

    /// Toggles the inline details panel (full 64-hex fingerprint and saved
    /// attributed identity details) for the Peer `id`.
    pub(crate) fn toggle_peer_details(&mut self, id: &str) {
        let expanded = &mut self.settings.peers.expanded_details;
        if expanded.as_deref() == Some(id) {
            *expanded = None;
        } else {
            *expanded = Some(id.to_owned());
        }
    }

    /// Opens or closes the connection-sharing expansion review panel for
    /// incoming Peer `id`.
    pub(crate) fn open_peer_sharing_review(&mut self, id: &str, tx: &mut Tx) {
        if !self.model.access_reading().ready {
            return;
        }
        let view = &mut self.settings.peers;
        if view
            .sharing_review
            .as_ref()
            .is_some_and(|(peer_id, _)| peer_id == id)
        {
            view.sharing_review = None;
        } else {
            view.sharing_review = Some((id.to_owned(), false));
            tx.scroll_into_view_in(
                super::SETTINGS_LIST_KEY,
                part_key(id, "sharing-review-enable"),
            );
        }
        view.sharing_refusal = None;
    }

    /// Toggles the confirmation checkbox inside the open connection-sharing
    /// review panel for Peer `id`.
    pub(crate) fn toggle_peer_sharing_review_confirm(&mut self, id: &str) {
        if let Some((peer_id, confirmed)) = self.settings.peers.sharing_review.as_mut()
            && peer_id == id
        {
            *confirmed = !*confirmed;
        }
    }

    /// Cancels any open connection-sharing review panel for an incoming Peer.
    pub(crate) fn cancel_peer_sharing_review(&mut self) {
        self.settings.peers.sharing_review = None;
    }

    /// Sends `PUT /v1/pairing/peers/{id}/network-sharing`. Withdrawing
    /// (`share == false`) takes effect locally immediately without review;
    /// enabling (`share == true`) is only sent after explicit confirmation.
    pub(crate) fn set_peer_network_sharing(&mut self, id: &str, share: bool) {
        if !self.model.access_reading().ready {
            return;
        }
        let request_id = self.settings.peers.take_request_id();
        self.settings.peers.sharing_review = None;
        self.settings.peers.sharing_refusal = None;
        self.reply(vec![peers_ask(PeersRequest::SetNetworkSharing {
            request_id,
            peer_id: id.to_owned(),
            share,
        })]);
    }

    /// Takes that the Server has told its Peers anew: an edit goes on over what its Peer holds now, and what was open
    /// over a Peer no longer paired goes.
    pub(crate) fn peers_told(&mut self, tx: &mut Tx) {
        let peers = self.model.peers();
        let view = &mut self.settings.peers;
        if view.edit.as_mut().is_some_and(|edit| !edit.follow(peers)) {
            view.edit = None;
        }
        if let Some((peer_id, _)) = &view.sharing_review
            && !peers
                .iter()
                .any(|peer| peer.id == *peer_id && !peer.network_sharing.local_share)
        {
            view.sharing_review = None;
        }
        if view
            .removal
            .as_ref()
            .is_some_and(|dialog| dialog.words(peers).is_none())
        {
            self.finish_removal(tx);
        }
        self.reconcile_fleet_sharing();
    }

    /// What one of the section's requests came to. What it changed is told with the Peers.
    pub(crate) fn take_peers_answer(&mut self, answer: PeersAnswer, tx: &mut Tx) {
        match answer {
            PeersAnswer::Updated { request_id, result } => {
                if self.settings.fleet_sharing.owns_request(request_id) {
                    self.land_fleet_sharing_answer(
                        request_id,
                        result.map_err(|failure| failure.message),
                    );
                    return;
                }
                let view = &mut self.settings.peers;
                let Some(edit) = view.edit.as_mut() else {
                    return;
                };
                match edit.answered(request_id, result.map_err(|failure| failure.message)) {
                    PeerEditAnswered::NotAwaited => {}
                    PeerEditAnswered::Saved => {
                        tx.focus_when_shown(part_key(edit.peer_id(), "edit"), false);
                        view.edit = None;
                    }
                    PeerEditAnswered::Refused => {
                        // Saying why takes a line, which would push the way to ask again out of view.
                        tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, SAVE_KEY);
                    }
                }
            }
            PeersAnswer::NetworkSharingSet {
                request_id,
                peer_id,
                result,
            } => {
                if self.settings.fleet_sharing.owns_request(request_id) {
                    self.land_fleet_sharing_answer(
                        request_id,
                        result.map_err(|failure| failure.message),
                    );
                    return;
                }
                self.settings.peers.sharing_refusal =
                    result.err().map(|failure| (peer_id, failure.message));
            }
            PeersAnswer::RemoteRemoved { request_id, result } => {
                if self
                    .settings
                    .peers
                    .removal
                    .as_ref()
                    .is_some_and(|dialog| dialog.awaits(request_id))
                {
                    if let Ok(answer) = &result {
                        self.model
                            .report_removal(shaman_client_model::access::removal_outcome(answer));
                    }
                    self.land_peer_removal(request_id, result.map(drop), tx);
                } else {
                    use crate::notice_strip::{StripNotice, StripNoticeId, StripNoticeKind};
                    use shaman_client_model::notice::NoticeSeverity;
                    let (text, severity) = match result {
                        Ok(answer) => (
                            shaman_client_model::access::removal_outcome(&answer),
                            if answer.acknowledged {
                                NoticeSeverity::Info
                            } else {
                                NoticeSeverity::Warning
                            },
                        ),
                        Err(error) => (error.message, NoticeSeverity::Error),
                    };
                    self.notices.raise(StripNotice {
                        kind: StripNoticeKind::RemoteRemoval,
                        id: StripNoticeId::RemoteRemoval(request_id),
                        severity,
                        text,
                        action: None,
                    });
                }
            }
            PeersAnswer::Removed { request_id, result } => {
                self.land_peer_removal(request_id, result, tx);
            }
        }
    }
}

/// `button`, kept among the sheet's Tab stops whether or not macOS's Keyboard Navigation is on, and pressed by Return.
fn reached(button: El) -> El {
    button
        .tab_index(MAIN_TAB_INDEX)
        .press_on_return()
        .on_key(|_: &mut Window, _, _| false)
}

/// Paired machines in peer order, followed by outbound-only machines.
pub(super) fn section(window: &Window, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let machines = window.model.machines();
    let remove_all = reached(
        Button::new(REMOVE_ALL_PEERS)
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Small)
            .disabled(
                !window.model.access_reading().ready || window.model.inbound_review().is_empty(),
            )
            .on_press(Window::open_removal_of_every_peer)
            .build(kit)
            .key(REMOVE_ALL_KEY),
    );
    let mut list = col()
        .key(SECTION_KEY)
        .focusable(true)
        .role("group")
        .label(HEADING)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pt(4.0)
        .pb(16.0)
        .gap(8.0)
        .child(
            row()
                .key("settings-peers-header")
                .w_full()
                .px(8.0)
                .gap(6.0)
                .center_y()
                .child(
                    text(HEADING)
                        .key(HEADING_KEY)
                        .role("heading")
                        .level(3)
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(machines.len().to_string())
                        .key(COUNT_KEY)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .label(match machines.len() {
                            1 => "1 machine".to_owned(),
                            count => format!("{count} machines"),
                        }),
                )
                .child(el().grow(1.0))
                .child(remove_all),
        );
    #[cfg(any(debug_assertions, test))]
    if window.settings.peers.preview_machines {
        list = list.on_layout_tx(|window: &mut Window, _, tx: &mut Tx| {
            window.settings.peers.preview_machines = false;
            tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, SECTION_KEY);
        });
    }
    if let Some(message) = window.model.access_reading().editor.notice() {
        list = list.child(
            text(message.to_owned())
                .key("remote-edit-notice")
                .role("status")
                .label(message.to_owned())
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        );
    }
    let access = window.model.access_reading();
    if let Some(report) = &access.removal_report {
        list = list.child(
            text(report.clone())
                .role("status")
                .label(report.clone())
                .key("settings-peers-removal-report")
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        );
    }
    if !window.model.settings().serving.enabled
        && let Some(serial) = window.model.live_serial(window.invite_now())
    {
        list = list.child(
            reached(
                Button::new("Cancel invite…")
                    .disabled(!access.ready)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        w.review_invite_removal(serial, removal::END_INVITE_KEY, tx)
                    })
                    .build(kit)
                    .key(removal::END_INVITE_KEY),
            )
            .label("Cancel invite…"),
        );
    }
    for (command, label, help) in [
        (
            SemanticCommandId::PairOpen,
            "Pair with a machine",
            "Use another computer from here",
        ),
        (
            SemanticCommandId::InviteComputer,
            "Invite a computer",
            "Let another computer access this machine",
        ),
        (
            SemanticCommandId::ServeInvitePhone,
            "Invite a phone",
            "Show a QR code for your phone",
        ),
    ] {
        list = list.child(
            reached(
                Button::new(label)
                    .variant(ButtonVariant::Outline)
                    .on_press(move |w: &mut Window, tx: &mut Tx| {
                        w.run_command(command, tx);
                    })
                    .build(kit)
                    .key(format!("access-{}", command.as_str())),
            )
            .label(label),
        );
        if window.model.peers().is_empty() {
            list = list.child(
                text(help)
                    .key(format!("access-{}-help", command.as_str()))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        }
    }
    if machines.is_empty() {
        return list.child(
            text(NONE_PAIRED)
                .key(EMPTY_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .px(8.0)
                .wrap(),
        );
    }
    for machine in machines {
        list = list.child(machine_row(window, machine, stacked, kit));
    }
    list
}

impl Window {
    pub(super) fn open_remote_edit(&mut self, name: &str, tx: &mut Tx) {
        if !self.model.access_reading().ready || self.model.access_reading().editor.busy() {
            return;
        }
        let Some(target) = self.model.remotes().named(name).cloned() else {
            return;
        };
        if self.guard_access_switch(
            super::switch::Destination::Remote {
                name: target.name.clone(),
                fingerprint: target.fingerprint.clone(),
                revision: target.edit_revision,
            },
            tx,
        ) {
            return;
        }
        self.model.remote_editor().open(&target);
        self.settings.remote_icon_query = rune::TextEdit::new("");
        self.settings.remote_name = rune::TextEdit::new(&target.name);
        self.settings.remote_name.focused = true;
        tx.focus_when_shown("remote-edit-name", true);
    }

    pub(super) fn save_remote_edit(&mut self, tx: &mut Tx) {
        if !self.model.access_reading().ready || self.model.access_reading().editor.busy() {
            return;
        }
        self.model
            .remote_editor()
            .set_name(&self.settings.remote_name.text);
        if self.model.save_remote() {
            self.reply(Vec::new());
        } else {
            self.settings.remote_name.focused = true;
            tx.focus_when_shown("remote-edit-name", true);
        }
    }
    pub(super) fn cancel_remote_edit(&mut self, tx: &mut Tx) {
        if let Some(remote) = self
            .model
            .access_reading()
            .editor
            .row(self.model.remotes().listed())
        {
            let key = if self.model.access_reading().editor.busy() {
                part_key(&remote.fingerprint, "manage")
            } else {
                format!("remote-edit-{}-{}-open", remote.fingerprint, remote.name)
            };
            tx.focus_when_shown(key, true);
        }
        self.model.remote_editor().close();
        self.settings.remote_name = rune::TextEdit::new("");
        self.settings.remote_icon_query = rune::TextEdit::new("");
    }
    pub(crate) fn remote_edit_answer(
        &mut self,
        answer: shaman_client_model::remote_edit::Answer,
        tx: &mut Tx,
    ) {
        let editor = &self.model.access_reading().editor;
        if !editor.accepts(answer.0) {
            return;
        }
        if answer.1.is_ok()
            && let Some(edit) = editor.draft()
        {
            tx.focus_when_shown(part_key(&edit.fingerprint, "manage"), true);
        }
        if let Some(error) = self.model.remote_editor().finish(answer) {
            self.model.say(error);
        }
        if self.model.access_reading().editor.error().is_some() {
            self.settings.remote_name.focused = true;
            tx.focus_when_shown("remote-edit-name", true);
        }
    }
}

fn remote_controls(window: &Window, remote: &shaman_protocol::Remote, kit: &Kit) -> El {
    let editor = &window.model.access_reading().editor;
    let key = format!("remote-edit-{}-{}", remote.fingerprint, remote.name);
    let mut controls = col()
        .key(key.clone())
        .role("group")
        .label(format!("Local appearance of {}", remote.name))
        .gap(6.);
    let disabled = editor.busy() || !window.model.access_reading().ready;
    let Some(edit) = editor.for_row(remote, window.model.remotes().listed()) else {
        let name = remote.name.clone();
        return controls.child(reached(
            Button::new("Edit name and icon")
                .disabled(disabled)
                .on_press(move |w: &mut Window, tx: &mut Tx| {
                    w.open_remote_edit(&name, tx);
                })
                .build(kit)
                .key(format!("{key}-open"))
                .label(format!("Edit name and icon for {}", remote.name)),
        ));
    };
    controls = controls.child(
        rune_kit::TextInput::new(&window.settings.remote_name)
            .label("Local name")
            .placeholder("Local name")
            .invalid(editor.error().is_some())
            .width(None)
            .on_edit(|w: &mut Window| &mut w.settings.remote_name)
            .build(kit)
            .key("remote-edit-name"),
    );
    if let Some(message) = editor.error() {
        controls = controls.child(
            text(message.to_owned())
                .key("remote-edit-error")
                .font(kit.ty.small_medium)
                .color(theme::role(kit, StatusRole::Warning))
                .role("alert")
                .label(message.to_owned())
                .wrap(),
        );
    }
    let icon = edit.icon.as_deref().unwrap_or("Default");
    let glyph = shaman_icons::glyph(icon).unwrap_or(shaman_icons::MONITOR);
    controls = controls.child(
        row()
            .key("remote-edit-icon")
            .center_y()
            .gap(6.)
            .role("group")
            .label(format!("Icon: {icon}"))
            .child(crate::icons::glyph(glyph, 18., kit.c.icon_base).key("remote-edit-glyph"))
            .child(
                text(format!("Icon · {icon}"))
                    .key("remote-edit-icon-label")
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base),
            ),
    );
    controls = controls.child(
        rune_kit::TextInput::new(&window.settings.remote_icon_query)
            .label("Search icons")
            .placeholder("Search icons")
            .width(None)
            .on_edit(|w: &mut Window| &mut w.settings.remote_icon_query)
            .build(kit)
            .key("remote-edit-search"),
    );
    let query = window.settings.remote_icon_query.text.trim();
    if !query.is_empty() {
        let matches = shaman_icons::search(query);
        if matches.is_empty() {
            controls = controls.child(
                text("No icons found")
                    .key("remote-edit-empty")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .role("status")
                    .label("No icons found"),
            );
        }
        for entry in matches.into_iter().take(5) {
            let name = entry.name;
            controls = controls.child(
                row()
                    .key(format!("remote-edit-option-{name}"))
                    .center_y()
                    .gap(6.)
                    .role("group")
                    .label(name)
                    .child(
                        crate::icons::glyph(entry.glyph, 18., kit.c.icon_base)
                            .key(format!("remote-edit-glyph-{name}")),
                    )
                    .child(reached(
                        Button::new(name)
                            .disabled(disabled)
                            .on_press(move |w: &mut Window| {
                                w.model.remote_editor().choose_icon(name.into());
                                w.settings.remote_icon_query = rune::TextEdit::new("");
                            })
                            .build(kit)
                            .key(format!("remote-edit-choose-{name}"))
                            .label(format!("Choose {name}")),
                    )),
            );
        }
    } else {
        for (forward, label, key) in [
            (false, "Previous icon", "remote-edit-prev"),
            (true, "Next icon", "remote-edit-next"),
        ] {
            controls = controls.child(reached(
                Button::new(label)
                    .disabled(disabled)
                    .on_press(move |w: &mut Window| w.model.remote_editor().cycle_icon(forward))
                    .build(kit)
                    .key(key),
            ));
        }
    }
    controls
        .child(reached(
            Button::new(if editor.busy() { "Saving…" } else { "Save" })
                .disabled(disabled)
                .on_press(Window::save_remote_edit)
                .build(kit)
                .key("remote-edit-save"),
        ))
        .child(reached(
            Button::new(if editor.busy() { "Close" } else { "Cancel" })
                .on_press(Window::cancel_remote_edit)
                .build(kit)
                .key("remote-edit-cancel"),
        ))
}

fn machine_row(window: &Window, machine: MachineAccess<'_>, stacked: bool, kit: &Kit) -> El {
    let pin = machine.fingerprint;
    let key = |part: &str| part_key(pin, part);
    let open = window.settings.peers.managing.contains(pin);
    let label = machine.label();
    let target = pin.to_owned();
    let manage = reached(
        Button::new(if open {
            "Close"
        } else if stacked {
            "…"
        } else {
            "Manage"
        })
        .control_size(ControlSize::Small)
        .variant(ButtonVariant::Ghost)
        .on_press(move |w: &mut Window, _tx: &mut Tx| {
            w.toggle_machine(&target);
        })
        .build(kit)
        .key(key("manage")),
    )
    .label(if open {
        format!("Close management for {label}")
    } else {
        format!("Manage {label}")
    });
    let title = |part: &str, words: String| {
        text(words)
            .key(key(part))
            .role("heading")
            .level(4)
            .font(kit.ty.ui_medium)
            .color(kit.c.text_base)
            .wrap()
    };
    let direction = |part: &str, heading: &str, reading: String| {
        col()
            .key(key(&format!("{part}-column")))
            .role("group")
            .label(format!("{heading} · {label}"))
            .grow(1.)
            .w(0.)
            .min_w(0.)
            .gap(4.)
            .child(title(&format!("{part}-heading"), heading.to_owned()))
            .child(
                text(reading)
                    .key(key(part))
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .wrap(),
            )
    };
    let mut body = col()
        .key(key("machine"))
        .role("group")
        .label(label.clone())
        .w_full()
        .min_w(0.)
        .gap(8.)
        .px(8.)
        .py(8.)
        .child(
            row()
                .key(key("header"))
                .w_full()
                .center_y()
                .gap(6.)
                .children(machine.remotes.first().map(|remote| {
                    crate::icons::glyph(
                        remote
                            .icon
                            .as_deref()
                            .and_then(shaman_icons::glyph)
                            .unwrap_or(shaman_icons::MONITOR),
                        18.,
                        kit.c.icon_base,
                    )
                    .key(key("machine-icon"))
                }))
                .child(title("machine-name", label.clone()).grow(1.).min_w(0.))
                .child(manage),
        )
        .child(
            row()
                .key(key("directions"))
                .w_full()
                .gap(10.)
                .child(direction("outbound", "Outbound", machine.outbound()))
                .child(direction("inbound", "Inbound", machine.inbound())),
        );
    if open {
        if let Some((_, message)) = window
            .settings
            .peers
            .offer_message
            .as_ref()
            .filter(|(target, _)| target == pin)
        {
            body = body.child(
                text(message.clone())
                    .key(key("offer-message"))
                    .role("alert")
                    .label(message.clone())
                    .font(kit.ty.small)
                    .color(theme::role(kit, StatusRole::Warning))
                    .wrap(),
            );
        }
        let here = &window.local_machine;
        let pending = |part: &str, offer: PendingOffer| {
            let summary = offer.summary();
            let guidance = offer.guidance(OfferRoute::Desktop);
            text(format!("{summary}. {guidance}"))
                .key(key(part))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap()
        };
        let outbound = machine.pending_outbound();
        if !machine.remotes.is_empty() {
            let fingerprint = pin.to_owned();
            body = body.child(
                reached(
                    Button::new("Pair again")
                        .variant(ButtonVariant::Outline)
                        .on_press(move |w: &mut Window, tx: &mut Tx| {
                            w.begin_pairing(
                                Some(fingerprint.clone()),
                                crate::invite::Opener::Control(part_key(
                                    &fingerprint,
                                    "pair-again",
                                )),
                                tx,
                            );
                        })
                        .build(kit)
                        .key(key("pair-again")),
                )
                .label(format!("Pair again with {label}")),
            );
        }
        if !machine.remotes.is_empty() || outbound.is_some() {
            body = body.child(title(
                "from-here",
                format!("Outbound · {here} → {}", machine.name()),
            ));
            if let Some(offer) = outbound {
                body = body.child(pending("pending-outbound", offer));
                if let Some(held) = machine.held_offer() {
                    body = body.child(offers::view(window, held, kit));
                }
            }
            for remote in &machine.remotes {
                body = body.child(remote_controls(window, remote, kit));
                let target = shaman_client_model::access::RemoteTarget::from(*remote);
                body = body
                    .child(super::serving::remote_card(window, remote, kit))
                    .child(
                        reached(
                            Button::new("Remove remote…")
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .disabled(!window.model.access_reading().ready)
                                .on_press(move |w: &mut Window, tx: &mut Tx| {
                                    w.review_removal(
                                        SemanticCommandId::ConnectRemoveRemote,
                                        removal::Target::Remote(target.clone()),
                                        tx,
                                    )
                                })
                                .build(kit)
                                .key(super::serving::remote_part_key(&remote.name, "remove")),
                        )
                        .label(format!("Remove {} as a remote…", remote.name)),
                    );
            }
        }
        let inbound = machine.pending_inbound();
        if machine.peer.is_some() || inbound.is_some() {
            let name = machine
                .peer
                .map_or_else(|| machine.name(), |peer| peer.name.as_str());
            body = body.child(title("to-here", format!("Inbound · {name} → {here}")));
            if let (Some(offer), Some(made)) = (inbound, machine.made_offer()) {
                let detail =
                    shaman_client_model::access::made_detail(made, window.session_clock.now())
                        .join(". ");
                body = body.child(
                    text(format!("{}. {detail}", offer.summary()))
                        .key(key("pending-inbound"))
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .wrap(),
                );
                if !made.withdrawn {
                    body = body.child(offers::withdraw(window, pin, made, kit));
                }
            }
            if let Some(peer) = machine.peer {
                body = body.child(card(window, peer, stacked, kit));
            }
        }
    }
    body
}

/// One Peer: its name and how it stands, what it may do here and since when, and, while its access is edited, the
/// editor beneath.
fn card(window: &Window, peer: &Peer, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let view = &window.settings.peers;
    let said = PeerReading::of(peer, window.session_clock.now());
    let key = |part: &str| part_key(&peer.id, part);
    let editing = view.edits(peer);
    let action = if said.paused {
        "Resume access"
    } else {
        EDIT_ACCESS
    };

    let standing = if said.connected {
        row()
            .gap(5.0)
            .center_y()
            .child(
                el().size(6.0, 6.0)
                    .radius(3.0)
                    .fill(theme::role(kit, StatusRole::Success))
                    .a11y_hidden(),
            )
            .child(
                text(said.seen)
                    .key(key("seen"))
                    .font(kit.ty.small)
                    .color(theme::role(kit, StatusRole::Success)),
            )
    } else {
        row().child(
            text(said.seen)
                .key(key("seen"))
                .font(kit.ty.small)
                .color(c.text_muted),
        )
    };
    let title = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(said.name.to_owned())
                .key(key("name"))
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .child(standing);

    let (edited, detailed, removed) = (peer.id.clone(), peer.id.clone(), peer.id.clone());
    let details_open = view.expanded_details.as_deref() == Some(peer.id.as_str());
    let actions = row()
        .wrap()
        .gap(6.0)
        .center_y()
        .child(
            reached(
                Button::new(if details_open {
                    "Hide details"
                } else {
                    "Connection details"
                })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.connection_action(
                        super::SemanticCommandId::ServeTogglePeerDetails,
                        &detailed,
                        tx,
                    );
                })
                .build(kit)
                .key(key("details")),
            )
            .label(format!("Connection and identity details of {}", peer.name))
            .expanded(details_open),
        )
        .child(
            reached(
                Button::new(action)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(
                        !window.model.access_reading().ready
                            || said.access.is_none()
                            || view.edit.as_ref().is_some_and(PeerEdit::is_saving),
                    )
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        if !window
                            .settings
                            .peers
                            .edit()
                            .is_some_and(|edit| edit.peer_id() == edited)
                        {
                            window.edit_peer(&edited, tx);
                        } else {
                            window.cancel_peer_edit(tx);
                        }
                    })
                    .build(kit)
                    .key(key("edit")),
            )
            .label(format!("{action} of {}", peer.name))
            .expanded(editing.is_some()),
        )
        .child(
            reached(
                Button::new(REMOVE_PEER)
                    .disabled(!window.model.access_reading().ready)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.open_removal_of_peer(&removed, tx);
                    })
                    .build(kit)
                    .key(key("remove")),
            )
            .label(format!("Remove {}…", peer.name)),
        );
    let peer_id_for_map = peer.id.clone();
    let show_on_map_btn = reached(
        Button::new("Show on network map")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.open_network_map_for_peer(&peer_id_for_map, tx);
            })
            .build(kit)
            .key(key("show-on-map")),
    )
    .label(format!("Show {} on network map", peer.name));

    let head = if stacked {
        col()
            .w_full()
            .gap(8.0)
            .child(title)
            .child(actions.child(show_on_map_btn))
    } else {
        row()
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .center_y()
            .child(title)
            .child(actions.child(show_on_map_btn))
    };

    let mut facts = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .wrap()
        .children(
            said.access
                .map(|access| crate::restricted::pill(access, kit).key(key("access"))),
        )
        .children(said.network_read.map(|right| {
            text(right.label())
                .key(key("network-read"))
                .font(kit.ty.small)
                .color(match right {
                    PeerNetworkReadRight::Paused => theme::role(kit, StatusRole::Warning),
                    PeerNetworkReadRight::Allowed | PeerNetworkReadRight::NotAllowed => {
                        c.text_muted
                    }
                })
        }))
        .children((!said.active_paths.is_empty()).then(|| {
            text(said.active_paths.join(" · "))
                .key(key("paths"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Success))
        }))
        .children(said.paired.map(|paired| {
            text(paired)
                .key(key("paired"))
                .font(kit.ty.small)
                .color(c.text_muted)
        }));
    facts = facts.child(fingerprint(window, peer, said.fingerprint, kit));

    let sharing_row = super::sharing::sharing_row(
        window.model.access_reading().ready,
        super::sharing::SharingTarget::Peer,
        &peer.id,
        &peer.name,
        &said.sharing,
        &key,
        kit,
    );

    let mut card = col()
        .key(peer_key(&peer.id))
        .role("group")
        .label(peer.name.clone())
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(head)
        .child(facts)
        .child(sharing_row);

    let sharing_refusal = window
        .settings
        .peers
        .sharing_refusal
        .as_ref()
        .filter(|(id, _)| id == &peer.id)
        .map(|(_, msg)| msg.as_str());
    let review_confirmed = window
        .settings
        .peers
        .sharing_review
        .as_ref()
        .filter(|(id, _)| id == &peer.id)
        .map(|(_, confirmed)| *confirmed);
    card = super::sharing::append_sharing_panels(
        card,
        window,
        super::sharing::SharingTarget::Peer,
        &peer.id,
        &peer.name,
        &said.sharing,
        sharing_refusal,
        review_confirmed,
        &key,
        kit,
    );
    if let Some(behind) = said.behind {
        card = card.child(
            text(behind)
                .key(key("behind"))
                .font(kit.ty.small_medium)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }
    if details_open {
        let copied = window.settings.peers.copied.as_deref() == Some(peer.id.as_str());
        let copy_id = peer.id.clone();
        let serving = &window.settings.serving;
        let history = serving
            .incoming_history()
            .get(&peer.id)
            .map_or(&[][..], Vec::as_slice);
        let summary = shaman_client_model::connectivity::incoming_details(
            &peer.id,
            serving.live_connections(),
            history,
        );
        let id = peer.id.clone();
        let mut panel = col()
            .key(key("details-panel"))
            .role("group")
            .label(format!("Connection details for {}", peer.name))
            .w_full()
            .min_w(0.0)
            .pt(8.0)
            .gap(6.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        col().grow(1.0).min_w(0.0).child(
                            text(peer.fingerprint.clone())
                                .key(key("full-fingerprint"))
                                .font(TextStyle {
                                    size: 11.0,
                                    line_height: 15.0,
                                    ..kit.ty.mono
                                })
                                .color(c.text_muted)
                                .wrap(),
                        ),
                    )
                    .child(
                        reached(
                            Button::new(if copied { COPIED } else { "Copy" })
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Small)
                                .on_press(move |window: &mut Window, tx: &mut Tx| {
                                    window.copy_peer_fingerprint(&copy_id, tx);
                                })
                                .build(kit)
                                .key(key("copy-full")),
                        )
                        .label(format!("Copy full fingerprint of {}", peer.name)),
                    ),
            );
        if let Some(identity) = said.identity {
            if let Some(failed) = identity.failed_attempt {
                if let Some(saved_label) = failed.saved_pairing_label {
                    panel = panel.child(
                        text(saved_label)
                            .key(key("identity-claim"))
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .wrap(),
                    );
                }
                panel = panel.child(
                    text(failed.failed_attempt_message)
                        .key(key("identity-unknown-attempt"))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                );
            } else {
                if let Some(algorithm) = identity.algorithm
                    && !identity.unknown
                {
                    panel = panel.child(
                        text(format!("Algorithm: {algorithm}"))
                            .key(key("identity-algorithm"))
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .wrap(),
                    );
                }
                panel = panel.child(
                    text(identity.storage_claim)
                        .key(key("identity-claim"))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                );
            }
        }
        panel = panel
            .child(
                text(summary)
                    .key(key("connections"))
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                Button::new("Copy redacted history")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.connection_action(
                            super::SemanticCommandId::ServeCopyPeerRedactedHistory,
                            &id,
                            tx,
                        );
                    })
                    .build(kit)
                    .key(key("copy-history")),
            );
        card = card.child(panel);
    }
    card.children(editing.map(|edit| editor(window, edit, stacked, kit)))
}

/// Enough of the fingerprint to tell the Peer by, which a press copies the whole of.
fn fingerprint(window: &Window, peer: &Peer, short: &str, kit: &Kit) -> El {
    let c = &kit.c;
    let copied = window.settings.peers.copied.as_deref() == Some(peer.id.as_str());
    let id = peer.id.clone();
    reached(
        kit.interactive(
            row()
                .gap(5.0)
                .px(5.0)
                .py(2.0)
                .center_y()
                .radius(kit.radius.sm)
                .child(
                    text(short.to_owned())
                        .key(part_key(&peer.id, "fingerprint-text"))
                        .font(TextStyle {
                            size: 11.0,
                            line_height: 15.0,
                            ..kit.ty.mono
                        })
                        .color(c.text_muted),
                )
                .child(if copied {
                    text(COPIED)
                        .key(part_key(&peer.id, "copied"))
                        .font(kit.ty.small)
                        .color(c.text_faint)
                } else {
                    rune::icon(&super::COPY_ICON, 11.0).color(c.icon_faint)
                }),
        )
        .key(part_key(&peer.id, "fingerprint"))
        .role("button")
        .cursor(Cursor::Pointer)
        .label(format!("Copy fingerprint of {}", peer.name))
        .help(format!("Copy {}", peer.fingerprint))
        .preserve_focus_on_press(true)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.copy_peer_fingerprint(&id, tx);
        }),
    )
}

#[derive(Clone, Copy)]
enum GrantChange {
    Choose(GrantChoice),
    Toggle(PeerCapability),
    Ceiling(PostureCeiling),
}
impl GrantChange {
    fn apply(self, draft: &mut GrantDraft) {
        match self {
            Self::Choose(c) => draft.choose(c),
            Self::Toggle(c) => draft.toggle(c),
            Self::Ceiling(c) => draft.set_posture_ceiling(c),
        }
    }
}
pub(super) fn invite_controls(window: &Window, kit: &Kit) -> El {
    let issuance = window.model.issuance();
    grant_controls(&issuance.grant, issuance.pending(), true, true, kit)
}
fn grant_controls(draft: &GrantDraft, saving: bool, stacked: bool, invite: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let change = move |window: &mut Window, change: GrantChange| {
        if invite {
            window.edit_invite_grant(super::SemanticCommandId::ServeInviteGrant, |issuer| {
                issuer.read_explicit |= matches!(
                    change,
                    GrantChange::Choose(_) | GrantChange::Toggle(PeerCapability::NetworkRead)
                );
                change.apply(&mut issuer.grant)
            });
        } else {
            window.change_peer_grant(|draft| change.apply(draft));
        }
    };
    let chosen = draft.choice();
    let presets = choices(
        if invite {
            "invite-presets-control"
        } else {
            PRESETS_KEY
        },
        (PRESET, saving),
        &GrantChoice::ALL.map(GrantChoice::words),
        GrantChoice::ALL
            .iter()
            .position(|choice| Some(*choice) == chosen),
        CUSTOM_GRANT_ABOUT,
        move |window, index| change(window, GrantChange::Choose(GrantChoice::ALL[index])),
        kit,
    );
    let mut allowed = col()
        .key(if invite {
            "invite-capabilities"
        } else {
            "settings-peer-capabilities"
        })
        .role("group")
        .label(ALLOWED)
        .w_full()
        .gap(6.0);
    for capability in PeerCapability::ALL {
        let words = capability_words(capability);
        let can_toggle = draft.can_toggle(capability);
        let about = if capability == PeerCapability::NetworkRead && !can_toggle {
            PAUSED_NETWORK_READ_NOTE
        } else {
            words.about
        };
        allowed = allowed.child(
            Checkbox::new(draft.allows(capability))
                .label(words.label)
                .hide_label()
                .disabled(saving || !can_toggle)
                .on_toggle(move |window: &mut Window| {
                    change(window, GrantChange::Toggle(capability));
                })
                .build(kit)
                .key(if invite {
                    format!("invite-allow-{}", capability.wire_name())
                } else {
                    capability_key(capability)
                })
                .description(about)
                .child(
                    col()
                        .shrink()
                        .min_w(0.0)
                        .a11y_hidden()
                        .child(text(words.label).font(kit.ty.ui).color(c.text_base))
                        .child(text(about).font(kit.ty.small).color(c.text_faint).wrap()),
                )
                .gap(8.0)
                .tab_index(MAIN_TAB_INDEX)
                .on_key(|_: &mut Window, _, _| false),
        );
    }
    let ceilings = choices(
        if invite {
            "invite-ceilings"
        } else {
            CEILINGS_KEY
        },
        (POSTURE_LIMIT, saving),
        &PostureCeiling::ALL.map(ceiling_words),
        PostureCeiling::ALL
            .iter()
            .position(|ceiling| *ceiling == draft.posture_ceiling()),
        ceiling_words(PostureCeiling::Unknown).about,
        move |window, index| change(window, GrantChange::Ceiling(PostureCeiling::ALL[index])),
        kit,
    );

    let labelled = |label: &'static str, body: El| {
        let label = text(label)
            .font(kit.ty.small_medium)
            .color(c.text_muted)
            .a11y_hidden();
        if stacked {
            col().w_full().gap(6.0).child(label).child(body)
        } else {
            row()
                .w_full()
                .gap(12.0)
                .child(row().w(132.0).pt(5.0).child(label))
                .child(col().grow(1.0).min_w(0.0).child(body))
        }
    };
    col()
        .key(if invite {
            "invite-grant-editor"
        } else {
            "settings-peer-editor"
        })
        .role("group")
        .label(EDIT_ACCESS)
        .w_full()
        .min_w(0.0)
        .pt(12.0)
        .gap(14.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(labelled(PRESET, presets))
        .child(labelled(ALLOWED, allowed))
        .child(labelled(POSTURE_LIMIT, ceilings))
}
/// The editor of what a Peer may do: a choice of the whole, each Capability on its own, how far its work may run by
/// itself, what saving does at once, and "Save" beside "Cancel".
fn editor(window: &Window, edit: &PeerEdit, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let draft = edit.draft();
    let saving = edit.is_saving();

    let mut panel = grant_controls(draft, saving, stacked, false, kit);
    if let Some(review) = draft.network_read_review() {
        let disclosable = shaman_client_model::network_sharing::locally_disclosable_relationships(
            window.model.peers(),
            window.model.remotes().listed(),
        );
        let disclosable_summary =
            shaman_client_model::network_sharing::format_disclosable_relationships_summary(
                &disclosable,
            );
        let eligible_summary =
            eligible_relationships_summary(window.model.peers(), window.model.remotes().listed());
        panel = panel.child(
            col()
                .key(NETWORK_REVIEW_KEY)
                .role("region")
                .label(review.heading)
                .w_full()
                .min_w(0.0)
                .padding(10.0)
                .gap(6.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text(review.heading)
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(disclosable_summary)
                        .key("settings-peer-network-review-relationships")
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(review.explanation)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                )
                .child(
                    text(eligible_summary)
                        .key(NETWORK_REVIEW_ELIGIBLE_KEY)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(review.disclosure_note)
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .wrap(),
                )
                .child(
                    Checkbox::new(edit.network_read_reviewed())
                        .label(review.confirm_label)
                        .disabled(saving)
                        .on_toggle(Window::toggle_peer_network_read_review)
                        .build(kit)
                        .key(NETWORK_REVIEW_CONFIRM_KEY)
                        .tab_index(MAIN_TAB_INDEX)
                        .on_key(|_: &mut Window, _, _| false),
                ),
        );
    }
    let review = edit.review();
    if !review.is_empty() {
        panel = panel.child(
            text(review)
                .key(CHANGES_KEY)
                .color(c.text_muted)
                .role("status")
                .font(kit.ty.small)
                .wrap(),
        );
    }
    if let Some(warning) = draft.warning() {
        panel = panel.child(
            text(warning)
                .key(WARNING_KEY)
                .role("status")
                .live_region(rune::LiveRegion::Polite)
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }
    if let Some(refusal) = edit.refusal() {
        panel = panel.child(
            text(refusal.to_owned())
                .key(REFUSAL_KEY)
                .role("status")
                .live_region(rune::LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    let save = if saving {
        crate::controls::busy_button("Saving…", ControlSize::Small, kit).key(SAVE_KEY)
    } else {
        reached(
            Button::new(if edit.confirming() {
                "Confirm changes"
            } else if edit.needs_review() {
                "Review changes"
            } else {
                SAVE
            })
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .disabled(!window.model.access_reading().ready || !edit.can_save())
            .on_press(|window: &mut Window, tx: &mut Tx| {
                window.save_peer_edit();
                if window
                    .settings
                    .peers
                    .edit()
                    .is_some_and(PeerEdit::confirming)
                {
                    tx.focus(CANCEL_KEY, true);
                    tx.scroll_into_view_in(super::SETTINGS_LIST_KEY, CANCEL_KEY);
                }
            })
            .build(kit)
            .key(SAVE_KEY),
        )
    };
    panel.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(el().grow(1.0))
            .child(reached(
                Button::new(CANCEL)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(saving)
                    .on_press(|window: &mut Window, tx: &mut Tx| {
                        window.cancel_peer_edit(tx);
                    })
                    .build(kit)
                    .key(CANCEL_KEY),
            ))
            .child(save),
    )
}

/// One choice among `words`, the one at `selected` made, and under it what that one means, or `unselected` where it is
/// none of them.
fn choices(
    key: &'static str,
    (label, saving): (&'static str, bool),
    words: &[ChoiceWords],
    selected: Option<usize>,
    unselected: &'static str,
    pick: impl Fn(&mut Window, usize) + Clone + 'static,
    kit: &Kit,
) -> El {
    let labels = words.iter().map(|words| words.label).collect::<Vec<_>>();
    let mut control = SegmentedControl::new(&labels, selected)
        .label(label)
        .fit()
        .on_pick(move |window: &mut Window, index, _| pick(window, index));
    for (index, words) in words.iter().enumerate() {
        control = control.description(index, words.about);
        if saving {
            control = control.segment_state(index, rune_kit::State::Disabled);
        }
    }
    col()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(row().child(control.build(kit).key(key)))
        .child(
            text(selected.map_or(unselected, |index| words[index].about))
                .key(format!("{key}-about"))
                .font(kit.ty.small)
                .color(kit.c.text_faint)
                .wrap(),
        )
}
