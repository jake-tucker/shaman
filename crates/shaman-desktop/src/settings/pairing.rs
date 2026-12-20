//! Reviewed pairing and reverse pair-back offer controls inside Settings ->
//! Orchestration (#1274, #1292):
//!
//! 1. **Invite creation review**: starts fresh ordinary invites with `Operate`
//!    (`network:read` on) and `Share connection details` on, rendering the
//!    inline disclosure and local preview of currently eligible shared
//!    relationships on the granting device only (private relationships
//!    excluded).
//! 2. **Prepare-before-commit redemption**: keeps offline preview, runs
//!    authenticated `POST /v1/pairing/invites/prepare` before commit, displays
//!    actual proposed `network:read` and both sharing choices (plus optional
//!    independent reverse pair-back choices), and cancels without spending the
//!    invite or changing existing permissions.
//! 3. **Reverse pair-back offer review**: shows each held offer's proposed
//!    reverse `network:read`, the peer's sharing choice, any legacy-offer note
//!    naming the side to update, and this machine's independent sharing toggle
//!    before accepting or declining.

use std::collections::HashMap;

use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit};
use shaman_client_model::paired_peers::{
    InviteCreationSharingReview, PairBackOfferReview, PairingPreparationReview,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{
    AnswerOfferRequest, HeldOffer, InvitePreview, InviteText, IssueInviteRequest, IssuedInvite,
    PeerGrantPreset, PrepareInviteRequest, PreparedInvite, RedeemInviteRequest, Way,
};
use uuid::Uuid;

use super::MAIN_TAB_INDEX;
use crate::run::Ask;
use crate::run::own::{OwnRequest, PairingAnswer, PairingRequest};
use crate::theme;
use crate::window::Window;

pub(crate) const SECTION_KEY: &str = "settings-pairing";
pub(crate) const INVITE_REVIEW_KEY: &str = "settings-pairing-invite-review";
pub(crate) const INVITE_DISCLOSURE_KEY: &str = "settings-pairing-invite-disclosure";
pub(crate) const INVITE_ELIGIBLE_KEY: &str = "settings-pairing-invite-eligible";
pub(crate) const INVITE_READ_TOGGLE_KEY: &str = "settings-pairing-invite-read-toggle";
pub(crate) const INVITE_SHARE_TOGGLE_KEY: &str = "settings-pairing-invite-share-toggle";
pub(crate) const INVITE_CREATE_KEY: &str = "settings-pairing-invite-create";
pub(crate) const INVITE_ISSUED_KEY: &str = "settings-pairing-invite-issued";

pub(crate) const PREPARE_REVIEW_KEY: &str = "settings-pairing-prepare-review";
pub(crate) const PREPARE_READ_KEY: &str = "settings-pairing-prepare-read";
pub(crate) const PREPARE_OTHER_SHARE_KEY: &str = "settings-pairing-prepare-other-share";
pub(crate) const PREPARE_LOCAL_SHARE_KEY: &str = "settings-pairing-prepare-local-share";
pub(crate) const PREPARE_RETAINED_KEY: &str = "settings-pairing-prepare-retained";
pub(crate) const PREPARE_CANCEL_NOTE_KEY: &str = "settings-pairing-prepare-cancel-note";
pub(crate) const PREPARE_PAIR_BACK_KEY: &str = "settings-pairing-prepare-pair-back";
pub(crate) const PREPARE_PB_READ_KEY: &str = "settings-pairing-prepare-pb-read";
pub(crate) const PREPARE_PB_SHARE_KEY: &str = "settings-pairing-prepare-pb-share";
pub(crate) const PREPARE_COMMIT_KEY: &str = "settings-pairing-prepare-commit";
pub(crate) const PREPARE_CANCEL_KEY: &str = "settings-pairing-prepare-cancel";

pub(crate) const OFFERS_SECTION_KEY: &str = "settings-pairing-offers";

pub(crate) fn offer_key(id: Uuid, part: &str) -> String {
    format!("settings-pairing-offer-{id}-{part}")
}

/// Active invite-creation review draft on the granting machine.
#[derive(Clone, Debug)]
pub(crate) struct InviteCreationDraft {
    pub(crate) ways: Vec<Way>,
    pub(crate) grant_network_read: bool,
    pub(crate) share_connection_details: bool,
    pub(crate) network_read_explicit: bool,
    pub(crate) network_sharing_explicit: bool,
    pub(crate) issuing_request: Option<u64>,
    pub(crate) issued: Option<IssuedInvite>,
    pub(crate) error: Option<String>,
}

impl InviteCreationDraft {
    pub(crate) fn new(ways: Vec<Way>) -> Self {
        Self {
            ways,
            grant_network_read: true,
            share_connection_details: true,
            network_read_explicit: false,
            network_sharing_explicit: false,
            issuing_request: None,
            issued: None,
            error: None,
        }
    }
}

/// Active invite-redemption review draft on the redeeming machine.
#[derive(Clone, Debug)]
pub(crate) struct RedemptionReviewDraft {
    pub(crate) invite: InviteText,
    pub(crate) offline_preview: Option<InvitePreview>,
    pub(crate) prepared: Option<PreparedInvite>,
    pub(crate) remote_name: String,
    pub(crate) local_share: bool,
    pub(crate) pair_back: bool,
    pub(crate) pair_back_network_read: bool,
    pub(crate) pair_back_network_sharing: bool,
    pub(crate) in_flight_request: Option<u64>,
    pub(crate) error: Option<String>,
}

/// State held on `SettingsView` for reviewed pairing and pair-back offers.
#[derive(Clone, Debug, Default)]
pub(crate) struct PairingView {
    pub(crate) invite_draft: Option<InviteCreationDraft>,
    pub(crate) redemption_draft: Option<RedemptionReviewDraft>,
    pub(crate) held_offers: Vec<HeldOffer>,
    pub(crate) offer_local_shares: HashMap<Uuid, bool>,
    pub(crate) offer_errors: HashMap<Uuid, String>,
    pub(crate) last_redeemed_remote: Option<String>,
    next_request_id: u64,
}

impl PairingView {
    pub(super) fn clear(&mut self) {
        self.invite_draft = None;
        self.redemption_draft = None;
        self.offer_errors.clear();
        self.last_redeemed_remote = None;
    }

    fn take_request_id(&mut self) -> u64 {
        self.next_request_id += 1;
        self.next_request_id
    }

    pub(crate) fn set_held_offers(&mut self, offers: Vec<HeldOffer>) {
        self.offer_local_shares
            .retain(|id, _| offers.iter().any(|offer| offer.id == *id));
        for offer in &offers {
            self.offer_local_shares.entry(offer.id).or_insert_with(|| {
                let review = PairBackOfferReview::of(offer);
                offer
                    .answer
                    .as_ref()
                    .and_then(|answer| answer.network_sharing)
                    .unwrap_or(review.initial_local_share)
            });
        }
        self.held_offers = offers;
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_invite_review(&mut self, ways: Vec<Way>) {
        self.invite_draft = Some(InviteCreationDraft::new(ways));
        self.redemption_draft = None;
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_prepare_review(
        &mut self,
        invite: InviteText,
        preview: InvitePreview,
        prepared: PreparedInvite,
    ) {
        let remote_name = if prepared.hostname.is_empty() {
            preview.hostname.clone()
        } else {
            prepared.hostname.clone()
        };
        let local_share = prepared.initial_local_share;
        self.invite_draft = None;
        self.redemption_draft = Some(RedemptionReviewDraft {
            invite,
            offline_preview: Some(preview),
            prepared: Some(prepared),
            remote_name,
            local_share,
            pair_back: false,
            pair_back_network_read: true,
            pair_back_network_sharing: true,
            in_flight_request: None,
            error: None,
        });
    }

    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_held_offers(&mut self, offers: Vec<HeldOffer>) {
        self.invite_draft = None;
        self.redemption_draft = None;
        self.set_held_offers(offers);
    }
}

impl Window {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn open_pairing_invite_review(&mut self, ways: Vec<Way>) {
        self.settings.pairing.invite_draft = Some(InviteCreationDraft::new(ways));
    }

    pub(crate) fn toggle_pairing_invite_network_read(&mut self) {
        if let Some(draft) = self.settings.pairing.invite_draft.as_mut() {
            draft.grant_network_read = !draft.grant_network_read;
            draft.network_read_explicit = true;
        }
    }

    pub(crate) fn toggle_pairing_invite_share(&mut self) {
        if let Some(draft) = self.settings.pairing.invite_draft.as_mut() {
            draft.share_connection_details = !draft.share_connection_details;
            draft.network_sharing_explicit = true;
        }
    }

    pub(crate) fn submit_pairing_invite_review(&mut self) {
        let Some(draft) = self.settings.pairing.invite_draft.clone() else {
            return;
        };
        let grant = if draft.grant_network_read {
            PeerGrantPreset::Operate.grant()
        } else {
            PeerGrantPreset::Operate.unreviewed_grant()
        };
        let request_id = self.settings.pairing.take_request_id();
        if let Some(d) = self.settings.pairing.invite_draft.as_mut() {
            d.issuing_request = Some(request_id);
            d.error = None;
        }
        let request = IssueInviteRequest::offering(draft.ways)
            .granting(grant)
            .with_reviewed_sharing(
                draft.share_connection_details,
                draft.network_sharing_explicit,
                draft.network_read_explicit,
            );
        self.reply(vec![Ask::Own(OwnRequest::Pairing(
            PairingRequest::IssueInvite {
                request_id,
                request,
            },
        ))]);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn begin_pairing_prepare(&mut self, invite: InviteText, preview: InvitePreview) {
        let request_id = self.settings.pairing.take_request_id();
        let ways = preview.ways.clone();
        let remote_name = preview.hostname.clone();
        self.settings.pairing.redemption_draft = Some(RedemptionReviewDraft {
            invite: invite.clone(),
            offline_preview: Some(preview),
            prepared: None,
            remote_name,
            local_share: false,
            pair_back: false,
            pair_back_network_read: true,
            pair_back_network_sharing: true,
            in_flight_request: Some(request_id),
            error: None,
        });
        self.reply(vec![Ask::Own(OwnRequest::Pairing(
            PairingRequest::PrepareInvite {
                request_id,
                request: PrepareInviteRequest { invite, ways },
            },
        ))]);
    }

    pub(crate) fn toggle_pairing_prepare_local_share(&mut self) {
        if let Some(draft) = self.settings.pairing.redemption_draft.as_mut()
            && draft
                .prepared
                .as_ref()
                .is_some_and(|p| p.supports_network_sharing_review)
        {
            draft.local_share = !draft.local_share;
        }
    }

    pub(crate) fn toggle_pairing_prepare_pair_back(&mut self) {
        if let Some(draft) = self.settings.pairing.redemption_draft.as_mut() {
            draft.pair_back = !draft.pair_back;
        }
    }

    pub(crate) fn toggle_pairing_prepare_pb_read(&mut self) {
        if let Some(draft) = self.settings.pairing.redemption_draft.as_mut()
            && draft.pair_back
        {
            draft.pair_back_network_read = !draft.pair_back_network_read;
        }
    }

    pub(crate) fn toggle_pairing_prepare_pb_share(&mut self) {
        if let Some(draft) = self.settings.pairing.redemption_draft.as_mut()
            && draft.pair_back
        {
            draft.pair_back_network_sharing = !draft.pair_back_network_sharing;
        }
    }

    pub(crate) fn cancel_pairing_prepare(&mut self) {
        self.settings.pairing.redemption_draft = None;
    }

    pub(crate) fn commit_pairing_prepare(&mut self) {
        let Some(draft) = self.settings.pairing.redemption_draft.clone() else {
            return;
        };
        let Some(prepared) = draft.prepared.clone() else {
            return;
        };
        let request_id = self.settings.pairing.take_request_id();
        if let Some(d) = self.settings.pairing.redemption_draft.as_mut() {
            d.in_flight_request = Some(request_id);
            d.error = None;
        }
        let pb_reviewed = draft.pair_back && prepared.supports_network_sharing_review;
        let pb_grant = pb_reviewed.then(|| {
            if draft.pair_back_network_read {
                PeerGrantPreset::Operate.grant().into()
            } else {
                PeerGrantPreset::Operate.unreviewed_grant().into()
            }
        });
        let ways = draft
            .offline_preview
            .as_ref()
            .map(|p| p.ways.clone())
            .unwrap_or_default();
        let request = RedeemInviteRequest {
            invite: draft.invite,
            name: Some(draft.remote_name),
            ways,
            pair_back: draft.pair_back,
            network_sharing: Some(draft.local_share),
            acked_serving_share: prepared.serving_share,
            pair_back_grant: pb_grant,
            pair_back_network_sharing: pb_reviewed.then_some(draft.pair_back_network_sharing),
            pair_back_reviewed: pb_reviewed,
        };
        self.reply(vec![Ask::Own(OwnRequest::Pairing(
            PairingRequest::RedeemInvite {
                request_id,
                request,
            },
        ))]);
    }

    pub(crate) fn toggle_pairing_offer_share(&mut self, id: Uuid) {
        let supported = self
            .settings
            .pairing
            .held_offers
            .iter()
            .find(|offer| offer.id == id)
            .is_some_and(|offer| offer.supports_network_sharing_review);
        if !supported {
            return;
        }
        let entry = self
            .settings
            .pairing
            .offer_local_shares
            .entry(id)
            .or_insert(true);
        *entry = !*entry;
    }

    pub(crate) fn accept_pairing_offer(&mut self, id: Uuid) {
        let Some(offer) = self
            .settings
            .pairing
            .held_offers
            .iter()
            .find(|offer| offer.id == id)
            .cloned()
        else {
            return;
        };
        let network_sharing = offer.supports_network_sharing_review.then(|| {
            self.settings
                .pairing
                .offer_local_shares
                .get(&id)
                .copied()
                .unwrap_or(true)
        });
        let request_id = self.settings.pairing.take_request_id();
        self.settings.pairing.offer_errors.remove(&id);
        self.reply(vec![Ask::Own(OwnRequest::Pairing(
            PairingRequest::AnswerOffer {
                request_id,
                id,
                answer: AnswerOfferRequest::Accept {
                    name: offer.offered_name,
                    network_sharing,
                },
            },
        ))]);
    }

    pub(crate) fn decline_pairing_offer(&mut self, id: Uuid) {
        let request_id = self.settings.pairing.take_request_id();
        self.settings.pairing.offer_errors.remove(&id);
        self.reply(vec![Ask::Own(OwnRequest::Pairing(
            PairingRequest::AnswerOffer {
                request_id,
                id,
                answer: AnswerOfferRequest::Decline,
            },
        ))]);
    }

    pub(crate) fn handle_pairing_answer(&mut self, answer: PairingAnswer) {
        match answer {
            PairingAnswer::InviteIssued { request_id, result } => {
                if let Some(draft) = self.settings.pairing.invite_draft.as_mut()
                    && draft.issuing_request == Some(request_id)
                {
                    draft.issuing_request = None;
                    match result {
                        Ok(issued) => draft.issued = Some(issued),
                        Err(err) => draft.error = Some(err.message),
                    }
                }
            }
            PairingAnswer::InvitePrepared { request_id, result } => {
                if let Some(draft) = self.settings.pairing.redemption_draft.as_mut()
                    && draft.in_flight_request == Some(request_id)
                {
                    draft.in_flight_request = None;
                    match result {
                        Ok(prepared) => {
                            draft.local_share = prepared.initial_local_share;
                            if !prepared.hostname.is_empty() {
                                draft.remote_name = prepared.hostname.clone();
                            }
                            draft.prepared = Some(prepared);
                        }
                        Err(err) => draft.error = Some(err.message),
                    }
                }
            }
            PairingAnswer::InviteRedeemed { request_id, result } => {
                if let Some(draft) = self.settings.pairing.redemption_draft.as_mut()
                    && draft.in_flight_request == Some(request_id)
                {
                    draft.in_flight_request = None;
                    match result {
                        Ok(remote) => {
                            self.settings.pairing.last_redeemed_remote = Some(remote.name);
                            self.settings.pairing.redemption_draft = None;
                        }
                        Err(err) => draft.error = Some(err.message),
                    }
                }
            }
            PairingAnswer::OfferAnswered { id, result, .. } => match result {
                Ok(()) => {
                    self.settings
                        .pairing
                        .held_offers
                        .retain(|offer| offer.id != id);
                    self.settings.pairing.offer_local_shares.remove(&id);
                    self.settings.pairing.offer_errors.remove(&id);
                }
                Err(err) => {
                    self.settings.pairing.offer_errors.insert(id, err.message);
                }
            },
        }
    }
}

fn reached(button: El) -> El {
    button
        .tab_index(MAIN_TAB_INDEX)
        .press_on_return()
        .on_key(|_: &mut Window, _, _| false)
}

/// Renders any active desktop pairing review panels (invite creation review,
/// post-preparation confirmation review, and held reverse pair-back offers)
/// inside Settings -> Orchestration.
pub(super) fn section(window: &Window, _stacked: bool, kit: &Kit) -> Option<El> {
    let pairing = &window.settings.pairing;
    if pairing.invite_draft.is_none()
        && pairing.redemption_draft.is_none()
        && pairing.held_offers.is_empty()
    {
        return None;
    }
    let c = &kit.c;
    let mut root = col()
        .key(SECTION_KEY)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pt(4.0)
        .pb(20.0)
        .gap(12.0);

    if let Some(draft) = &pairing.invite_draft {
        let review = InviteCreationSharingReview::of(
            draft.grant_network_read,
            window.model.peers(),
            window.model.remotes().listed(),
        );
        let mut card = col()
            .key(INVITE_REVIEW_KEY)
            .role("region")
            .label("Review invite network sharing")
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(6.0)
            .radius(kit.radius.md)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(
                text("Review invite network sharing")
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(
                text(review.disclosure)
                    .key(INVITE_DISCLOSURE_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        if let Some(eligible) = &review.eligible_relationships_summary {
            card = card.child(
                text(eligible.clone())
                    .key(INVITE_ELIGIBLE_KEY)
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap(),
            );
        }
        card = card
            .child(
                Checkbox::new(draft.grant_network_read)
                    .label("Read network observations")
                    .on_toggle(Window::toggle_pairing_invite_network_read)
                    .build(kit)
                    .key(INVITE_READ_TOGGLE_KEY),
            )
            .child(
                Checkbox::new(draft.share_connection_details)
                    .label(review.share_toggle_label)
                    .on_toggle(Window::toggle_pairing_invite_share)
                    .build(kit)
                    .key(INVITE_SHARE_TOGGLE_KEY),
            );
        if let Some(err) = &draft.error {
            card = card.child(
                text(err.clone())
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }
        if let Some(issued) = &draft.issued {
            card = card.child(
                text(format!("Invite issued (serial {})", issued.serial))
                    .key(INVITE_ISSUED_KEY)
                    .font(kit.ty.small)
                    .color(theme::role(kit, StatusRole::Success))
                    .wrap(),
            );
        }
        card = card.child(
            row().gap(8.0).child(reached(
                Button::new("Create invite")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(draft.issuing_request.is_some())
                    .on_press(|window: &mut Window, _tx: &mut Tx| {
                        window.submit_pairing_invite_review();
                    })
                    .build(kit)
                    .key(INVITE_CREATE_KEY),
            )),
        );
        root = root.child(card);
    }

    if let Some(draft) = &pairing.redemption_draft
        && let Some(prepared) = &draft.prepared
    {
        let review = PairingPreparationReview::of(prepared, &draft.remote_name);
        let mut card = col()
            .key(PREPARE_REVIEW_KEY)
            .role("region")
            .label("Review pairing before confirming")
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(6.0)
            .radius(kit.radius.md)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(
                text(format!("Confirm pairing with {}", draft.remote_name))
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(
                text(review.proposed_read_access)
                    .key(PREPARE_READ_KEY)
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                text(review.other_sharing_line)
                    .key(PREPARE_OTHER_SHARE_KEY)
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                Checkbox::new(draft.local_share)
                    .label(review.local_sharing_label)
                    .disabled(!review.supports_review)
                    .on_toggle(Window::toggle_pairing_prepare_local_share)
                    .build(kit)
                    .key(PREPARE_LOCAL_SHARE_KEY),
            );
        if let Some(retained) = &review.retained_note {
            card = card.child(
                text(retained.clone())
                    .key(PREPARE_RETAINED_KEY)
                    .font(kit.ty.small)
                    .color(theme::role(kit, StatusRole::Warning))
                    .wrap(),
            );
        }
        card = card
            .child(
                text(review.disclosure)
                    .w_full()
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            )
            .child(
                Checkbox::new(draft.pair_back)
                    .label("Offer to pair back")
                    .on_toggle(Window::toggle_pairing_prepare_pair_back)
                    .build(kit)
                    .key(PREPARE_PAIR_BACK_KEY),
            );
        if draft.pair_back && review.supports_review {
            card = card.child(
                row()
                    .gap(12.0)
                    .child(
                        Checkbox::new(draft.pair_back_network_read)
                            .label("Allow reverse network read")
                            .on_toggle(Window::toggle_pairing_prepare_pb_read)
                            .build(kit)
                            .key(PREPARE_PB_READ_KEY),
                    )
                    .child(
                        Checkbox::new(draft.pair_back_network_sharing)
                            .label("Share reverse connection details")
                            .on_toggle(Window::toggle_pairing_prepare_pb_share)
                            .build(kit)
                            .key(PREPARE_PB_SHARE_KEY),
                    ),
            );
        }
        card = card.child(
            text(review.cancellation_note)
                .key(PREPARE_CANCEL_NOTE_KEY)
                .w_full()
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
        if let Some(err) = &draft.error {
            card = card.child(
                text(err.clone())
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }
        card = card.child(
            row()
                .gap(8.0)
                .child(reached(
                    Button::new("Confirm pairing")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(draft.in_flight_request.is_some())
                        .on_press(|window: &mut Window, _tx: &mut Tx| {
                            window.commit_pairing_prepare();
                        })
                        .build(kit)
                        .key(PREPARE_COMMIT_KEY),
                ))
                .child(reached(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|window: &mut Window, _tx: &mut Tx| {
                            window.cancel_pairing_prepare();
                        })
                        .build(kit)
                        .key(PREPARE_CANCEL_KEY),
                )),
        );
        root = root.child(card);
    }

    if !pairing.held_offers.is_empty() {
        let mut offers_col = col()
            .key(OFFERS_SECTION_KEY)
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(
                text("Pending pair-back offers")
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            );
        for offer in &pairing.held_offers {
            let review = PairBackOfferReview::of(offer);
            let id = offer.id;
            let local_share = pairing
                .offer_local_shares
                .get(&id)
                .copied()
                .unwrap_or(review.initial_local_share);
            let mut card = col()
                .key(offer_key(id, "card"))
                .role("region")
                .label(format!("Pair-back offer from {}", offer.peer))
                .w_full()
                .min_w(0.0)
                .padding(12.0)
                .gap(6.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text(format!("{} offers to pair back", offer.peer))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(review.proposed_read_access)
                        .key(offer_key(id, "read"))
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text(review.other_sharing_line)
                        .key(offer_key(id, "other-share"))
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                );
            if let Some(legacy_note) = &review.legacy_note {
                card = card.child(
                    text(legacy_note.clone())
                        .key(offer_key(id, "legacy"))
                        .font(kit.ty.small)
                        .color(theme::role(kit, StatusRole::Warning))
                        .wrap(),
                );
            } else {
                card = card.child(
                    Checkbox::new(local_share)
                        .label(review.local_sharing_label)
                        .on_toggle(move |window: &mut Window| {
                            window.toggle_pairing_offer_share(id);
                        })
                        .build(kit)
                        .key(offer_key(id, "share-toggle")),
                );
            }
            if let Some(err) = pairing.offer_errors.get(&id) {
                card = card.child(
                    text(err.clone())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                );
            }
            card = card.child(
                row()
                    .gap(8.0)
                    .child(reached(
                        Button::new("Accept")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Small)
                            .on_press(move |window: &mut Window, _tx: &mut Tx| {
                                window.accept_pairing_offer(id);
                            })
                            .build(kit)
                            .key(offer_key(id, "accept")),
                    ))
                    .child(reached(
                        Button::new("Decline")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(move |window: &mut Window, _tx: &mut Tx| {
                                window.decline_pairing_offer(id);
                            })
                            .build(kit)
                            .key(offer_key(id, "decline")),
                    )),
            );
            offers_col = offers_col.child(card);
        }
        root = root.child(offers_col);
    }

    Some(root)
}
