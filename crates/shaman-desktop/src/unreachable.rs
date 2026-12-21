//! Unreachable Remote presentation and refusal helpers shared across the desktop window's surfaces (spec E14).
//!
//! Business rules, grace timers, retry state, slash-command matching, and refusal/reason sentences live in
//! `shaman-client-model` (ADR-0084); this module renders the standing composer line and in-dialog banner from those
//! readings and delegates refusal checks to the model.

use rune::{El, LiveRegion, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::client::{AvailabilityContext, CommandAvailability};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::connection::{
    unreachable_reason_actionable_in_full, unreachable_reason_brief,
};
use shaman_protocol::{InterruptionPhase, UnreachableReason};

use crate::theme;
use crate::window::Window;
use shaman_client_model::relays::RecoveryAction;

#[cfg(test)]
mod tests;

/// Badge drawn in the band after an Unreachable Remote's name (on the Landing and in an open Session).
pub(crate) const UNREACHABLE: &str = "unreachable";

/// Action button label for retrying an Unreachable Remote.
#[cfg(test)]
pub(crate) const TRY_AGAIN: &str = "Try again";

/// Action button label while an explicit retry attempt is in flight.
pub(crate) const TRYING: &str = "Trying…";

/// Second line drawn on the Sidebar's `[unreachable]` row when a Relay needs a login.
pub(crate) const LOGIN_NEEDED: &str = "login needed";

/// Element keys for the standing unreachable composer line.
pub(crate) const UNREACHABLE_LINE_KEY: &str = "unreachable-line";
pub(crate) const UNREACHABLE_LINE_TEXT_KEY: &str = "unreachable-line-text";
pub(crate) const UNREACHABLE_ACTION_KEY: &str = "unreachable-action";
pub(crate) const UNREACHABLE_DETAIL_KEY: &str = "unreachable-reason-detail";

/// One-line summary of an Unreachable Remote: `"studio is unreachable"` or `"studio is unreachable · <brief>"`.
pub(crate) fn summary_text(name: &str, reason: Option<&UnreachableReason>) -> String {
    match reason {
        None | Some(UnreachableReason::Unknown) => format!("{name} is unreachable"),
        Some(reason) => format!(
            "{name} is unreachable · {}",
            unreachable_reason_brief(reason)
        ),
    }
}

/// Static muted dot drawn in place of an animated `Spinner` when a working Turn or Subagent bar is stilled by an
/// Unreachable Remote.
pub(crate) fn stilled_dot(diameter: f32, kit: &Kit) -> El {
    row().w(14.0).justify_center().a11y_hidden().child(
        el().size(diameter, diameter)
            .radius(diameter / 2.0)
            .fill(kit.c.icon_muted),
    )
}

/// Shared data extracted once for both [`composer_banner`] and [`dialog_banner`].
struct BannerReading {
    origin: shaman_protocol::Outlook,
    summary: String,
    detail: Option<String>,
    action: RecoveryAction,
    retrying: bool,
}

/// Banner reading for the Origin the open Session lives on, else the Outlook (the model's `open_origin`): a remote
/// Subagent opened inside a tree spanning Servers is on another Server than the Outlook faces, and its banner, and the
/// retry it shows under way, are that Server's.
fn banner_reading(window: &Window) -> Option<BannerReading> {
    banner_reading_for_origin(window, window.model.open_origin())
}

/// Banner reading for an arbitrary `origin` (used by dialogs targeting a
/// Session or Workspace on a Remote other than the current Outlook, e.g. from
/// an Everywhere listing).
fn banner_reading_for_origin(
    window: &Window,
    origin: &shaman_protocol::Outlook,
) -> Option<BannerReading> {
    let phase = window.model.connection().interruption_phase(origin);
    if phase == InterruptionPhase::RefreshingSession {
        return Some(BannerReading {
            origin: origin.clone(),
            summary: phase
                .banner_label()
                .unwrap_or("Refreshing session")
                .to_owned(),
            detail: None,
            action: RecoveryAction::Retry,
            retrying: window.model.is_origin_retrying(origin),
        });
    }
    let name = origin.remote_name()?;
    match phase {
        InterruptionPhase::Connected
        | InterruptionPhase::SilentStale
        | InterruptionPhase::RefreshingSession => None,
        InterruptionPhase::Reconnecting => Some(BannerReading {
            origin: origin.clone(),
            summary: format!(
                "{name} · {}",
                phase.banner_label().unwrap_or("Reconnecting")
            ),
            detail: None,
            action: RecoveryAction::Retry,
            retrying: window.model.is_origin_retrying(origin),
        }),
        InterruptionPhase::Unreachable => {
            window.model.connection().presented_recovery(origin)?;
            let reason = window.model.recovery_reason(origin);
            let retrying = window.model.is_origin_retrying(origin);
            let action = window.interruption_action(origin);
            let (summary, detail) = match &action {
                RecoveryAction::PairAgain => (
                    format!("{name} · Pairing ended"),
                    Some("Use a fresh invite from this machine.".into()),
                ),
                RecoveryAction::Details {
                    summary,
                    explanation,
                } => (
                    format!("{name} · {summary}"),
                    Some((*explanation).to_owned()),
                ),
                _ => (
                    summary_text(name, reason),
                    reason.and_then(unreachable_reason_actionable_in_full),
                ),
            };
            Some(BannerReading {
                origin: origin.clone(),
                summary,
                detail,
                action,
                retrying,
            })
        }
    }
}

/// The standing unreachable line over the composer or the Subagent bar (when the Remote the open Session lives on, else
/// the Outlook's, is Unreachable past its 1-second grace, or revealed immediately by a refused act inside the grace): `studio is unreachable · Try again` (or with the brief
/// reason in between, or `"Log in to reconnect"` when a Relay needs a login), plus the TUI's full sentence wrapped
/// beneath for the three actionable reasons. No attempt count and no countdown.
pub(crate) fn composer_banner(window: &Window, kit: &Kit) -> Option<El> {
    let reading = banner_reading(window)?;
    let action = action_button(
        UNREACHABLE_ACTION_KEY,
        reading.origin.clone(),
        reading.action.clone(),
        reading.retrying,
        kit,
    );

    let head = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .wrap()
        .child(
            text(reading.summary)
                .key(UNREACHABLE_LINE_TEXT_KEY)
                .font(kit.ty.small_medium)
                .color(theme::role(
                    kit,
                    shaman_client_model::status::StatusRole::Warning,
                )),
        )
        .child(
            text("·")
                .font(kit.ty.small)
                .color(kit.c.text_faint)
                .a11y_hidden(),
        )
        .child(action);
    let mut head = head;
    if let Some(name) = reading.origin.remote_name().map(str::to_owned)
        && !matches!(reading.action, RecoveryAction::Details { .. })
        && window.model.remotes().named(&name).is_some()
    {
        head = head.child(details_button(name, "composer", kit));
    }

    let Some(detail) = reading.detail else {
        head = head
            .key(UNREACHABLE_LINE_KEY)
            .role("status")
            .live_region(LiveRegion::Polite);
        return Some(head);
    };

    Some(
        col()
            .key(UNREACHABLE_LINE_KEY)
            .role("status")
            .live_region(LiveRegion::Polite)
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .child(head)
            .child(
                text(detail)
                    .key(UNREACHABLE_DETAIL_KEY)
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .wrap()
                    .min_w(0.0),
            ),
    )
}

/// Inline unreachable notice drawn inside an open modal dialog (Workspace Picker, Worktree Selector, Directory
/// Browser, or future pickers) when the Outlook's Remote stops answering while the dialog stands open.
pub(crate) fn dialog_banner(window: &Window, dialog_prefix: &str, kit: &Kit) -> Option<El> {
    dialog_banner_for_origin(window, window.model.outlook(), dialog_prefix, kit)
}

/// Inline unreachable notice drawn inside an open modal dialog targeting `origin` when `origin` stops answering.
pub(crate) fn dialog_banner_for_origin(
    window: &Window,
    origin: &shaman_protocol::Outlook,
    dialog_prefix: &str,
    kit: &Kit,
) -> Option<El> {
    let reading = banner_reading_for_origin(window, origin)?;
    let action = action_button(
        format!("{dialog_prefix}-unreachable-action"),
        reading.origin.clone(),
        reading.action.clone(),
        reading.retrying,
        kit,
    );

    let head = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(reading.summary)
                .key(format!("{dialog_prefix}-unreachable-text"))
                .font(kit.ty.small_medium)
                .color(theme::role(
                    kit,
                    shaman_client_model::status::StatusRole::Warning,
                ))
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(action);
    let mut head = head;
    if let Some(name) = reading.origin.remote_name().map(str::to_owned)
        && !matches!(reading.action, RecoveryAction::Details { .. })
        && window.model.remotes().named(&name).is_some()
    {
        head = head.child(details_button(name, dialog_prefix, kit));
    }

    let mut banner = col()
        .key(format!("{dialog_prefix}-unreachable"))
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(8.0)
        .gap(4.0)
        .fill(kit.c.warning.bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], kit.c.border_base)
        .child(head);
    if let Some(detail) = reading.detail {
        banner = banner.child(
            text(detail)
                .key(format!("{dialog_prefix}-unreachable-detail"))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap()
                .min_w(0.0),
        );
    }
    Some(banner)
}

/// The action button on the unreachable line or dialog banner: `"Log in to reconnect"` when a Relay needs a login,
/// `"Trying…"` (disabled) while an explicit retry is in flight, or `"Try again"`.
fn action_button(
    key: impl Into<String>,
    origin: shaman_protocol::Outlook,
    action: RecoveryAction,
    retrying: bool,
    kit: &Kit,
) -> El {
    let busy = retrying && action == RecoveryAction::Retry;
    let label = if busy { TRYING } else { action.label() };
    Button::new(label)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .disabled(busy)
        .on_press(move |w: &mut Window, tx: &mut Tx| w.recover_origin(tx, &origin))
        .build(kit)
        .key(key.into())
        .label(label)
        .press_on_return()
        .preserve_focus_on_press(true)
}

impl Window {
    pub(crate) fn recover_origin(&mut self, tx: &mut Tx, origin: &shaman_protocol::Outlook) {
        self.sidebar.unreachable_menu = None;
        match self.interruption_action(origin) {
            RecoveryAction::Relay { address, remedy } => {
                self.open_relay_remedy(tx, &address, remedy)
            }
            RecoveryAction::Details { .. } => {
                if let Some(name) = origin.remote_name() {
                    self.show_recovery_details(name, tx);
                }
            }
            RecoveryAction::PairAgain => {
                if let Some(remote) = origin
                    .remote_name()
                    .and_then(|name| self.model.remotes().named(name))
                {
                    self.begin_pairing(
                        Some(remote.fingerprint.clone()),
                        crate::invite::Opener::Surface(self.model.key_surface()),
                        tx,
                    );
                }
            }
            RecoveryAction::Retry => {
                if !self.model.is_origin_retrying(origin) {
                    self.retry_unreachable_origin(origin.clone());
                }
            }
        }
    }

    /// Retries the current Outlook's Unreachable Remote immediately (`"Try again"` or `⌘R` / `Ctrl+R`), or says why
    /// the command is unavailable on the composer line.
    pub(crate) fn retry_unreachable_outlook(&mut self, tx: &mut Tx) {
        if let CommandAvailability::Unavailable(reason) = self.model.command_availability(
            SemanticCommandId::RemoteRetry,
            &AvailabilityContext::for_desktop(),
        ) {
            self.model.say(reason);
            return;
        }
        let Some(origin) = self.model.remote_retry_origin() else {
            return;
        };
        self.recover_origin(tx, &origin);
    }

    /// Refuses an act on a Session or Workspace of `origin` when `origin` is an Unreachable Remote, or one that does not
    /// let this side operate Sessions, saying why on the composer line.
    pub(crate) fn refuse_act_on(&mut self, origin: &shaman_protocol::Outlook) -> bool {
        self.refuse_origin_if_unreachable(origin) || self.model.refuse_act_on(origin)
    }

    /// Refuses an act bound for `origin` when `origin` is an Unreachable Remote, ending any remaining 1-second grace
    /// and saying why on the composer line.
    pub(crate) fn refuse_origin_if_unreachable(
        &mut self,
        origin: &shaman_protocol::Outlook,
    ) -> bool {
        if !crate::sessions::is_origin_unreachable(self, origin) {
            return false;
        }
        self.model.present_recovery_now(origin);
        if let Some(refusal) = self.model.connection().unreachable_refusal(origin) {
            self.model.say(refusal);
        } else if let Some(name) = origin.remote_name() {
            self.model.say(format!("{name} is unreachable"));
        }
        true
    }

    /// Refuses an act bound for the current Outlook when it is an Unreachable Remote.
    pub(crate) fn refuse_outlook_if_unreachable(&mut self) -> bool {
        self.model.refuse_outlook_if_unreachable().is_some()
    }

    /// Refuses an act bound for the open Session when its Origin is an Unreachable Remote.
    pub(crate) fn refuse_open_session_if_unreachable(&mut self) -> bool {
        self.model.refuse_open_session_if_unreachable().is_some()
    }

    /// Refuses a Semantic Command offered to the desktop app whose reach is [`SemanticReach::Origin`] when the current
    /// Outlook is Unreachable.
    pub(crate) fn refuse_command_if_unreachable(&mut self, id: SemanticCommandId) -> bool {
        self.model
            .refuse_command_if_unreachable(id, shaman_protocol::ClientKind::Desktop)
            .is_some()
    }

    /// Refuses dropping or pasting a picture when the target Origin is an Unreachable Remote, ending any remaining
    /// 1-second grace and returning the veil's refusal words.
    pub(crate) fn refuse_picture_if_unreachable(&mut self) -> Option<String> {
        self.model.refuse_picture_if_unreachable()
    }
}

fn details_button(name: String, prefix: &str, kit: &Kit) -> El {
    let key = format!("{prefix}-recovery-details-{name}");
    Button::new("Connection details")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.show_recovery_details(&name, tx);
        })
        .build(kit)
        .key(key)
}
