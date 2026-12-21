//! What the window shows of a Remote that does not let this side do everything there: the quiet tag after its name, the
//! line standing in the composer's place where nothing may be sent, and the banner over a composer whose Session runs
//! past this side's limit.
//!
//! What is allowed, every sentence said of it and what may not be done meanwhile are the model's
//! (`shaman_client_model::remote_access`, and `ClientModel`'s `access_on`); here is how the window says them, and the
//! rest of the window's surfaces ask the model where they stand. Nothing here says anything of a Remote that limits
//! nothing, or of this machine's own Server.

use rune::{El, LiveRegion, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::keys::FocusedSurface;
use shaman_client_model::status::StatusRole;
use shaman_protocol::Outlook;

use crate::theme;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// What opens the Model Picker from the banner, for a posture other than the one it offers.
pub(crate) const CHOOSE_POSTURE: &str = "Choose posture…";

pub(crate) const TAG_KEY: &str = "band-access";
pub(crate) const BAR_KEY: &str = "access-bar";
pub(crate) const BAR_TEXT_KEY: &str = "access-bar-text";
pub(crate) const STALE_KEY: &str = "access-stale";
pub(crate) const ABOVE_KEY: &str = "above-ceiling";
pub(crate) const ABOVE_TEXT_KEY: &str = "above-ceiling-text";
pub(crate) const LOWER_KEY: &str = "above-ceiling-lower";
pub(crate) const CHOOSE_KEY: &str = "above-ceiling-choose";

/// The quiet tag the band wears after the name of the Remote `origin`, where that limits this side.
pub(crate) fn tag(window: &Window, origin: &Outlook, kit: &Kit) -> Option<El> {
    let tag = window.model.access_on(origin).tag()?;
    Some(pill(tag, kit).key(TAG_KEY))
}

/// `said` in a thin outline, as quiet as a reading of access stands beside a name.
pub(crate) fn pill(said: String, kit: &Kit) -> El {
    row()
        .label(said.clone())
        .px(5.0)
        .py(1.0)
        .center_y()
        .radius(kit.radius.sm)
        .border(1.0, kit.c.border_base)
        .child(
            text(said)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .nowrap()
                .a11y_hidden(),
        )
}

/// What stands in the composer's place where nothing may be sent: one line saying why. The draft waits beneath it,
/// and is there again once something may. It takes the keys as the composer would, so the Transcript still pages.
pub(crate) fn bar(window: &Window, kit: &Kit) -> Option<El> {
    let why = window.model.why_no_composer()?;
    let c = &kit.c;
    Some(
        row()
            .key(BAR_KEY)
            .role("group")
            .label(why.clone())
            .focusable(true)
            .w_full()
            .min_w(0.0)
            .min_h(44.0)
            .px(14.0)
            .py(10.0)
            .gap(10.0)
            .center_y()
            .radius(kit.radius.lg)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .on_focus_within_change(|window: &mut Window, within: bool, _| {
                if within {
                    window.surface_entered_from_view(FocusedSurface::Main);
                }
            })
            .on_key(crate::subagent::handle_reading_key)
            .child(
                rune::icon(kit.glyph.lock, 14.0)
                    .key("access-lock")
                    .a11y_hidden()
                    .color(c.icon_muted),
            )
            .child(
                text(why)
                    .key(BAR_TEXT_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            )
            .child(
                Button::new("Paste invite")
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window, tx: &mut Tx| {
                        w.invite_action(
                            shaman_client_model::commands::SemanticCommandId::PairOpen,
                            0,
                            tx,
                        )
                    })
                    .build(kit)
                    .key("access-paste-invite")
                    .label("Paste invite"),
            ),
    )
}

/// What stands over a Subagent's bar where its Transcript is kept up to date no more.
pub(crate) fn stale_line(window: &Window, kit: &Kit) -> Option<El> {
    Some(
        text(window.model.transcript_is_stale()?)
            .key(STALE_KEY)
            .role("status")
            .live_region(LiveRegion::Polite)
            .font(kit.ty.small_medium)
            .color(theme::role(kit, StatusRole::Warning))
            .wrap(),
    )
}

/// What stands over the composer of a Session running past this side's limit, which takes nothing until it is brought
/// down: why, one press that brings it down, and the way to any other posture allowed.
pub(crate) fn above_ceiling(window: &Window, kit: &Kit) -> Option<El> {
    let above = window.model.open_above_ceiling()?;
    let c = &kit.c;
    let asking = above.lower.is_some() && window.model.lower_posture_request().is_none();
    let lower = above.lower.map(|lower| {
        Button::new(lower.label)
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .disabled(asking)
            .on_press(Window::lower_to_ceiling)
            .build(kit)
            .key(LOWER_KEY)
            .preserve_focus_on_press(true)
    });
    let choose = Button::new(CHOOSE_POSTURE)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .on_press(Window::open_model_picker)
        .build(kit)
        .key(CHOOSE_KEY)
        .preserve_focus_on_press(true);
    Some(
        col()
            .key(ABOVE_KEY)
            .role("status")
            .live_region(LiveRegion::Polite)
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(10.0)
            .gap(8.0)
            .radius(kit.radius.lg)
            .fill(c.warning.bg)
            .border(1.0, c.border_base)
            .child(
                text(above.words)
                    .key(ABOVE_TEXT_KEY)
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .wrap()
                    .children(lower)
                    .child(choose)
                    .child(el().grow(1.0)),
            ),
    )
}

/// One quiet line inside a dialog, saying why part of it is not offered.
pub(crate) fn note(key: impl Into<String>, why: String, kit: &Kit) -> El {
    text(why)
        .key(key)
        .font(kit.ty.small)
        .color(kit.c.text_faint)
        .wrap()
        .min_w(0.0)
}

/// Polled each frame, after the window has put the keys where the model says they are: keys meant for a composer that has
/// given way go to the line in its place, and come back to it as it stands again.
pub(crate) fn poll(window: &mut Window, tx: &mut Tx) -> bool {
    let stands = !window.window_covered()
        && !window.model.is_subagent_session()
        && window.model.why_no_composer().is_some();
    if stands && window.composer.focused {
        window.composer.focused = false;
        window.keys_on_access_bar = true;
        tx.focus_when_shown(BAR_KEY, false);
        return true;
    }
    if window.keys_on_access_bar
        && !window.window_covered()
        && window.model.why_no_composer().is_none()
    {
        window.keys_on_access_bar = false;
        if window.model.focused_surface() == FocusedSurface::Main
            && !window.model.is_subagent_session()
            && !window.model.has_open_intervention()
        {
            window.composer.focused = true;
            tx.focus_when_shown("composer", false);
            return true;
        }
    }
    false
}

impl Window {
    /// Brings the open Session down to this side's limit, as the banner over its composer offers.
    pub(crate) fn lower_to_ceiling(&mut self) {
        if self.refuse_open_session_if_unreachable() {
            return;
        }
        let Some((session, request)) = self.model.lower_posture_request() else {
            return;
        };
        let mut asks = Vec::new();
        self.send_posture_update(session, request, &mut asks);
        self.reply(asks);
    }

    /// Refuses browsing the directories of `origin` where that does not let this side, saying why on the composer line.
    pub(crate) fn refuse_browsing_if_not_allowed(&mut self, origin: &Outlook) -> bool {
        let Some(why) = self.model.why_browsing_not_allowed(origin) else {
            return false;
        };
        self.model.say(why);
        true
    }

    /// Takes that what the Remotes allow has been told anew: lets go of what is open over one that no longer allows it,
    /// and asks where the Landing stands on the one the Outlook faces, where that waited to be allowed.
    pub(crate) fn access_told(&mut self, asks: &mut Vec<crate::run::Ask>) {
        let remotes = self.model.remotes().listed().to_vec();
        for remote in remotes {
            let origin = Outlook::Remote(remote.name);
            if !self.model.access_on(&origin).operates() {
                asks.extend(self.dialogs.let_go_of_changes_on(&origin));
                self.let_go_of_description_on(&origin);
                asks.extend(self.let_go_of_moves_on(&origin));
                if *self.model.outlook() == origin {
                    self.let_go_of_landing_pickers();
                }
            }
        }
        let outlook = self.model.outlook().clone();
        if self.model.directory_browser().is_open()
            && self
                .model
                .why_browsing_not_allowed(self.model.directory_browser().server())
                .is_some()
        {
            self.close_pickers_and_focus_composer();
        }
        // Metrics standing open over a Remote that comes to allow them are read then.
        if self.metrics.is_open() && self.metrics.holds_nothing_of(&outlook) {
            asks.extend(self.ask_metrics_reads(true));
        }
        if self.resolves_places_on(&outlook)
            && self.resolution.take_deferred_remote_outlook(&outlook)
        {
            asks.push(self.resolve_outlook_landing(outlook));
        }
    }

    /// Whether `origin`'s Server may be asked what stands at a directory.
    pub(crate) fn resolves_places_on(&self, origin: &Outlook) -> bool {
        self.model.why_browsing_not_allowed(origin).is_none()
            && !self.model.connection().is_unreachable(origin)
    }
}
