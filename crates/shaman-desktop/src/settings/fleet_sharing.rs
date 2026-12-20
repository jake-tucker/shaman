//! "Network sharing", beneath the Remote access settings group: fleet-wide
//! individual and bulk review of incoming and outgoing directed pairings on
//! this machine (Spec #1276 Phase 3, #1274, #1293).
//!
//! All eligibility filtering, bulk expansion previews (naming only locally
//! disclosable relationships and locally known authorised readers — never
//! fetching another machine's reader list), immediate withdrawal plans, and
//! user-facing prose live in [`shaman_client_model::network_sharing`].

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rune::{El, LiveRegion, TextStyle, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit};
use shaman_client_model::network_sharing::{
    CLEAR_SELECTION_LABEL, FLEET_SHARING_EMPTY, FLEET_SHARING_HEADING, FLEET_SHARING_SUBTITLE,
    FleetBulkAction, FleetBulkPlan, FleetBulkReview, FleetBulkTarget, FleetNetworkRead,
    FleetPairingEntry, FleetPairingKey, FleetSelection, GRANT_READ_ACTION_LABEL,
    INCOMING_GROUP_LABEL, OUTGOING_GROUP_LABEL, PAUSED_BADGE_LABEL, PairingDirection,
    READ_ACCESS_REMOTE_ONLY_NOTE, REVOKE_READ_ACTION_LABEL, SELECT_ALL_LABEL,
    fleet_pairing_entries, format_batch_refusals, network_read_only_update_request,
    plan_bulk_action, selection_summary,
};
use shaman_client_model::paired_peers::{PAUSED_NETWORK_READ_NOTE, PeerNetworkReadRight};
use shaman_client_model::status::StatusRole;

use super::MAIN_TAB_INDEX;
use crate::run::Ask;
use crate::run::own::{OwnRequest, PeersRequest};
use crate::theme;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// Element keys for the Network sharing fleet-review section.
pub(crate) const SECTION_KEY: &str = "settings-network-sharing";
pub(crate) const HEADING_KEY: &str = "settings-network-sharing-heading";
pub(crate) const SUBTITLE_KEY: &str = "settings-network-sharing-subtitle";
pub(crate) const EMPTY_KEY: &str = "settings-network-sharing-empty";
pub(crate) const TOOLBAR_KEY: &str = "settings-network-sharing-toolbar";
pub(crate) const SELECTION_COUNT_KEY: &str = "settings-network-sharing-selection-count";
pub(crate) const SELECT_ALL_KEY: &str = "settings-network-sharing-select-all";
pub(crate) const CLEAR_SELECTION_KEY: &str = "settings-network-sharing-clear-selection";
pub(crate) const BULK_GRANT_READ_KEY: &str = "settings-network-sharing-bulk-grant-read";
pub(crate) const BULK_REVOKE_READ_KEY: &str = "settings-network-sharing-bulk-revoke-read";
pub(crate) const BULK_ENABLE_SHARING_KEY: &str = "settings-network-sharing-bulk-enable-sharing";
pub(crate) const BULK_WITHDRAW_SHARING_KEY: &str = "settings-network-sharing-bulk-withdraw-sharing";
pub(crate) const BULK_REVIEW_KEY: &str = "settings-network-sharing-bulk-review";
pub(crate) const BULK_REVIEW_CHANGES_KEY: &str = "settings-network-sharing-bulk-review-changes";
pub(crate) const BULK_REVIEW_SKIPPED_KEY: &str = "settings-network-sharing-bulk-review-skipped";
pub(crate) const BULK_REVIEW_PREVIEW_KEY: &str = "settings-network-sharing-bulk-review-preview";
pub(crate) const BULK_REVIEW_EXPLANATION_KEY: &str =
    "settings-network-sharing-bulk-review-explanation";
pub(crate) const BULK_REVIEW_CONFIRM_KEY: &str = "settings-network-sharing-bulk-review-confirm";
pub(crate) const BULK_REVIEW_APPLY_KEY: &str = "settings-network-sharing-bulk-review-apply";
pub(crate) const BULK_REVIEW_CANCEL_KEY: &str = "settings-network-sharing-bulk-review-cancel";
pub(crate) const BATCH_REFUSALS_KEY: &str = "settings-network-sharing-batch-refusals";
pub(crate) const INCOMING_GROUP_KEY: &str = "settings-network-sharing-incoming";
pub(crate) const OUTGOING_GROUP_KEY: &str = "settings-network-sharing-outgoing";

/// Element key for one directed pairing row in Network sharing.
pub(crate) fn entry_key(key: &FleetPairingKey) -> String {
    format!("settings-network-sharing-row-{}", key.dom_id())
}

/// Element key for a sub-element inside a directed pairing row.
pub(crate) fn entry_part_key(key: &FleetPairingKey, part: &str) -> String {
    format!("settings-network-sharing-row-{}-{part}", key.dom_id())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct BulkReviewState {
    action: FleetBulkAction,
    /// Eligible pairing keys that were shown when this review opened or was
    /// last reconciled; any change resets `confirmed` so Apply never acts on
    /// pairings the user has not explicitly confirmed.
    eligible_keys: Vec<FleetPairingKey>,
    confirmed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct IndividualReviewState {
    key: FleetPairingKey,
    action: FleetBulkAction,
    confirmed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct InFlightFleetRequest {
    key: FleetPairingKey,
    direction_label: String,
}

/// Transient UI state for the Network sharing fleet-review section inside
/// `Remote access` settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct FleetSharingView {
    /// Multi-selected directed pairings, keyed by `(direction, fingerprint)`.
    selection: FleetSelection,
    /// Active bulk expansion review panel (only for `GrantNetworkRead` or
    /// `EnableSharing`; withdrawals apply immediately without review).
    bulk_review: Option<BulkReviewState>,
    /// Active single-row expansion review panel inside Network sharing.
    individual_review: Option<IndividualReviewState>,
    /// In-flight loopback administration requests initiated from this section,
    /// keyed by `request_id` so answers route back to the affected pairing.
    in_flight: HashMap<u64, InFlightFleetRequest>,
    /// Last refusal message per directed pairing key.
    refusals: BTreeMap<FleetPairingKey, (String, String)>,
}

impl FleetSharingView {
    pub(super) fn has_input(&self) -> bool {
        !self.selection.is_empty()
            || self
                .individual_review
                .as_ref()
                .is_some_and(|review| review.confirmed)
    }

    pub(super) fn discard_input(&mut self) {
        self.selection.clear();
        self.bulk_review = None;
        self.individual_review = None;
    }

    pub(super) fn clear(&mut self) {
        self.discard_input();
        self.in_flight.clear();
        self.refusals.clear();
    }

    /// Returns whether `request_id` belongs to a request sent from this section.
    pub(super) fn owns_request(&self, request_id: u64) -> bool {
        self.in_flight.contains_key(&request_id)
    }

    /// Poses multi-selection and an open bulk expansion review for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_bulk_review(
        &mut self,
        selected: impl IntoIterator<Item = FleetPairingKey>,
        action: FleetBulkAction,
        confirmed: bool,
    ) {
        self.clear();
        let selected_keys: Vec<FleetPairingKey> = selected.into_iter().collect();
        for key in &selected_keys {
            self.selection.toggle(key.clone());
        }
        if action.requires_review() {
            self.bulk_review = Some(BulkReviewState {
                action,
                eligible_keys: selected_keys,
                confirmed,
            });
        }
    }

    /// Poses a refusal on a directed pairing for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_refusal(
        &mut self,
        key: FleetPairingKey,
        direction_label: String,
        message: String,
    ) {
        self.refusals.insert(key, (direction_label, message));
    }
}

fn reached(button: El) -> El {
    button
        .tab_index(MAIN_TAB_INDEX)
        .press_on_return()
        .on_key(|_: &mut Window, _, _| false)
}

impl Window {
    fn fleet_entries(&self) -> Vec<FleetPairingEntry> {
        fleet_pairing_entries(self.model.peers(), self.model.remotes().listed())
    }

    /// Reconciles fleet selection and open reviews whenever peers or remotes
    /// change (e.g. rename, alias update, removal, identity replacement, or
    /// server confirmation).
    pub(crate) fn reconcile_fleet_sharing(&mut self) {
        let entries = self.fleet_entries();
        let view = &mut self.settings.fleet_sharing;
        view.selection.retain_present(&entries);

        let present: BTreeSet<&FleetPairingKey> = entries.iter().map(|e| &e.key).collect();
        view.refusals.retain(|key, _| present.contains(key));

        if let Some(review) = &mut view.bulk_review {
            let plan = plan_bulk_action(review.action, &entries, view.selection.keys());
            if !plan.requires_review() {
                view.bulk_review = None;
            } else {
                let next_eligible: Vec<FleetPairingKey> =
                    plan.eligible.iter().map(|t| t.key.clone()).collect();
                if next_eligible != review.eligible_keys {
                    review.eligible_keys = next_eligible;
                    review.confirmed = false;
                }
            }
        }
        if let Some(review) = &mut view.individual_review {
            let mut single = BTreeSet::new();
            single.insert(review.key.clone());
            let plan = plan_bulk_action(review.action, &entries, &single);
            if !plan.requires_review() {
                view.individual_review = None;
            }
        }
    }

    /// Toggles multi-selection of `key` in Network sharing. Changing selection
    /// resets any unapplied bulk review confirmation so the reader always
    /// confirms the exact expansion being applied.
    pub(crate) fn toggle_fleet_selection(&mut self, key: FleetPairingKey) {
        let view = &mut self.settings.fleet_sharing;
        view.selection.toggle(key);
        if let Some(review) = &mut view.bulk_review {
            review.confirmed = false;
        }
        self.reconcile_fleet_sharing();
    }

    /// Selects every pairing currently listed in Network sharing.
    pub(crate) fn select_all_fleet_pairings(&mut self) {
        let entries = self.fleet_entries();
        let view = &mut self.settings.fleet_sharing;
        view.selection.select_all(&entries);
        if let Some(review) = &mut view.bulk_review {
            review.confirmed = false;
        }
    }

    /// Clears the current multi-selection and closes any open bulk review.
    pub(crate) fn clear_fleet_selection(&mut self) {
        let view = &mut self.settings.fleet_sharing;
        view.selection.clear();
        view.bulk_review = None;
    }

    /// Starts a bulk action over the selected pairings:
    /// - Expansions (`GrantNetworkRead`, `EnableSharing`) open the deliberate
    ///   bulk review panel with confirmation unchecked.
    /// - Withdrawals (`RevokeNetworkRead`, `WithdrawSharing`) apply immediately
    ///   without extra confirmation (#1274, #1293).
    pub(crate) fn trigger_fleet_bulk_action(&mut self, action: FleetBulkAction) {
        let entries = self.fleet_entries();
        let plan = plan_bulk_action(
            action,
            &entries,
            self.settings.fleet_sharing.selection.keys(),
        );
        if plan.is_empty() {
            return;
        }
        self.settings.fleet_sharing.individual_review = None;
        if plan.requires_review() {
            self.settings.fleet_sharing.bulk_review = Some(BulkReviewState {
                action,
                eligible_keys: plan.eligible.iter().map(|t| t.key.clone()).collect(),
                confirmed: false,
            });
        } else {
            self.settings.fleet_sharing.bulk_review = None;
            self.apply_fleet_plan(plan);
        }
    }

    /// Toggles the confirmation checkbox inside the open bulk review panel.
    pub(crate) fn toggle_fleet_bulk_review_confirm(&mut self) {
        if let Some(review) = &mut self.settings.fleet_sharing.bulk_review {
            review.confirmed = !review.confirmed;
        }
    }

    /// Cancels any open bulk review panel without applying changes.
    pub(crate) fn cancel_fleet_bulk_review(&mut self) {
        self.settings.fleet_sharing.bulk_review = None;
    }

    /// Applies the confirmed bulk expansion plan.
    pub(crate) fn confirm_fleet_bulk_review(&mut self) {
        let Some(review) = self.settings.fleet_sharing.bulk_review.clone() else {
            return;
        };
        if !review.confirmed {
            return;
        }
        let entries = self.fleet_entries();
        let plan = plan_bulk_action(
            review.action,
            &entries,
            self.settings.fleet_sharing.selection.keys(),
        );
        self.settings.fleet_sharing.bulk_review = None;
        if !plan.is_empty() {
            self.apply_fleet_plan(plan);
        }
    }

    /// Starts an individual row action in Network sharing:
    /// - Expansions open an inline review panel on that row.
    /// - Withdrawals apply immediately without extra confirmation.
    pub(crate) fn trigger_fleet_individual_action(
        &mut self,
        key: FleetPairingKey,
        action: FleetBulkAction,
    ) {
        let entries = self.fleet_entries();
        let mut single = BTreeSet::new();
        single.insert(key.clone());
        let plan = plan_bulk_action(action, &entries, &single);
        if plan.is_empty() {
            return;
        }
        self.settings.fleet_sharing.bulk_review = None;
        if plan.requires_review() {
            let toggle_off = self
                .settings
                .fleet_sharing
                .individual_review
                .as_ref()
                .is_some_and(|open| open.key == key && open.action == action);
            if toggle_off {
                self.settings.fleet_sharing.individual_review = None;
            } else {
                self.settings.fleet_sharing.individual_review = Some(IndividualReviewState {
                    key,
                    action,
                    confirmed: false,
                });
            }
        } else {
            self.settings.fleet_sharing.individual_review = None;
            self.apply_fleet_plan(plan);
        }
    }

    /// Toggles the confirmation checkbox inside the open single-row review.
    pub(crate) fn toggle_fleet_individual_review_confirm(&mut self, key: &FleetPairingKey) {
        if let Some(review) = &mut self.settings.fleet_sharing.individual_review
            && &review.key == key
        {
            review.confirmed = !review.confirmed;
        }
    }

    /// Cancels any open single-row review inside Network sharing.
    pub(crate) fn cancel_fleet_individual_review(&mut self) {
        self.settings.fleet_sharing.individual_review = None;
    }

    /// Applies the confirmed single-row expansion inside Network sharing.
    pub(crate) fn confirm_fleet_individual_review(&mut self) {
        let Some(review) = self.settings.fleet_sharing.individual_review.clone() else {
            return;
        };
        if !review.confirmed {
            return;
        }
        let entries = self.fleet_entries();
        let mut single = BTreeSet::new();
        single.insert(review.key);
        let plan = plan_bulk_action(review.action, &entries, &single);
        self.settings.fleet_sharing.individual_review = None;
        if !plan.is_empty() {
            self.apply_fleet_plan(plan);
        }
    }

    /// Dispatches one loopback administration request per eligible target in
    /// `plan`. Never changes sharing when modifying read access, and never
    /// touches another endpoint's agreement.
    fn apply_fleet_plan(&mut self, plan: FleetBulkPlan) {
        let mut asks = Vec::with_capacity(plan.eligible.len());
        for target in plan.eligible {
            self.settings.fleet_sharing.refusals.remove(&target.key);
            let request_id = self.settings.peers.take_request_id();
            self.settings.fleet_sharing.in_flight.insert(
                request_id,
                InFlightFleetRequest {
                    key: target.key.clone(),
                    direction_label: target.direction_label.clone(),
                },
            );
            asks.push(ask_for_target(plan.action, request_id, target));
        }
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Lands an answer for a request initiated from Network sharing. Returns
    /// `true` if `request_id` belonged to this section.
    pub(crate) fn land_fleet_sharing_answer(
        &mut self,
        request_id: u64,
        result: Result<(), String>,
    ) -> bool {
        let Some(meta) = self.settings.fleet_sharing.in_flight.remove(&request_id) else {
            return false;
        };
        match result {
            Ok(()) => {
                self.settings.fleet_sharing.refusals.remove(&meta.key);
            }
            Err(message) => {
                self.settings
                    .fleet_sharing
                    .refusals
                    .insert(meta.key, (meta.direction_label, message));
            }
        }
        true
    }
}

fn ask_for_target(action: FleetBulkAction, request_id: u64, target: FleetBulkTarget) -> Ask {
    match action {
        FleetBulkAction::GrantNetworkRead => Ask::Own(OwnRequest::Peers(PeersRequest::Update {
            request_id,
            peer_id: target.request_target,
            request: network_read_only_update_request(true),
        })),
        FleetBulkAction::RevokeNetworkRead => Ask::Own(OwnRequest::Peers(PeersRequest::Update {
            request_id,
            peer_id: target.request_target,
            request: network_read_only_update_request(false),
        })),
        FleetBulkAction::EnableSharing => match target.key.direction {
            PairingDirection::Incoming => {
                Ask::Own(OwnRequest::Peers(PeersRequest::SetNetworkSharing {
                    request_id,
                    peer_id: target.request_target,
                    share: true,
                }))
            }
            PairingDirection::Outgoing => Ask::Own(OwnRequest::SetRemoteNetworkSharing {
                request_id,
                remote: target.request_target,
                share: true,
            }),
        },
        FleetBulkAction::WithdrawSharing => match target.key.direction {
            PairingDirection::Incoming => {
                Ask::Own(OwnRequest::Peers(PeersRequest::SetNetworkSharing {
                    request_id,
                    peer_id: target.request_target,
                    share: false,
                }))
            }
            PairingDirection::Outgoing => Ask::Own(OwnRequest::SetRemoteNetworkSharing {
                request_id,
                remote: target.request_target,
                share: false,
            }),
        },
    }
}

/// Renders the Network sharing fleet-review section inside `Remote access`
/// settings.
pub(super) fn section(window: &Window, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let peers = window.model.peers();
    let remotes = window.model.remotes().listed();
    let entries = fleet_pairing_entries(peers, remotes);
    let view = &window.settings.fleet_sharing;

    let mut root = col()
        .key(SECTION_KEY)
        .role("group")
        .label(FLEET_SHARING_HEADING)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pt(8.0)
        .pb(16.0)
        .gap(8.0)
        .child(
            col()
                .w_full()
                .px(8.0)
                .gap(4.0)
                .child(
                    text(FLEET_SHARING_HEADING)
                        .key(HEADING_KEY)
                        .role("heading")
                        .level(3)
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(FLEET_SHARING_SUBTITLE)
                        .key(SUBTITLE_KEY)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );

    if entries.is_empty() {
        return root.child(
            text(FLEET_SHARING_EMPTY)
                .key(EMPTY_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .px(8.0)
                .wrap(),
        );
    }

    // Bulk selection toolbar with live eligible counts per action.
    let selected = view.selection.keys();
    let grant_read_plan = plan_bulk_action(FleetBulkAction::GrantNetworkRead, &entries, selected);
    let revoke_read_plan = plan_bulk_action(FleetBulkAction::RevokeNetworkRead, &entries, selected);
    let enable_share_plan = plan_bulk_action(FleetBulkAction::EnableSharing, &entries, selected);
    let withdraw_share_plan =
        plan_bulk_action(FleetBulkAction::WithdrawSharing, &entries, selected);

    let selection_text = selection_summary(view.selection.len());

    let toolbar = col()
        .key(TOOLBAR_KEY)
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(kit.radius.md)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .wrap()
                .child(
                    text(selection_text)
                        .key(SELECTION_COUNT_KEY)
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                )
                .child(reached(
                    Button::new(SELECT_ALL_LABEL)
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .disabled(view.selection.len() == entries.len())
                        .on_press(|w: &mut Window, _tx: &mut Tx| w.select_all_fleet_pairings())
                        .build(kit)
                        .key(SELECT_ALL_KEY),
                ))
                .child(reached(
                    Button::new(CLEAR_SELECTION_LABEL)
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .disabled(view.selection.is_empty())
                        .on_press(|w: &mut Window, _tx: &mut Tx| w.clear_fleet_selection())
                        .build(kit)
                        .key(CLEAR_SELECTION_KEY),
                )),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .wrap()
                .child(reached(
                    Button::new(
                        FleetBulkAction::GrantNetworkRead
                            .button_label(grant_read_plan.eligible.len()),
                    )
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(grant_read_plan.is_empty())
                    .on_press(|w: &mut Window, _tx: &mut Tx| {
                        w.trigger_fleet_bulk_action(FleetBulkAction::GrantNetworkRead);
                    })
                    .build(kit)
                    .key(BULK_GRANT_READ_KEY),
                ))
                .child(reached(
                    Button::new(
                        FleetBulkAction::RevokeNetworkRead
                            .button_label(revoke_read_plan.eligible.len()),
                    )
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .disabled(revoke_read_plan.is_empty())
                    .on_press(|w: &mut Window, _tx: &mut Tx| {
                        w.trigger_fleet_bulk_action(FleetBulkAction::RevokeNetworkRead);
                    })
                    .build(kit)
                    .key(BULK_REVOKE_READ_KEY),
                ))
                .child(reached(
                    Button::new(
                        FleetBulkAction::EnableSharing
                            .button_label(enable_share_plan.eligible.len()),
                    )
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(enable_share_plan.is_empty())
                    .on_press(|w: &mut Window, _tx: &mut Tx| {
                        w.trigger_fleet_bulk_action(FleetBulkAction::EnableSharing);
                    })
                    .build(kit)
                    .key(BULK_ENABLE_SHARING_KEY),
                ))
                .child(reached(
                    Button::new(
                        FleetBulkAction::WithdrawSharing
                            .button_label(withdraw_share_plan.eligible.len()),
                    )
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .disabled(withdraw_share_plan.is_empty())
                    .on_press(|w: &mut Window, _tx: &mut Tx| {
                        w.trigger_fleet_bulk_action(FleetBulkAction::WithdrawSharing);
                    })
                    .build(kit)
                    .key(BULK_WITHDRAW_SHARING_KEY),
                )),
        );

    root = root.child(toolbar);

    // Open bulk expansion review panel (only for expansions).
    if let Some(review_state) = &view.bulk_review {
        let plan = plan_bulk_action(review_state.action, &entries, selected);
        if let Some(review) = FleetBulkReview::of(&plan, peers, remotes) {
            root = root.child(bulk_review_panel(&review, review_state.confirmed, kit));
        }
    }

    // Batch refusal summary when one or more requests failed.
    if !view.refusals.is_empty() {
        let summary = format_batch_refusals(
            view.refusals
                .values()
                .map(|(label, msg)| (label.as_str(), msg.as_str())),
        );
        root = root.child(
            text(summary)
                .key(BATCH_REFUSALS_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .px(4.0)
                .wrap(),
        );
    }

    let incoming: Vec<&FleetPairingEntry> = entries
        .iter()
        .filter(|e| e.direction == PairingDirection::Incoming)
        .collect();
    let outgoing: Vec<&FleetPairingEntry> = entries
        .iter()
        .filter(|e| e.direction == PairingDirection::Outgoing)
        .collect();

    if !incoming.is_empty() {
        let mut group = col()
            .key(INCOMING_GROUP_KEY)
            .role("group")
            .label(INCOMING_GROUP_LABEL)
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(
                text(INCOMING_GROUP_LABEL)
                    .font(kit.ty.small_medium)
                    .color(c.text_muted)
                    .px(4.0),
            );
        for entry in incoming {
            group = group.child(entry_card(window, entry, &entries, stacked, kit));
        }
        root = root.child(group);
    }

    if !outgoing.is_empty() {
        let mut group = col()
            .key(OUTGOING_GROUP_KEY)
            .role("group")
            .label(OUTGOING_GROUP_LABEL)
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(
                text(OUTGOING_GROUP_LABEL)
                    .font(kit.ty.small_medium)
                    .color(c.text_muted)
                    .px(4.0),
            );
        for entry in outgoing {
            group = group.child(entry_card(window, entry, &entries, stacked, kit));
        }
        root = root.child(group);
    }

    root
}

fn bulk_review_panel(review: &FleetBulkReview, confirmed: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut panel = col()
        .key(BULK_REVIEW_KEY)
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
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text(review.changes_summary.clone())
                .key(BULK_REVIEW_CHANGES_KEY)
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .wrap(),
        );
    if let Some(skipped) = &review.skipped_summary {
        panel = panel.child(
            text(skipped.clone())
                .key(BULK_REVIEW_SKIPPED_KEY)
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }
    panel
        .child(
            text(review.preview_summary.clone())
                .key(BULK_REVIEW_PREVIEW_KEY)
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(review.explanation.clone())
                .key(BULK_REVIEW_EXPLANATION_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            Checkbox::new(confirmed)
                .label(review.confirm_label)
                .on_toggle(Window::toggle_fleet_bulk_review_confirm)
                .build(kit)
                .key(BULK_REVIEW_CONFIRM_KEY)
                .tab_index(MAIN_TAB_INDEX)
                .on_key(|_: &mut Window, _, _| false),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(reached(
                    Button::new(review.apply_label.clone())
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(!confirmed)
                        .on_press(|w: &mut Window, _tx: &mut Tx| w.confirm_fleet_bulk_review())
                        .build(kit)
                        .key(BULK_REVIEW_APPLY_KEY),
                ))
                .child(reached(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window, _tx: &mut Tx| w.cancel_fleet_bulk_review())
                        .build(kit)
                        .key(BULK_REVIEW_CANCEL_KEY),
                )),
        )
}

fn entry_card(
    window: &Window,
    entry: &FleetPairingEntry,
    all_entries: &[FleetPairingEntry],
    stacked: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let view = &window.settings.fleet_sharing;
    let key = |part: &str| entry_part_key(&entry.key, part);
    let selected = view.selection.contains(&entry.key);
    let key_for_select = entry.key.clone();

    let header_left = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .wrap()
        .child(
            Checkbox::new(selected)
                .label(entry.select_a11y_label())
                .hide_label()
                .on_toggle(move |w: &mut Window| w.toggle_fleet_selection(key_for_select.clone()))
                .build(kit)
                .key(key("select"))
                .tab_index(MAIN_TAB_INDEX)
                .on_key(|_: &mut Window, _, _| false),
        )
        .child(
            text(entry.direction_label.clone())
                .key(key("direction"))
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text(entry.short_fingerprint.clone())
                .font(TextStyle {
                    size: 11.0,
                    line_height: 15.0,
                    ..kit.ty.mono
                })
                .color(c.text_faint),
        )
        .child(
            text(entry.connectivity_label)
                .key(key("connectivity"))
                .font(kit.ty.small)
                .color(if entry.online {
                    theme::role(kit, StatusRole::Success)
                } else {
                    c.text_muted
                }),
        );

    let mut header_left = header_left;
    if entry.paused {
        header_left = header_left.child(
            text(PAUSED_BADGE_LABEL)
                .key(key("paused"))
                .font(kit.ty.small_medium)
                .color(theme::role(kit, StatusRole::Warning)),
        );
    }

    let read_color = match entry.network_read {
        FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::Paused))
        | FleetNetworkRead::Outgoing(
            shaman_client_model::connectivity::ReceivedNetworkReadGrant::Paused,
        ) => theme::role(kit, StatusRole::Warning),
        _ => c.text_muted,
    };

    let mut read_row = row().w_full().min_w(0.0).gap(8.0).center_y().wrap().child(
        text(entry.network_read_label)
            .key(key("read-status"))
            .font(kit.ty.small)
            .color(read_color),
    );

    if entry.can_grant_network_read() {
        let k = entry.key.clone();
        read_row = read_row.child(
            reached(
                Button::new(GRANT_READ_ACTION_LABEL)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, _tx: &mut Tx| {
                        w.trigger_fleet_individual_action(
                            k.clone(),
                            FleetBulkAction::GrantNetworkRead,
                        );
                    })
                    .build(kit)
                    .key(key("read-toggle")),
            )
            .label(entry.grant_read_a11y_label()),
        );
    } else if entry.can_revoke_network_read() {
        let k = entry.key.clone();
        read_row = read_row.child(
            reached(
                Button::new(REVOKE_READ_ACTION_LABEL)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window, _tx: &mut Tx| {
                        w.trigger_fleet_individual_action(
                            k.clone(),
                            FleetBulkAction::RevokeNetworkRead,
                        );
                    })
                    .build(kit)
                    .key(key("read-toggle")),
            )
            .label(entry.revoke_read_a11y_label()),
        );
    } else if matches!(
        entry.network_read,
        FleetNetworkRead::Incoming(Some(PeerNetworkReadRight::Paused))
    ) {
        read_row = read_row.child(
            text(PAUSED_NETWORK_READ_NOTE)
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
    } else if matches!(entry.network_read, FleetNetworkRead::Outgoing(_)) {
        read_row = read_row.child(
            text(READ_ACCESS_REMOTE_ONLY_NOTE)
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
    }

    let status_color = entry
        .sharing
        .effective
        .status_role()
        .map_or(c.text_faint, |role| theme::role(kit, role));
    let k_share = entry.key.clone();
    let can_withdraw = entry.can_withdraw_sharing();
    let disable_sharing_toggle = !can_withdraw && !entry.can_enable_sharing_bulk();
    let sharing_row = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .wrap()
        .child(
            text(entry.sharing.local_label)
                .key(key("sharing-local"))
                .font(kit.ty.small)
                .color(c.text_muted),
        )
        .child(
            text(entry.sharing.status_line.clone())
                .key(key("sharing-status"))
                .font(kit.ty.small)
                .color(status_color),
        )
        .child(
            reached(
                Button::new(entry.sharing.toggle_action_label())
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .disabled(disable_sharing_toggle)
                    .on_press(move |w: &mut Window, _tx: &mut Tx| {
                        let action = if can_withdraw {
                            FleetBulkAction::WithdrawSharing
                        } else {
                            FleetBulkAction::EnableSharing
                        };
                        w.trigger_fleet_individual_action(k_share.clone(), action);
                    })
                    .build(kit)
                    .key(key("sharing-toggle")),
            )
            .label(entry.sharing.toggle_a11y_label(&entry.display_name)),
        );

    let mut card = col()
        .key(entry_key(&entry.key))
        .role("group")
        .label(entry.direction_label.clone())
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(if stacked { 6.0 } else { 5.0 })
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(header_left);

    if let Some(aliases) = entry.aliases_summary() {
        card = card.child(
            text(aliases)
                .key(key("aliases"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    card = card.child(read_row).child(sharing_row);

    if let Some(warning) = &entry.sharing.pending_withdrawal_warning {
        card = card.child(
            text(warning.clone())
                .key(key("pending-warning"))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }
    if let Some(sync_note) = &entry.sharing.pending_sync_note {
        card = card.child(
            text(sync_note.clone())
                .key(key("pending-sync"))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }
    if let Some((_, refusal)) = view.refusals.get(&entry.key) {
        card = card.child(
            text(refusal.clone())
                .key(key("refusal"))
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    // Inline single-row expansion review panel when open on this row.
    if let Some(ind) = &view.individual_review
        && ind.key == entry.key
    {
        let mut single = BTreeSet::new();
        single.insert(entry.key.clone());
        let plan = plan_bulk_action(ind.action, all_entries, &single);
        if let Some(review) =
            FleetBulkReview::of(&plan, window.model.peers(), window.model.remotes().listed())
        {
            let k_confirm = entry.key.clone();
            card = card.child(
                col()
                    .key(key("individual-review"))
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
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(review.preview_summary)
                            .key(key("individual-review-preview"))
                            .font(kit.ty.small)
                            .color(c.text_base)
                            .wrap(),
                    )
                    .child(
                        text(review.explanation)
                            .key(key("individual-review-explanation"))
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .wrap(),
                    )
                    .child(
                        Checkbox::new(ind.confirmed)
                            .label(review.confirm_label)
                            .on_toggle(move |w: &mut Window| {
                                w.toggle_fleet_individual_review_confirm(&k_confirm);
                            })
                            .build(kit)
                            .key(key("individual-review-confirm"))
                            .tab_index(MAIN_TAB_INDEX)
                            .on_key(|_: &mut Window, _, _| false),
                    )
                    .child(
                        row()
                            .gap(8.0)
                            .center_y()
                            .child(reached(
                                Button::new(review.apply_label)
                                    .variant(ButtonVariant::Outline)
                                    .control_size(ControlSize::Small)
                                    .disabled(!ind.confirmed)
                                    .on_press(|w: &mut Window, _tx: &mut Tx| {
                                        w.confirm_fleet_individual_review();
                                    })
                                    .build(kit)
                                    .key(key("individual-review-apply")),
                            ))
                            .child(reached(
                                Button::new("Cancel")
                                    .variant(ButtonVariant::Ghost)
                                    .control_size(ControlSize::Small)
                                    .on_press(|w: &mut Window, _tx: &mut Tx| {
                                        w.cancel_fleet_individual_review();
                                    })
                                    .build(kit)
                                    .key(key("individual-review-cancel")),
                            )),
                    ),
            );
        }
    }

    card
}
