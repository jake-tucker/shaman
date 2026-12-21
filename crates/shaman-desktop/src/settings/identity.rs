//! "This machine's identity", beneath the Serving rows of the settings view's Remote access group:
//! quiet persistent local status (actual storage then algorithm, distinguishing absent, unreadable,
//! unusable, and unsupported), full 64-hex fingerprint reveal and copy, persistent protection warning
//! ONLY for software alone, and voluntary strongest-upgrade offers with persistent per-`(fingerprint,
//! best_available)` dismissal and guarded confirmation (ADR-0116, Spec #1130, #1116, #1123).
//!
//! Opening this view reads only what the Server has already pushed (`ClientModel::identity_standing`):
//! it NEVER creates an identity, prompts for credentials, probes hardware, or opens a desktop
//! first-use chooser.

use rune::{Cursor, El, TextStyle, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::identity_copy::{CHANGED_REVIEW, replacement_target, reviewed_protection};
use shaman_client_model::identity_step::*;
use shaman_client_model::{
    identity_copy::{
        LINGERING_AUTHORITY_WARNING, LocalIdentityDisplayState, REPLACEMENT_COST_EXPLANATION,
        blast_radius_summary, describe_local_standing, upgrade_offer_summary,
    },
    status::StatusRole,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{IdentityNoticeDismissal, SettingMutation};

use super::confirmation::Confirmation;
use super::{MAIN_TAB_INDEX, SemanticCommandId};
use crate::run::Ask;
use crate::run::own::{OwnRequest, ProviderFailure};
use crate::theme;
use crate::window::Window;

/// Prefix shared by every element key in the local identity section.
pub(crate) const KEY_PREFIX: &str = "settings-identity";

pub(crate) const SECTION_KEY: &str = "settings-identity";
pub(crate) const HEADING_KEY: &str = "settings-identity-heading";
pub(crate) const STATUS_KEY: &str = "settings-identity-status";
pub(crate) const DETAIL_KEY: &str = "settings-identity-detail";
pub(crate) const WARNING_KEY: &str = "settings-identity-warning";
pub(crate) const FINGERPRINT_KEY: &str = "settings-identity-fingerprint";
pub(crate) const COPY_FINGERPRINT_KEY: &str = "settings-identity-copy-fingerprint";
pub(crate) const UPGRADE_CARD_KEY: &str = "settings-identity-upgrade-card";
pub(crate) const UPGRADE_TEXT_KEY: &str = "settings-identity-upgrade-text";
pub(crate) const UPGRADE_BUTTON_KEY: &str = "settings-identity-upgrade";
pub(crate) const DISMISS_UPGRADE_KEY: &str = "settings-identity-dismiss-upgrade";

pub(crate) const DIALOG_KEY: &str = "identity-upgrade";
pub(crate) const DIALOG_CANCEL_KEY: &str = "identity-upgrade-cancel";
#[cfg(test)]
pub(crate) const DIALOG_CONFIRM_KEY: &str = "identity-upgrade-confirm";
#[cfg(test)]
pub(crate) const DIALOG_ERROR_KEY: &str = "identity-upgrade-error";

/// What heads the section.
pub(crate) const HEADING: &str = "This machine's identity";

/// Transient view state for the local identity section in desktop settings.
#[derive(Clone, Debug, Default)]
pub(crate) struct IdentityView {
    /// Whether the local full fingerprint was copied most recently.
    copied: bool,
    notice: Option<String>,
    /// Active voluntary upgrade confirmation dialog, when open.
    confirm: Option<UpgradeDialog>,
}

#[derive(Clone, Debug)]
struct UpgradeDialog {
    target_label: String,
    failure: Option<String>,
}

impl IdentityView {
    pub(crate) fn invalidate_review(&mut self) {
        self.confirm = None;
        self.copied = false;
    }
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn has_confirm(&self) -> bool {
        self.confirm.is_some()
    }
}

impl Window {
    fn identity_command(&mut self, command: SemanticCommandId, tx: &mut Tx) {
        match command {
            SemanticCommandId::ServeMoveToHardware => self.open_identity_upgrade_confirmation(tx),
            SemanticCommandId::ServeDismissIdentityNotice => self.dismiss_identity_upgrade_offer(),
            SemanticCommandId::ServeCopyFingerprint => self.copy_local_identity_fingerprint(tx),
            SemanticCommandId::IdentityModalChoose => self.confirm_identity_upgrade(),
            SemanticCommandId::IdentityModalCancel => self.cancel_identity_upgrade(tx),
            _ => {}
        }
    }

    /// Copies the complete local identity fingerprint to the clipboard.
    pub(crate) fn copy_local_identity_fingerprint(&mut self, tx: &mut Tx) {
        let Some(standing) = self.model.identity_standing() else {
            return;
        };
        let shown = describe_local_standing(standing);
        let Some(fingerprint) = shown.fingerprint else {
            return;
        };
        self.services.clipboard.copy(tx, fingerprint);
        self.settings.identity.copied = true;
    }

    /// Opens the guarded confirmation dialog for the strongest available upgrade.
    pub(crate) fn open_identity_upgrade_confirmation(&mut self, tx: &mut Tx) {
        if !self.model.access_reading().ready {
            return;
        }
        let Some(target_label) = self.model.identity_standing().and_then(replacement_target) else {
            return;
        };
        self.model.review_identity_replacement();
        self.settings.identity.confirm = Some(UpgradeDialog {
            target_label,
            failure: None,
        });
        tx.focus_when_shown(DIALOG_CANCEL_KEY, false);
    }

    /// Dismisses the active voluntary upgrade offer persistently per
    /// `(current_fingerprint, best_available)`.
    pub(crate) fn dismiss_identity_upgrade_offer(&mut self) {
        let Some(offer) = self
            .model
            .identity_standing()
            .and_then(|standing| standing.upgrade_offer.as_ref())
        else {
            return;
        };
        let dismissal = IdentityNoticeDismissal {
            fingerprint: offer.current_fingerprint.clone(),
            best_available: Some(offer.best_available),
        };
        self.reply(vec![Ask::Runtime(
            RuntimeRequest::DismissIdentitySoftwareNotice(dismissal),
        )]);
    }

    /// Closes the upgrade confirmation dialog unless a replacement is in flight.
    pub(crate) fn cancel_identity_upgrade(&mut self, tx: &mut Tx) {
        if self
            .settings
            .identity
            .confirm
            .take_if(|_| !self.model.replacement_pending())
            .is_some()
        {
            tx.focus_when_shown(UPGRADE_BUTTON_KEY, false);
        }
    }

    /// Confirms replacing the server's identity with the strongest available option.
    pub(crate) fn confirm_identity_upgrade(&mut self) {
        if !self.model.access_reading().ready {
            return;
        }

        let Some(dialog) = self
            .settings
            .identity
            .confirm
            .as_mut()
            .filter(|_| !self.model.replacement_pending())
        else {
            return;
        };
        let Some((request_id, review)) = self.model.begin_identity_replacement() else {
            dialog.failure = Some(CHANGED_REVIEW.into());
            return;
        };

        dialog.failure = None;
        self.reply(vec![Ask::Own(OwnRequest::RotateIdentity {
            request_id,
            review,
        })]);
    }

    /// Handles the Server's response to [`OwnRequest::RotateIdentity`].
    ///
    /// A lost reply cannot establish how far replacement progressed.
    pub(crate) fn land_identity_rotated(
        &mut self,
        request_id: u64,
        result: Result<(), ProviderFailure>,
        tx: &mut Tx,
    ) {
        let Some(dialog) = self.settings.identity.confirm.as_mut() else {
            return;
        };
        if !self.model.finish_identity_replacement(request_id) {
            return;
        }

        match result {
            Ok(()) => {
                self.settings.identity.confirm = None;
                self.settings.identity.copied = false;
                tx.focus_when_shown(STATUS_KEY, false);
            }
            Err(failure) => {
                dialog.failure = Some(format!(
                    "{} Check the current identity and access before trying again.",
                    failure.message
                ));
            }
        }
    }
}

/// Renders the quiet persistent local identity section inside `Remote access`
/// settings (reads `ClientModel::identity_standing` with zero hardware probes).
pub(super) fn section(window: &Window, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let Some(standing) = window.model.identity_standing() else {
        return col().key(SECTION_KEY).w_full();
    };
    let shown = describe_local_standing(standing);
    let status_color = match shown.state {
        LocalIdentityDisplayState::Present if shown.software_warning.is_some() => {
            theme::role(kit, StatusRole::Warning)
        }
        LocalIdentityDisplayState::Unreadable | LocalIdentityDisplayState::Unusable => c.danger.fg,
        LocalIdentityDisplayState::Unsupported => theme::role(kit, StatusRole::Warning),
        LocalIdentityDisplayState::Absent | LocalIdentityDisplayState::Present => c.text_base,
    };

    let mut card = col()
        .key("identity-status-card")
        .role("group")
        .label(HEADING)
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            text(shown.summary)
                .key(STATUS_KEY)
                .font(kit.ty.ui_medium)
                .color(status_color)
                .wrap(),
        );

    if let Some(detail) = shown.detail {
        card = card.child(
            text(detail)
                .key(DETAIL_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    }

    if shown.state == LocalIdentityDisplayState::Absent
        && standing.blast_radius == Default::default()
    {
        card = card.child(
            Button::new("Create identity")
                .variant(ButtonVariant::Outline)
                .disabled(!window.model.access_reading().ready)
                .on_press(|w: &mut Window, _: &mut Tx| w.start_identity(IdentityUse::Create))
                .build(kit)
                .key("settings-identity-create")
                .label("Create identity")
                .tab_index(MAIN_TAB_INDEX),
        );
    }
    if let Some(notice) = &window.settings.identity.notice {
        card = card.child(
            text(notice.clone())
                .key("settings-identity-notice")
                .role("status")
                .label(notice.clone())
                .wrap(),
        );
    }
    // Persistent protection warning ONLY for software alone (never hardware or hybrid).
    if let Some(warning) = shown.software_warning {
        card = card.child(
            text(warning)
                .key(WARNING_KEY)
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning))
                .wrap(),
        );
    }

    // Complete copyable fingerprint (never abbreviated in local details).
    if let Some(fingerprint) = shown.fingerprint {
        let copy_label = if window.settings.identity.copied {
            "Copied"
        } else {
            "Copy"
        };
        let copy_btn = Button::new(copy_label)
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(|window: &mut Window, tx: &mut Tx| {
                window.identity_command(SemanticCommandId::ServeCopyFingerprint, tx);
            })
            .build(kit)
            .key(COPY_FINGERPRINT_KEY)
            .tab_index(MAIN_TAB_INDEX)
            .label("Copy full identity fingerprint");

        let fp_text = text(fingerprint)
            .key(FINGERPRINT_KEY)
            .font(TextStyle {
                size: 11.0,
                line_height: 15.0,
                ..kit.ty.mono
            })
            .color(c.text_muted)
            .wrap();

        let fp_block = if stacked {
            col()
                .w_full()
                .gap(6.0)
                .child(fp_text)
                .child(row().child(copy_btn))
        } else {
            row()
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .center_y()
                .child(col().grow(1.0).min_w(0.0).child(fp_text))
                .child(copy_btn)
        };
        card = card.child(fp_block);
    }

    if shown.state == LocalIdentityDisplayState::Unusable {
        card = card.child(
            Button::new("Replace identity…")
                .disabled(!window.model.access_reading().ready || standing.review.is_none())
                .variant(ButtonVariant::Outline)
                .on_press(|window: &mut Window, tx: &mut Tx| {
                    window.identity_command(SemanticCommandId::ServeMoveToHardware, tx)
                })
                .build(kit)
                .key(UPGRADE_BUTTON_KEY)
                .tab_index(MAIN_TAB_INDEX),
        );
    }
    // Voluntary strongest-upgrade offer alongside the local identity.
    if let Some(offer) = &standing.upgrade_offer
        && standing.release_build
    {
        let mut actions = row().gap(8.0).center_y().child(
            Button::new("Upgrade identity…")
                .disabled(!window.model.access_reading().ready)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|window: &mut Window, tx: &mut Tx| {
                    window.identity_command(SemanticCommandId::ServeMoveToHardware, tx);
                })
                .build(kit)
                .key(UPGRADE_BUTTON_KEY)
                .tab_index(MAIN_TAB_INDEX)
                .cursor(Cursor::Pointer),
        );
        if !offer.dismissed {
            actions = actions.child(
                Button::new("Don't remind me again")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|window: &mut Window, _tx: &mut Tx| {
                        window.identity_command(SemanticCommandId::ServeDismissIdentityNotice, _tx);
                    })
                    .build(kit)
                    .key(DISMISS_UPGRADE_KEY)
                    .tab_index(MAIN_TAB_INDEX),
            );
        }
        card = card.child(
            col()
                .key(UPGRADE_CARD_KEY)
                .w_full()
                .min_w(0.0)
                .pt(8.0)
                .gap(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                .child(
                    text(upgrade_offer_summary(offer))
                        .key(UPGRADE_TEXT_KEY)
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(actions),
        );
    }

    col()
        .key(SECTION_KEY)
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .pt(16.0)
        .gap(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(
            text(HEADING)
                .key(HEADING_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(card)
}

/// Draws the guarded voluntary upgrade confirmation dialog over settings when open.
pub(crate) fn confirmation_view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if let Some(phase) = window.model.identity_step.phase() {
        setup_view(phase, kit, layer);
        return;
    }
    let Some(dialog) = &window.settings.identity.confirm else {
        return;
    };
    let c = &kit.c;
    let radius = window
        .model
        .identity_standing()
        .map(|standing| standing.blast_radius)
        .unwrap_or_default();
    let ending = format!("This will end {}.", blast_radius_summary(radius));
    let effects = col()
        .key("identity-review-effects")
        .role("group")
        .label("Replacement effects")
        .child(
            text(
                window
                    .model
                    .identity_standing()
                    .map(reviewed_protection)
                    .unwrap_or_default(),
            )
            .key("identity-review-current")
            .font(kit.ty.small)
            .wrap(),
        )
        .w_full()
        .gap(6.0)
        .child(
            text(ending)
                .key("identity-review-ending")
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(REPLACEMENT_COST_EXPLANATION)
                .key("identity-review-replacement-cost-explanation")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            text(LINGERING_AUTHORITY_WARNING)
                .key("identity-review-lingering-authority-warning")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    Confirmation {
        key: DIALOG_KEY,
        label: "Replace identity".to_owned(),
        header: None,
        question: format!(
            "Replace this machine's identity with one {}?",
            dialog.target_label
        ),
        effects,
        failure: dialog.failure.clone(),
        confirm: "Replace identity",
        running: window.model.replacement_pending().then_some("Replacing…"),
        on_confirm: |w, tx| w.identity_command(SemanticCommandId::IdentityModalChoose, tx),
        on_cancel: |w, tx| w.identity_command(SemanticCommandId::IdentityModalCancel, tx),
    }
    .draw(window, kit, layer);
}

impl Window {
    pub(super) fn defer_for_identity(&mut self, mutation: &SettingMutation) -> bool {
        if matches!(
            mutation,
            SettingMutation::ServingEnabled { value: Some(true) }
        ) {
            if self.model.access_reading().ready {
                self.settings.errors.remove("serving.enabled");
                if self.model.needs_first_use_identity() {
                    self.start_identity(IdentityUse::EnableServing);
                } else {
                    self.model.review_serving(RequestingOverlay::Settings);
                }
            }
            return true;
        }
        false
    }

    pub(super) fn recover_invite_identity(
        &mut self,
        problem: &shaman_protocol::IdentityKeyProblem,
    ) {
        self.model.leave_verification();
        if self.begin_identity(IdentityUse::PrepareInvite).is_some() {
            self.model
                .identity_step
                .preparation_failed(problem.cause.clone(), problem.remediation.clone());
        }
    }

    pub(super) fn recover_login_identity(
        &mut self,
        address: &str,
        problem: &shaman_protocol::IdentityKeyProblem,
    ) {
        if self.settings.open
            && self
                .begin_identity(IdentityUse::RelayLogin(address.into()))
                .is_some()
        {
            // Show the remedy before trying the saved key again. Retry still
            // reviews serving, even when the next probe finds the key ready.
            self.model.defer_relay_login(address, true);
            self.model
                .identity_step
                .preparation_failed(problem.cause.clone(), problem.remediation.clone());
        }
    }

    pub(crate) fn start_identity(&mut self, resume: IdentityUse) {
        if let Some(action) = self.begin_identity(resume) {
            self.advance_identity(action);
        }
    }

    fn begin_identity(&mut self, resume: IdentityUse) -> Option<IdentityStepAction> {
        if !self.model.access_reading().ready || self.model.identity_step.is_open() {
            return None;
        }
        self.settings.identity.notice = None;
        Some(
            self.model
                .start_identity_step(RequestingOverlay::Settings, resume),
        )
    }
    pub(crate) fn advance_identity(&mut self, action: IdentityStepAction) {
        let view = &mut self.settings.identity;
        match action {
            IdentityStepAction::Nothing => return,
            IdentityStepAction::Cancelled { explanation, .. } => {
                self.interactive_setup = None;
                view.notice = Some(explanation.into());
                self.model.hide_relay_login();
                return;
            }
            IdentityStepAction::ServingChanged { result, .. } => {
                if let Err(message) = result {
                    self.settings.errors.insert("serving.enabled", message);
                }
                return;
            }
            IdentityStepAction::Completed(done) => {
                view.notice = Some(done.notice);
                if done.resume == IdentityUse::InteractiveLaptop {
                    self.resume_interactive_receiver();
                } else if done.resume == IdentityUse::PrepareInvite {
                    self.verify_machine();
                } else if let IdentityUse::RelayLogin(address) = &done.resume
                    && self.model.access_reading().ready
                    && let Some(operation) = self.model.resume_relay_login(address)
                {
                    self.ask_relays(operation);
                } else if done.resume == IdentityUse::EnableServing
                    && self.model.access_reading().ready
                    && (!self.model.settings().serving.enabled || self.model.serving_needs_retry())
                {
                    self.model.review_serving(RequestingOverlay::Settings);
                }
                return;
            }
            IdentityStepAction::PrepareInvite(_) => unreachable!("terminal invite picker"),
            IdentityStepAction::Activate
            | IdentityStepAction::RetryProbe
            | IdentityStepAction::TurnOffServing
            | IdentityStepAction::Prepare(_) => {}
        }
        if let Some(ask) = self.model.identity_step.ask() {
            self.reply(vec![Ask::Runtime(RuntimeRequest::Identity(ask))]);
        }
    }
    fn cancel_setup(&mut self, tx: &mut Tx) {
        let serving = matches!(
            self.model.identity_step.phase(),
            Some(StepPhase::ConfirmServing(..) | StepPhase::Activating(_))
        );
        let action = self.model.identity_step.cancel();
        self.advance_identity(action);
        if !self.model.identity_step.is_open() {
            if serving {
                tx.focus_when_shown(super::row_key("serving.enabled"), true);
            } else {
                tx.focus_when_shown("settings-identity-create", false);
            }
        }
    }
    fn setup_command(&mut self, command: SemanticCommandId, tx: &mut Tx) {
        match command {
            SemanticCommandId::IdentityStepCancel => self.cancel_setup(tx),
            SemanticCommandId::IdentityStepConfirm => self.accept_setup(),
            _ => {}
        }
    }

    fn accept_setup(&mut self) {
        let serving = self.model.settings().serving.enabled;
        let step = &mut self.model.identity_step;
        let action = match step.phase() {
            Some(StepPhase::Blocked { .. }) => step.retry_probe(serving),
            Some(StepPhase::ConfirmSoftware { .. }) => step.accept_software(),
            _ => self.model.confirm_identity_step(),
        };
        self.advance_identity(action);
    }
}

fn setup_view(phase: &StepPhase, kit: &Kit, layer: &mut Vec<El>) {
    let (detail, accept, focus_accept) = match phase {
        StepPhase::ConfirmServing(detail, _) => (detail.clone(), Some(TURN_ON), false),
        StepPhase::Activating(_) => ("Turning on serving…".into(), None, false),
        StepPhase::TurningOffServing => ("Turning serving off…".to_owned(), None, false),
        StepPhase::ReviewServing => (RESUME_WARNING.to_owned(), Some("Continue"), false),
        StepPhase::Probing { elapsed, .. } => {
            let message = if *elapsed >= LONG_WAIT_AT {
                LONG_WAIT_NOTICE
            } else if *elapsed >= SLOW_WAIT_AT {
                SLOW_WAIT_NOTICE
            } else {
                "Checking hardware and key stores…"
            };
            (message.into(), None, false)
        }
        StepPhase::ChooseHybrid {
            hybrid,
            folded_summary,
            ..
        } => (
            format!("{folded_summary}\n{} · Both keys must sign.", hybrid.title),
            Some("Use hybrid"),
            true,
        ),
        StepPhase::ConfirmSoftware {
            software,
            folded_summary,
            return_to_hybrid,
            ..
        } => (
            format!(
                "{folded_summary}\n{SOFTWARE_QUESTION} {}. {}",
                software.title, software.risk
            ),
            Some("Use software alone"),
            return_to_hybrid.is_none(),
        ),
        StepPhase::Blocked {
            cause, remediation, ..
        } => (format!("{cause} {remediation}"), Some("Retry"), true),
        StepPhase::PreparingHardware { target, .. } | StepPhase::PreparingChosen { target, .. } => {
            (
                format!("Creating identity ({})…", target.algorithm_label()),
                None,
                false,
            )
        }
    };
    let busy = matches!(
        phase,
        StepPhase::Activating(_)
            | StepPhase::PreparingHardware { .. }
            | StepPhase::PreparingChosen { .. }
    );
    let heading = if matches!(
        phase,
        StepPhase::ConfirmServing(..) | StepPhase::Activating(_)
    ) {
        TURN_ON
    } else {
        HEADING
    };
    let mut panel = col()
        .key("identity-setup")
        .role("dialog")
        .label(heading)
        .w_full()
        .max_w(480.0)
        .padding(18.0)
        .gap(12.0)
        .radius(kit.radius.lg)
        .fill(kit.c.layer_01)
        .child(
            text(heading)
                .key("identity-setup-heading")
                .role("heading")
                .label(heading)
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base),
        );
    if heading != TURN_ON {
        panel = panel.child(
            text(PURPOSE)
                .key("identity-setup-purpose")
                .role("text")
                .label(PURPOSE)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    panel = panel.child(
        text(detail.clone())
            .key("identity-setup-detail")
            .role("status")
            .label(detail)
            .live_region(rune::LiveRegion::Polite)
            .font(kit.ty.body_medium)
            .color(kit.c.text_base)
            .wrap(),
    );
    if matches!(phase, StepPhase::ReviewServing) {
        panel = panel.child(
            Button::new("Turn serving off first")
                .variant(ButtonVariant::Outline)
                .on_press(|w: &mut Window| {
                    let action = w.model.identity_step.turn_off_serving();
                    w.advance_identity(action);
                })
                .build(kit)
                .key("identity-setup-turn-off")
                .label("Turn serving off first")
                .press_on_return(),
        );
    }
    if let Some(label) = accept {
        let button = Button::new(label)
            .on_press(|w: &mut Window, tx: &mut Tx| {
                w.setup_command(SemanticCommandId::IdentityStepConfirm, tx)
            })
            .build(kit)
            .key("identity-setup-accept")
            .label(label)
            .press_on_return();
        panel = panel.child(if focus_accept {
            button.autofocus()
        } else {
            button
        });
    }
    if let StepPhase::ChooseHybrid {
        software: Some(software),
        ..
    } = phase
    {
        panel = panel.child(
            Button::new(software.title.clone())
                .variant(ButtonVariant::Outline)
                .on_press(|w: &mut Window, tx: &mut Tx| {
                    let action = w.model.identity_step.choose_software();
                    w.advance_identity(action);
                    tx.focus_when_shown("identity-setup-cancel", true);
                })
                .build(kit)
                .key("identity-setup-software")
                .label(software.title.clone()),
        );
    }
    let cancel = if busy { "Close" } else { "Cancel" };
    let button = Button::new(cancel)
        .disabled(matches!(phase, StepPhase::TurningOffServing))
        .variant(ButtonVariant::Outline)
        .on_press(|w: &mut Window, tx: &mut Tx| {
            w.setup_command(SemanticCommandId::IdentityStepCancel, tx)
        })
        .build(kit)
        .key("identity-setup-cancel")
        .label(cancel)
        .press_on_return();
    let panel = panel
        .child(if focus_accept {
            button
        } else {
            button.autofocus()
        })
        .modal_tx(true, Window::cancel_setup);
    layer.push(
        col()
            .key("identity-setup-layer")
            .role("group")
            .label(heading)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .fill(kit.c.scrim)
            .center()
            .child(panel),
    );
}

#[cfg(test)]
mod tests {
    use shaman_client_model::events::ManagedEvent;
    use shaman_client_runtime::RuntimeRequest;
    use shaman_protocol::{
        IdentityBacking, IdentityBlastRadius, IdentityKindId, IdentityNoticeDismissal,
        IdentityStanding, IdentityUpgradeOffer, LocalIdentityRecordState,
    };

    use super::*;
    use crate::run::own::{OwnAnswer, OwnRequest, ProviderFailure};
    use crate::testing::{
        Opened, asked, find, hand_own, land, opened, press, running, server, text_of,
    };

    type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

    fn settled(rt: &mut rune::Runtime<Window>) {
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn standing_with(
        record: LocalIdentityRecordState,
        upgrade_offer: Option<IdentityUpgradeOffer>,
    ) -> IdentityStanding {
        IdentityStanding {
            review: Some([1; 32]),
            backing: IdentityBacking::None,
            allow_software: None,
            release_build: true,
            blast_radius: IdentityBlastRadius {
                peers: 2,
                remotes: 1,
                relay_logins: 1,
            },
            startup_serving_blocked: None,
            runtime_permanent_failure: None,
            record: Some(record),
            upgrade_offer,
            software_consent: None,
        }
    }

    fn open_remote_access_with(standing: IdentityStanding) -> (Opened, Replies) {
        let mut opened = opened();
        let mut replies = running(&mut opened.rt);
        crate::testing::access_snapshot(&mut opened.rt);
        land(
            &mut opened.rt,
            server(ManagedEvent::IdentityStanding(standing)),
        );
        opened.rt.update(|window, _| {
            window.settings.pose_open();
            window.settings.group = shaman_protocol::settings::SettingGroup::RemoteAccess;
            window.settings.preview_scroll_bottom = true;
        });
        settled(&mut opened.rt);
        let _ = asked(&mut replies);
        (opened, replies)
    }

    #[test]
    fn recovery_scene_reviews_lost_work_and_retires_a_stale_confirmation() {
        let mut opened = opened();
        let rt = &mut opened.rt;
        crate::testing::pose(rt, "settings-identity-recovery");
        settled(rt);
        assert!(find(rt, DIALOG_KEY).is_some());
        let cost = text_of(rt, "identity-review-replacement-cost-explanation");
        assert!(cost.contains("Peer-owned work") && cost.contains("fresh invites"));
        assert!(text_of(rt, "identity-review-current").contains(&"abcd".repeat(16)));
        let mut changed = rt.state.model.identity_standing().unwrap().clone();
        changed.review = Some([7; 32]);
        land(rt, server(ManagedEvent::IdentityStanding(changed)));
        settled(rt);
        assert!(find(rt, DIALOG_KEY).is_none());
    }

    fn working_identity(digit: &str) -> IdentityStanding {
        standing_with(
            LocalIdentityRecordState::Present {
                kind: IdentityKindId::SoftwareMlDsa87,
                storage: "In the login keychain".into(),
                algorithm: "ML-DSA-87".into(),
                fingerprint: digit.repeat(64),
                software_warning: None,
            },
            None,
        )
    }
    fn temporary_failure() -> IdentityStanding {
        let mut reading = standing_with(
            LocalIdentityRecordState::Unreadable {
                detail: "Locked".into(),
            },
            None,
        );
        reading.review = None;
        reading
    }

    #[test]
    fn identity_change_ends_even_submitted_peer_and_relay_reviews_but_a_failed_read_keeps_them() {
        use shaman_client_model::network_sharing::{FleetBulkAction, FleetPairingKey};
        use shaman_protocol::{
            InviteStanding, MadeOffer, PairBackOffers, PeerGrantPreset, SessionTimestamp,
        };
        let mut opened = opened();
        let rt = &mut opened.rt;
        let _replies = running(rt);
        crate::testing::access_snapshot(rt);
        crate::testing::pose(rt, "settings-relay-serving");
        let route = rt.state.model.open().route().unwrap().clone();
        land(
            rt,
            server(ManagedEvent::IdentityStanding(working_identity("a"))),
        );
        let peer = crate::fixtures::peer("Studio", "ab", PeerGrantPreset::Operate.grant());
        land(rt, server(ManagedEvent::Peers(vec![peer.clone()])));
        land(
            rt,
            server(ManagedEvent::InviteStanding(InviteStanding {
                serial: 8,
                ..Default::default()
            })),
        );
        land(
            rt,
            server(ManagedEvent::PairBack(PairBackOffers {
                made: vec![MadeOffer {
                    id: uuid::Uuid::new_v4(),
                    remote: "Studio".into(),
                    made_at: SessionTimestamp::now(),
                    withdrawn: false,
                    held_up: None,
                    grant: None,
                    network_sharing: None,
                }],
                ..Default::default()
            })),
        );
        rt.update(|w, tx| {
            w.open_removal_of_peer(&peer.id, tx);
            w.confirm_peer_removal(tx);
            w.settings.peers.pose_edit(&peer, |_| {});
            w.settings.peers.pose_sharing_review(peer.id.clone(), true);
            w.settings.fleet_sharing.pose_bulk_review(
                [FleetPairingKey::incoming(&peer.fingerprint)],
                FleetBulkAction::EnableSharing,
                true,
            );
        });
        let check = |w: &Window, active: bool| {
            let access = w.model.access_reading();
            assert_eq!(access.invite.serial == 8, active);
            assert_eq!(!access.offers.made.is_empty(), active);
            assert_eq!(access.entries.serving_review.is_some(), active);
            assert_eq!(w.settings.peers.removal.is_some(), active);
            assert_eq!(w.settings.peers.edit().is_some(), active);
            assert_eq!(w.settings.peers.has_input(), active);
            assert_eq!(w.settings.fleet_sharing.has_input(), active);
            assert_eq!(w.model.open().route(), Some(&route));
        };
        check(&rt.state, true);
        land(
            rt,
            server(ManagedEvent::IdentityStanding(temporary_failure())),
        );
        check(&rt.state, true);
        land(
            rt,
            server(ManagedEvent::IdentityStanding(working_identity("b"))),
        );
        check(&rt.state, false);
    }

    #[test]
    fn replacement_clears_login_instructions_and_rejects_their_late_reply() {
        use shaman_client_model::relays::{Answer, LoginAnswer, Outcome};
        use shaman_protocol::{
            RelayLogin, RelayLoginInstructions, RelayLoginOutcome, RelayLoginStanding,
        };
        let mut opened = opened();
        let rt = &mut opened.rt;
        let mut replies = running(rt);
        crate::testing::access_snapshot(rt);
        crate::testing::pose(rt, "settings-relays");
        land(
            rt,
            server(ManagedEvent::IdentityStanding(working_identity("a"))),
        );
        let mut listing = rt.state.model.access_reading().relays.clone().unwrap();
        let login = RelayLogin {
            attempt: uuid::Uuid::new_v4(),
            outcome: RelayLoginOutcome::Pending,
            instructions: Some(RelayLoginInstructions {
                verification_uri: "https://example.org/device".into(),
                user_code: "SAMP-LE42".into(),
            }),
        };
        listing.revision += 1;
        let address = listing.relays[0].address.clone();
        listing.relays[0].login = Some(login.clone());
        land(rt, server(ManagedEvent::Relays(listing.public_progress())));
        settled(rt);
        let key = "relay-login-https://relay.example";
        super::super::tests::scroll_list_to(rt, key);
        press(rt, key);
        let ticket = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::RelayEntries(request)) => Some(request.ticket),
                _ => None,
            })
            .unwrap();
        let reply = Answer {
            ticket,
            outcome: Outcome::Login(Box::new(LoginAnswer {
                address,
                problem: None,
                refreshed: Some(listing.public_progress()),
                result: Ok(RelayLoginStanding::UnderWay { login }),
            })),
        };
        crate::testing::hand(
            rt,
            shaman_client_runtime::RuntimeEvent::RelayEntries(reply.clone()),
        );
        land(
            rt,
            server(ManagedEvent::IdentityStanding(temporary_failure())),
        );
        settled(rt);
        assert_eq!(text_of(rt, "relay-login-code"), "SAMP-LE42");
        land(
            rt,
            server(ManagedEvent::IdentityStanding(working_identity("b"))),
        );
        crate::testing::hand(rt, shaman_client_runtime::RuntimeEvent::RelayEntries(reply));
        settled(rt);
        assert!(find(rt, "relay-login-code").is_none());
        assert!(rt.state.model.access_reading().entries.display().is_none());
    }

    #[test]
    fn late_rotation_cannot_finish_the_next_review() {
        let mut opened = opened();
        let rt = &mut opened.rt;
        let mut replies = running(rt);
        crate::testing::pose(rt, "settings-identity-recovery");
        settled(rt);
        press(rt, DIALOG_CONFIRM_KEY);
        let request_id = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Own(OwnRequest::RotateIdentity { request_id, .. }) => Some(request_id),
                _ => None,
            })
            .unwrap();
        let mut changed = rt.state.model.identity_standing().unwrap().clone();
        changed.review = Some([7; 32]);
        land(rt, server(ManagedEvent::IdentityStanding(changed)));
        rt.update(|w, tx| w.open_identity_upgrade_confirmation(tx));
        hand_own(
            rt,
            OwnAnswer::IdentityRotated {
                request_id,
                result: Ok(()),
            },
        );
        settled(rt);
        assert!(find(rt, DIALOG_KEY).is_some());
        assert!(!rt.state.model.replacement_pending());
    }

    fn fresh_identity() -> (Opened, Replies) {
        let mut standing = standing_with(LocalIdentityRecordState::Absent, None);
        standing.blast_radius = Default::default();
        open_remote_access_with(standing)
    }

    fn requests(replies: &mut Replies) -> Vec<IdentityAsk> {
        asked(replies)
            .into_iter()
            .filter_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::Identity(request)) => Some(request),
                _ => None,
            })
            .collect()
    }

    fn only_request(replies: &mut Replies, expected: IdentityOperation) -> IdentityAsk {
        let [request]: [IdentityAsk; 1] = requests(replies).try_into().unwrap();
        assert_eq!(request.operation, expected);
        request
    }

    fn answer(rt: &mut rune::Runtime<Window>, request: &IdentityAsk, result: IdentityResult) {
        crate::testing::hand(
            rt,
            shaman_client_runtime::RuntimeEvent::Identity(IdentityAnswer {
                id: request.id,
                result,
            }),
        );
        settled(rt);
    }

    fn hybrid_choice() -> IdentityResult {
        IdentityResult::Probed(FirstUseProbeResult::HybridStrongest {
            hybrid: HybridOption {
                title: "Split between the TPM and the credential store".into(),
                hardware_name: "TPM".into(),
            },
            software: Some(SoftwareOption {
                tier: shaman_protocol::SoftwareFallbackTier::System,
                title: "In the credential store alone".into(),
                risk: "Another process could extract this key.".into(),
            }),
            unavailable_summary: None,
            folded_summary: "Hardware checked".into(),
        })
    }

    #[test]
    fn hybrid_is_preselected_and_software_alone_needs_separate_consent() {
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        press(rt, "settings-identity-create");
        let probe = only_request(&mut replies, IdentityOperation::Probe);
        answer(rt, &probe, hybrid_choice());
        let detail = text_of(rt, "identity-setup-detail");
        assert!(
            detail.contains("TPM and the credential store")
                && detail.contains("Both keys must sign")
        );
        assert_eq!(text_of(rt, "identity-setup-accept"), "Use hybrid");
        press(rt, "identity-setup-software");
        settled(rt);
        assert!(text_of(rt, "identity-setup-detail").contains("extract this key"));
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.focused && e.key.as_deref() == Some("identity-setup-cancel"))
        );
        assert!(requests(&mut replies).is_empty());
        press(rt, "identity-setup-cancel");
        settled(rt);
        assert_eq!(text_of(rt, "identity-setup-accept"), "Use hybrid");
        press(rt, "identity-setup-software");
        settled(rt);
        press(rt, "identity-setup-accept");
        only_request(
            &mut replies,
            IdentityOperation::Prepare(FirstUseTarget::Software(
                shaman_protocol::SoftwareFallbackTier::System,
            )),
        );
    }

    #[test]
    fn changed_serving_is_reviewed_on_retry_and_turning_it_off_waits_for_confirmation() {
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        press(rt, "settings-identity-create");
        let probe = only_request(&mut replies, IdentityOperation::Probe);
        answer(rt, &probe, hybrid_choice());
        press(rt, "identity-setup-accept");
        let prepare = only_request(
            &mut replies,
            IdentityOperation::Prepare(FirstUseTarget::Hybrid),
        );
        assert!(!prepare.serving);
        land(
            rt,
            crate::testing::settings_as(|s| s.serving.enabled = true),
        );
        answer(
            rt,
            &prepare,
            IdentityResult::Failed {
                cause: "Serving preferences changed.".into(),
                remediation: "Review serving.".into(),
            },
        );
        press(rt, "identity-setup-accept");
        settled(rt);
        assert!(text_of(rt, "identity-setup-detail").contains("resume serving"));
        assert!(requests(&mut replies).is_empty());
        press(rt, "identity-setup-turn-off");
        let off = only_request(&mut replies, IdentityOperation::TurnOffServing);
        answer(rt, &off, IdentityResult::ServingOff);
        let probe = only_request(&mut replies, IdentityOperation::Probe);
        assert!(!probe.serving);
        answer(rt, &probe, hybrid_choice());
        press(rt, "identity-setup-accept");
        assert!(
            !only_request(
                &mut replies,
                IdentityOperation::Prepare(FirstUseTarget::Hybrid)
            )
            .serving
        );
    }

    #[test]
    fn retry_after_transient_or_permission_failure_never_selects_software() {
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        press(rt, "settings-identity-create");
        let mut probe = only_request(&mut replies, IdentityOperation::Probe);
        for cause in ["TPM temporarily unavailable", "Permission denied"] {
            answer(
                rt,
                &probe,
                IdentityResult::Probed(FirstUseProbeResult::Blocked {
                    cause: cause.into(),
                    remediation: "Check access and retry.".into(),
                    folded_summary: "Hardware blocked".into(),
                }),
            );
            let detail = text_of(rt, "identity-setup-detail");
            assert!(detail.contains(cause) && detail.contains("Check access"));
            assert!(find(rt, "identity-setup-software").is_none());
            assert!(requests(&mut replies).is_empty());
            press(rt, "identity-setup-accept");
            let next = only_request(&mut replies, IdentityOperation::Probe);
            assert_ne!(next.id, probe.id);
            probe = next;
        }
    }

    #[test]
    fn closing_after_creation_starts_keeps_the_identity_without_reopening_or_enabling_serving() {
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        rt.update(|w, _| w.start_identity(IdentityUse::EnableServing));
        settled(rt);
        let probe = only_request(&mut replies, IdentityOperation::Probe);
        answer(rt, &probe, hybrid_choice());
        press(rt, "identity-setup-accept");
        let prepare = only_request(
            &mut replies,
            IdentityOperation::Prepare(FirstUseTarget::Hybrid),
        );
        settled(rt);
        assert_eq!(text_of(rt, "identity-setup-cancel"), "Close");
        press(rt, "identity-setup-cancel");
        answer(
            rt,
            &prepare,
            IdentityResult::Ready("Split between two stores".into()),
        );
        let saved = standing_with(
            LocalIdentityRecordState::Present {
                kind: IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
                storage: "Split between two stores".into(),
                algorithm: "P-256 with ML-DSA-65".into(),
                fingerprint: "ab".repeat(32),
                software_warning: None,
            },
            None,
        );
        land(rt, server(ManagedEvent::IdentityStanding(saved)));
        settled(rt);
        assert!(find(rt, "identity-setup").is_none());
        assert!(text_of(rt, STATUS_KEY).contains("Split between two stores"));
        assert!(!asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::MutateSetting { .. } | RuntimeRequest::Identity(_))
        )));
    }

    #[test]
    fn a_saved_key_that_refuses_renewal_offers_recovery_before_retrying() {
        use shaman_client_model::relays::{Answer, LoginAnswer, Operation, Outcome};
        let (mut opened, mut replies) = open_remote_access_with(standing_with(
            LocalIdentityRecordState::Unreadable {
                detail: "Locked".into(),
            },
            None,
        ));
        let rt = &mut opened.rt;
        crate::testing::pose(rt, "settings-relays");
        settled(rt);
        let key = "relay-login-https://relay.example";
        super::super::tests::scroll_list_to(rt, key);
        press(rt, key);
        let request = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::RelayEntries(request)) => Some(request),
                _ => None,
            })
            .unwrap();
        assert!(matches!(
            request.operation,
            Operation::Login { afresh: true, .. }
        ));
        let reply = Answer {
            ticket: request.ticket,
            outcome: Outcome::Login(Box::new(LoginAnswer {
                address: "https://relay.example".into(),
                problem: Some(Box::new(shaman_protocol::IdentityKeyProblem {
                    disposition: shaman_protocol::IdentityProblemDisposition::FixableUnlock,
                    hardware_backend: None,
                    cause: "Key store is locked.".into(),
                    remediation: "Unlock it and retry.".into(),
                    blast_radius: None,
                })),
                refreshed: None,
                result: Err("Login refused".into()),
            })),
        };
        crate::testing::hand(
            rt,
            shaman_client_runtime::RuntimeEvent::RelayEntries(reply.clone()),
        );
        settled(rt);
        let detail = text_of(rt, "identity-setup-detail");
        assert!(detail.contains("Key store is locked") && detail.contains("Unlock it"));
        assert!(requests(&mut replies).is_empty());
        press(rt, "identity-setup-accept");
        let probe = only_request(&mut replies, IdentityOperation::Probe);
        answer(rt, &probe, IdentityResult::Ready("Unlocked".into()));
        let sent = asked(&mut replies);
        assert!(sent.iter().any(|ask| matches!(ask,
            Ask::Runtime(RuntimeRequest::RelayEntries(next)) if next.operation == request.operation)));
        crate::testing::hand(rt, shaman_client_runtime::RuntimeEvent::RelayEntries(reply));
        assert!(!rt.state.model.identity_step.is_open());
    }

    #[test]
    fn add_and_login_advances_once_to_identity_then_only_to_login() {
        use shaman_client_model::relays::{Answer, Operation, Outcome};
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        let address = "https://west.example";
        let mut list = shaman_protocol::RelayListing {
            instance: uuid::Uuid::nil(),
            revision: 1,
            relays: vec![],
        };
        land(rt, server(ManagedEvent::Relays(list.clone())));
        rt.update(|w, _| w.settings.relay_input = rune::TextEdit::new("https://west.example/"));
        settled(rt);
        super::super::tests::scroll_list_to(rt, "relay-entry-add-login");
        press(rt, "relay-entry-add-login");
        let ticket = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::RelayEntries(request))
                    if request.operation == Operation::Add(address.into()) =>
                {
                    Some(request.ticket)
                }
                _ => None,
            })
            .unwrap();
        assert!(!rt.state.model.identity_step.is_open());
        list.revision += 1;
        let entry = shaman_protocol::Relay {
            address: address.into(),
            state: shaman_protocol::RelayState::LoginNeeded,
            unreachable: None,
            account: None,
            login: None,
            serve_through: false,
            login_needed_notice: None,
            pinned_in: None,
        };
        list.relays.push(entry.clone());
        crate::testing::hand(
            rt,
            shaman_client_runtime::RuntimeEvent::RelayEntries(Answer {
                ticket,
                outcome: Outcome::Added(Ok(Box::new(entry)), Some(list)),
            }),
        );
        let probe = only_request(&mut replies, IdentityOperation::Probe);
        for expected in [1, 0] {
            answer(rt, &probe, IdentityResult::Ready("In hardware".into()));
            let sent = asked(&mut replies);
            assert!(
                !sent
                    .iter()
                    .any(|a| matches!(a, Ask::Runtime(RuntimeRequest::MutateSetting { .. })))
            );
            let logins = sent.into_iter().filter(|ask| {
                matches!(ask, Ask::Runtime(RuntimeRequest::RelayEntries(request))
                    if matches!(&request.operation, Operation::Login {
                        address: target, afresh: false, revision: 2
                    } if target == address))
            });
            assert_eq!(logins.count(), expected);
        }
    }

    #[test]
    fn enabling_serving_waits_for_identity_and_resumes_only_once() {
        let mut standing = standing_with(LocalIdentityRecordState::Absent, None);
        standing.blast_radius = Default::default();
        let (mut opened, mut replies) = open_remote_access_with(standing);
        let rt = &mut opened.rt;
        rt.update(|window, _| {
            let descriptor = shaman_protocol::settings::SCHEMA
                .iter()
                .find(|d| d.key == "serving.enabled")
                .unwrap();
            window.apply_descriptor_mutation(
                descriptor,
                SettingMutation::ServingEnabled { value: Some(true) },
            );
        });
        let id = rt.state.model.identity_step.id().unwrap();
        let sent = asked(&mut replies);
        assert!(
            sent.iter()
                .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::Identity(_))))
        );
        assert!(
            !sent
                .iter()
                .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::MutateSetting { .. })))
        );
        for expected in [1, 0] {
            crate::testing::hand(
                rt,
                shaman_client_runtime::RuntimeEvent::Identity(IdentityAnswer {
                    id,
                    result: IdentityResult::Ready("In hardware".into()),
                }),
            );
            assert!(requests(&mut replies).is_empty());
            if expected == 1 {
                settled(rt);
                assert!(text_of(rt, "identity-setup-detail").contains("VPN"));
                press(rt, "identity-setup-accept");
                assert!(matches!(
                    requests(&mut replies).as_slice(),
                    [IdentityAsk {
                        operation: IdentityOperation::Activate(_),
                        ..
                    }]
                ));
            }
        }
    }

    #[test]
    fn interactive_receiver_prepares_an_absent_identity_before_starting() {
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        rt.update(|w, _| {
            let _ = w.model.apply(crate::fixtures::settings_event(|s| {
                s.interactive_pairing = true
            }));
            crate::invite::pose_discovery(w, false);
        });
        settled(rt);
        press(rt, "interactive-receive-https://home.example");
        settled(rt);
        assert!(find(rt, "identity-setup").is_some());
        only_request(&mut replies, IdentityOperation::Probe);
        assert!(rt.state.interactive.is_none());
        press(rt, "identity-setup-cancel");
        assert!(rt.state.interactive_setup.is_none());
    }
    #[test]
    fn invite_verification_prepares_an_absent_identity_from_settings() {
        let (mut opened, mut replies) = fresh_identity();
        let rt = &mut opened.rt;
        rt.update(|w, _| {
            w.model.review_raw(&crate::invite::example());
            w.present_invite();
        });
        settled(rt);
        press(rt, "invite-connect.confirm-0");
        settled(rt);
        assert!(find(rt, "identity-setup").is_some());
        only_request(&mut replies, IdentityOperation::Probe);
        press(rt, "identity-setup-cancel");
        assert!(!rt.state.model.verification_open());
    }
    #[test]
    fn standalone_creation_is_explicit_and_cancel_discards_late_hardware_results() {
        let mut standing = standing_with(LocalIdentityRecordState::Absent, None);
        standing.blast_radius = Default::default();
        let (mut opened, mut replies) = open_remote_access_with(standing);
        let rt = &mut opened.rt;
        assert!(find(rt, "identity-setup").is_none());
        press(rt, "settings-identity-create");
        settled(rt);
        let id = rt.state.model.identity_step.id().unwrap();
        assert!(asked(&mut replies).iter().any(|ask| matches!(ask,Ask::Runtime(RuntimeRequest::Identity(ask)) if ask.id==id && ask.operation==IdentityOperation::Probe)));
        press(rt, "identity-setup-cancel");
        crate::testing::hand(
            rt,
            shaman_client_runtime::RuntimeEvent::Identity(IdentityAnswer {
                id,
                result: IdentityResult::Probed(FirstUseProbeResult::HardwareReady {
                    target: FirstUseTarget::HardwareMlDsa87,
                    storage_label: "hardware".into(),
                    folded_summary: "Checked".into(),
                }),
            }),
        );
        settled(rt);
        assert!(find(rt, "identity-setup").is_none());
        assert!(
            !asked(&mut replies)
                .iter()
                .any(|a| matches!(a, Ask::Runtime(RuntimeRequest::Identity(_))))
        );
    }
    #[test]
    fn desktop_settings_shows_hybrid_without_warning_and_copies_full_64_hex_fingerprint() {
        let full_fp = "0123456789abcdef".repeat(4);
        let (mut opened, _replies) = open_remote_access_with(standing_with(
            LocalIdentityRecordState::Present {
                kind: IdentityKindId::HybridMlDsa65EcdsaP256Sha512,
                storage: "Split between the TPM and Windows credential store".to_owned(),
                algorithm: "P-256 with ML-DSA-65".to_owned(),
                fingerprint: full_fp.clone(),
                software_warning: None,
            },
            None,
        ));
        assert_eq!(
            text_of(&opened.rt, STATUS_KEY),
            "Split between the TPM and Windows credential store (P-256 with ML-DSA-65)"
        );
        assert!(find(&opened.rt, WARNING_KEY).is_none());
        assert_eq!(text_of(&opened.rt, FINGERPRINT_KEY), full_fp);

        // Press Copy -> copies full 64-hex fingerprint!
        press(&mut opened.rt, COPY_FINGERPRINT_KEY);
        settled(&mut opened.rt);
        assert_eq!(text_of(&opened.rt, COPY_FINGERPRINT_KEY), "Copied");
        assert!(opened.rt.state.settings.identity.copied);
    }

    #[test]
    fn desktop_settings_distinguishes_absent_unreadable_unusable_and_unsupported_with_no_chooser() {
        for (record, expected_substr) in [
            (LocalIdentityRecordState::Absent, "No identity created yet"),
            (
                LocalIdentityRecordState::Unreadable {
                    detail: "corrupt marker".to_owned(),
                },
                "Saved identity record cannot be read",
            ),
            (
                LocalIdentityRecordState::Unusable {
                    storage: Some("In the Secure Enclave".to_owned()),
                    algorithm: Some("ML-DSA-87".to_owned()),
                    fingerprint: Some("ab".repeat(32)),
                    detail: "hardware refused key".to_owned(),
                },
                "cannot be used",
            ),
            (
                LocalIdentityRecordState::Unsupported {
                    fingerprint: None,
                    message: "Update Shaman on this machine to recognise this identity.".to_owned(),
                },
                "Update Shaman on this machine to recognise this identity.",
            ),
        ] {
            let (opened, _replies) = open_remote_access_with(standing_with(record, None));
            let text = text_of(&opened.rt, STATUS_KEY);
            assert!(text.contains(expected_substr), "got {text:?}");
            // Opening settings must NEVER emit any hardware probe or first-use chooser request!
            assert!(find(&opened.rt, WARNING_KEY).is_none());
        }
    }

    #[test]
    fn desktop_settings_warns_only_software_dismisses_upgrade_and_preserves_state_on_failed_replace()
     {
        let full_fp = "fedcba9876543210".repeat(4);
        let (mut opened, mut replies) = open_remote_access_with(standing_with(
            LocalIdentityRecordState::Present {
                kind: IdentityKindId::SoftwareMlDsa87,
                storage: "In the login keychain alone".to_owned(),
                algorithm: "ML-DSA-87".to_owned(),
                fingerprint: full_fp.clone(),
                software_warning: Some(
                    "Keys kept in the login keychain alone may be extracted.".to_owned(),
                ),
            },
            Some(IdentityUpgradeOffer {
                current_fingerprint: full_fp.clone(),
                best_available: IdentityKindId::HardwareMlDsa87,
                target_label: "in the Secure Enclave (ML-DSA-87)".to_owned(),
                cli_command: "shaman server identity rotate --yes".to_owned(),
                dismissed: false,
            }),
        ));
        assert!(find(&opened.rt, WARNING_KEY).is_some());

        // Dismiss sends per-(fingerprint, best_available) dismissal.
        press(&mut opened.rt, DISMISS_UPGRADE_KEY);
        settled(&mut opened.rt);
        let asks = asked(&mut replies);
        assert!(asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::DismissIdentitySoftwareNotice(
                IdentityNoticeDismissal {
                    fingerprint,
                    best_available: Some(IdentityKindId::HardwareMlDsa87),
                }
            )) if fingerprint == &full_fp
        )));

        // Open guarded upgrade confirmation, verify Ctrl+Tab cannot cycle settings tabs beneath it,
        // confirm, and fail -> dialog reports error and leaves state intact.
        press(&mut opened.rt, UPGRADE_BUTTON_KEY);
        settled(&mut opened.rt);
        assert!(find(&opened.rt, DIALOG_KEY).is_some());
        assert_eq!(
            opened.rt.state.settings.group,
            shaman_protocol::settings::SettingGroup::RemoteAccess
        );
        opened.rt.key(rune::KeyEvent {
            key: rune::Key::Tab,
            mods: rune::Mods {
                ctrl: true,
                ..rune::Mods::default()
            },
        });
        settled(&mut opened.rt);
        assert_eq!(
            opened.rt.state.settings.group,
            shaman_protocol::settings::SettingGroup::RemoteAccess,
            "Ctrl+Tab must not switch settings tabs beneath an open upgrade confirmation dialog"
        );
        assert!(find(&opened.rt, DIALOG_KEY).is_some());

        press(&mut opened.rt, DIALOG_CONFIRM_KEY);
        settled(&mut opened.rt);

        let asks = asked(&mut replies);
        let request_id = asks
            .iter()
            .find_map(|ask| match ask {
                Ask::Own(OwnRequest::RotateIdentity { request_id, .. }) => Some(*request_id),
                _ => None,
            })
            .expect("asked server to rotate identity");

        hand_own(
            &mut opened.rt,
            OwnAnswer::IdentityRotated {
                request_id,
                result: Err(ProviderFailure {
                    kind: None,
                    message: "Secure Enclave busy.".to_owned(),
                }),
            },
        );
        settled(&mut opened.rt);
        let err = text_of(&opened.rt, DIALOG_ERROR_KEY);
        assert!(err.contains("Secure Enclave busy."), "{err}");
        assert!(err.contains("Check the current identity"), "{err}");
        assert_eq!(text_of(&opened.rt, FINGERPRINT_KEY), full_fp);
    }
}
