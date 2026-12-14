//! The Subagent bar (standing in the composer's place while a Subagent's
//! Session is open) and the docked Subagent Picker (standing over the composer
//! or bar to browse and stop working Subagents, headed `"Subagents"` whichever
//! Session is open, a Sidekick's included).
//!
//! Both read directly from `shaman-client-model` (ADR-0084):
//! - [`bar_view`] draws the Subagent's Marker, name, confirmed Model, standing
//!   (with how many Delegations wait queued behind its work, where any do),
//!   the Approval Posture it inherited, read and never chosen, `"Subagents"`
//!   while any beneath it work, `"Stop"` while it works and may be stopped,
//!   and `"Back"` where there is a parent this Client reaches to return to.
//!   Where it works is the band's to say, never the bar's.
//! - [`picker_view`] docks over the composer/bar listing working entries as the
//!   tree they spawned in, each opened by a press or `Return` and stopped from
//!   its row or `X` without asking first.

use rune::{Chord, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::keys::{ComposerMode, FocusedSurface, KeySurface};
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::status::{StatusRole, WorkStanding};
use shaman_client_model::subagent_picker::{
    SubagentBarReading, SubagentBarStanding, SubagentPickerRow, SubagentPickerRowKind,
};
use shaman_client_model::subagent_place::Separator;
use shaman_client_model::working::working_elapsed;
use shaman_protocol::SessionReference;

use crate::chords::{
    ListStep, bare_chord, button_label_with_key, format_chord, list_step, tooltip_with_chord,
};
use crate::composer::{bare, keys_of};
use crate::platform::Platform;
use crate::theme;
use crate::transcript::{mark, viewport_key};
use crate::whole_window::ServerStanding;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// Element keys for the Subagent bar and its controls.
pub(crate) const SUBAGENT_BAR_KEY: &str = "subagent-bar";
pub(crate) const SUBAGENT_BAR_MARKER_KEY: &str = "subagent-bar-marker";
pub(crate) const SUBAGENT_BAR_NAME_KEY: &str = "subagent-bar-name";
pub(crate) const SUBAGENT_BAR_MODEL_KEY: &str = "subagent-bar-model";
pub(crate) const SUBAGENT_BAR_STANDING_KEY: &str = "subagent-bar-standing";
pub(crate) const SUBAGENT_BAR_POSTURE_KEY: &str = "subagent-bar-posture";
pub(crate) const SUBAGENT_BAR_SUBAGENTS_KEY: &str = "subagent-bar-subagents";
pub(crate) const SUBAGENT_BAR_STOP_KEY: &str = "subagent-bar-stop";
pub(crate) const SUBAGENT_BAR_BACK_KEY: &str = "subagent-bar-back";

/// Element keys for the docked Subagent Picker.
pub(crate) const SUBAGENT_PICKER_KEY: &str = "subagent-picker";
pub(crate) const SUBAGENT_PICKER_HEADER_KEY: &str = "subagent-picker-header";
pub(crate) const SUBAGENT_PICKER_HINTS_KEY: &str = "subagent-picker-hints";

/// Shared user-visible words.
pub(crate) const SUBAGENTS_LABEL: &str = "Subagents";
pub(crate) const STOP_LABEL: &str = "Stop";
pub(crate) const BACK_LABEL: &str = "Back";

/// The key of one row in the Subagent Picker.
pub(crate) fn picker_row_key(session: &SessionReference) -> String {
    format!("subagent-picker-row-{}", session.session_id)
}

/// The key of where one row of the Subagent Picker says its Subagent works, where it says.
pub(crate) fn picker_place_key(session: &SessionReference) -> String {
    format!("{}-place", picker_row_key(session))
}

/// The key of what one row of the Subagent Picker says of a Subagent on a Server this Client holds no Pairing with.
pub(crate) fn picker_not_paired_key(session: &SessionReference) -> String {
    format!("{}-not-paired", picker_row_key(session))
}

/// The key of the Stop button on one row of the Subagent Picker.
pub(crate) fn picker_stop_key(session: &SessionReference) -> String {
    format!("subagent-picker-stop-{}", session.session_id)
}

/// The key of the `"Needs intervention"` marker on one row of the Subagent Picker.
pub(crate) fn picker_intervention_key(session: &SessionReference) -> String {
    format!(
        "subagent-picker-row-{}-needs-intervention",
        session.session_id
    )
}

/// Whether `ev` is the `X` key that stops a working Subagent in a list (Aside
/// or Subagent Picker): bare `x` or `Shift+x`, with no command/control/alt
/// modifier held.
pub(crate) fn is_stop_key(ev: &KeyEvent) -> bool {
    !ev.mods.ctrl
        && !ev.mods.cmd
        && !ev.mods.alt
        && !ev.mods.logo
        && matches!(&ev.key, Key::Text(s) if s.eq_ignore_ascii_case("x"))
}

/// Maximum number of recently visited sessions kept in the Subagent bar cache.
const SUBAGENT_BAR_CACHE_CAP: usize = 64;

/// Per-session cache and held reading for the Subagent bar so switching between Subagents keeps
/// the bar mounted without flashing the composer.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SubagentBarState {
    session: Option<SessionReference>,
    held: Option<SubagentBarReading>,
    cache: Vec<(SessionReference, Option<SubagentBarReading>)>,
}

impl SubagentBarState {
    fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
        if let Some(held) = &mut self.held
            && let Some(parent) = &mut held.parent
        {
            renames.apply_reference(parent);
        }
        for (session, bar) in &mut self.cache {
            renames.apply_reference(session);
            if let Some(bar) = bar
                && let Some(parent) = &mut bar.parent
            {
                renames.apply_reference(parent);
            }
        }
    }

    fn cached(&self, session: &SessionReference) -> Option<&Option<SubagentBarReading>> {
        self.cache
            .iter()
            .rev()
            .find(|(key, _)| key == session)
            .map(|(_, entry)| entry)
    }

    fn cache_upsert(&mut self, session: SessionReference, entry: Option<SubagentBarReading>) {
        if let Some(pos) = self.cache.iter().position(|(key, _)| *key == session) {
            self.cache.remove(pos);
        }
        self.cache.push((session, entry));
        if self.cache.len() > SUBAGENT_BAR_CACHE_CAP {
            self.cache.remove(0);
        }
    }

    fn switch_session(&mut self, session: Option<SessionReference>) {
        self.session = session;
        match self.session.clone() {
            None => self.held = None,
            Some(next) => {
                if let Some(cached) = self.cached(&next).cloned() {
                    self.held = cached;
                }
            }
        }
    }

    fn record_live(&mut self, bar: Option<SubagentBarReading>) {
        if let Some(route) = self.session.clone() {
            self.cache_upsert(route, bar.clone());
        }
        self.held = bar;
    }
}

/// Tracks focus synchronization and cached bar state for the Subagent bar and Subagent Picker
/// across frames.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SubagentFocus {
    pub(crate) picker_was_open: bool,
    pub(crate) bar_session: Option<SessionReference>,
    pub(crate) bar: SubagentBarState,
}

impl SubagentFocus {
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(session) = &mut self.bar_session {
            renames.apply_reference(session);
        }
        self.bar.rename_origins(renames);
    }
}

/// Resolves the Subagent bar to draw for the current open route, keeping the bar mounted while
/// switching between Subagents without flashing the composer.
pub(crate) fn resolved_bar(window: &Window) -> Option<(SubagentBarReading, bool)> {
    let route = window.model.open().route()?;
    if window.model.open().opening_error().is_some()
        || window.model.open().waiting_for_remote().is_some()
    {
        return None;
    }
    if window.model.open().snapshot().is_some() {
        return window.model.subagent_bar().map(|bar| (bar, true));
    }
    if let Some(cached) = window.subagent_focus.bar.cached(route) {
        return cached.clone().map(|bar| (bar, false));
    }
    let tree = window.model.subagent_tree().tree_for(route)?;
    if tree.top_level_reference() == *route {
        return None;
    }
    tree.subagent_entry(route)?;
    window
        .subagent_focus
        .bar
        .held
        .clone()
        .map(|bar| (bar, false))
}

/// Draws the Subagent bar in place of the composer at the foot of an open
/// Subagent's Session.
pub(crate) fn bar_view(window: &Window, kit: &Kit) -> El {
    let Some((bar, is_live)) = resolved_bar(window) else {
        return el();
    };
    let Some(open_ref) = window.model.open().route().cloned() else {
        return el();
    };
    let c = &kit.c;
    let stilled = window.model.open_session_is_unreachable();
    let marker_el = if stilled && bar.marker == WorkStanding::Running {
        crate::unreachable::stilled_dot(8.0, kit)
    } else {
        mark(bar.marker, kit).0
    };

    let standing_text = match bar.standing {
        SubagentBarStanding::Working { since: Some(since) } => {
            format!(
                "{} · {}",
                bar.standing.label(),
                working_elapsed(since, window.session_clock.now())
            )
        }
        other => other.label().to_owned(),
    };
    let standing_text = match bar.queued_words() {
        Some(queued) => format!("{standing_text}{}{queued}", Separator::Middot.text()),
        None => standing_text,
    };
    let standing_color = match bar.standing {
        SubagentBarStanding::Working { .. } | SubagentBarStanding::Monitoring => {
            theme::role(kit, StatusRole::Info)
        }
        SubagentBarStanding::NeedsIntervention(_) => theme::role(kit, StatusRole::Warning),
        SubagentBarStanding::Failed => theme::role(kit, StatusRole::Error),
        SubagentBarStanding::Stopped => theme::role(kit, StatusRole::Warning),
        SubagentBarStanding::Completed => c.text_muted,
    };

    let mut info = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(el().key(SUBAGENT_BAR_MARKER_KEY).child(marker_el))
        .child(
            text(bar.name.clone())
                .key(SUBAGENT_BAR_NAME_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(model) = &bar.model {
        info = info
            .child(
                text("·")
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            )
            .child(
                text(model.clone())
                    .key(SUBAGENT_BAR_MODEL_KEY)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0)
                    // Beside a posture never cut, the Model gives way whole before the name gives any.
                    .shrink_by(if bar.why_posture_capped.is_some() {
                        1000.0
                    } else {
                        1.0
                    }),
            );
    }
    info = info
        .child(
            text("·")
                .font(kit.ty.small)
                .color(c.text_faint)
                .a11y_hidden(),
        )
        .child(
            text(standing_text)
                .key(SUBAGENT_BAR_STANDING_KEY)
                .font(kit.ty.small_medium)
                .color(standing_color),
        );
    // A Subagent's Approval Posture is its parent's, which it cannot be given another of: read, never a way to choose.
    if let Some(posture) = &bar.posture {
        info = info
            .child(
                text(Separator::Middot.glyph())
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            )
            .child(crate::icons::glyph(
                shaman_icons::activity::APPROVAL,
                12.0,
                c.icon_faint,
            ))
            .child({
                let said = text(posture.clone())
                    .key(SUBAGENT_BAR_POSTURE_KEY)
                    .font(kit.ty.small)
                    .color(c.text_faint);
                match &bar.why_posture_capped {
                    // That it was capped is never cut: the Model gives way instead, and then the name.
                    Some(capped_by) => said
                        .nowrap()
                        .label(format!("{posture}. {capped_by}"))
                        .help(capped_by.clone()),
                    None => said.truncate().min_w(0.0),
                }
            });
    }

    let mut actions = row().gap(6.0).center_y();
    if bar.has_working_subagents {
        let down_hint = format_chord(window.platform, bare_chord(ModelKey::Down));
        actions = actions.child(
            Button::new(SUBAGENTS_LABEL)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label_with(button_label_with_key(SUBAGENTS_LABEL, down_hint))
                .on_press(move |window: &mut Window| {
                    if !is_live {
                        return;
                    }
                    if window.model.subagent_picker().is_open() {
                        window.close_subagent_picker();
                    } else {
                        window.open_subagent_picker();
                    }
                })
                .build(kit)
                .key(SUBAGENT_BAR_SUBAGENTS_KEY),
        );
    }
    if bar.offers_stop() {
        let target = open_ref.clone();
        actions = actions.child(
            Button::new(STOP_LABEL)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(bar.stop_disabled)
                .on_press(move |window: &mut Window| {
                    if is_live {
                        window.stop_subagent(target.clone());
                    }
                })
                .build(kit)
                .key(SUBAGENT_BAR_STOP_KEY),
        );
    }
    // A peer-owned Subagent opened apart from its parent's tree has no parent this Client reaches: nowhere to go back
    // to, and Esc goes nowhere either.
    if bar.parent.is_some() {
        let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
        actions = actions.child(
            Button::new(BACK_LABEL)
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .label_with(button_label_with_key(BACK_LABEL, esc_hint))
                .on_press(move |window: &mut Window| {
                    if is_live {
                        window.leave_subagent();
                    }
                })
                .build(kit)
                .key(SUBAGENT_BAR_BACK_KEY),
        );
    }

    row()
        .key(SUBAGENT_BAR_KEY)
        .role("group")
        .label(format!("Subagent {}", bar.name))
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .h(48.0)
        .px(14.0)
        .gap(12.0)
        .center_y()
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.surface_entered_from_view(FocusedSurface::Main);
            }
        })
        .on_key_preview(handle_bar_key)
        .on_key(|_: &mut Window, _, _| false)
        .child(info)
        .child(actions)
}

/// Key handler for the Subagent bar: `↓` (and `⌃N` on a Mac) opens the Subagent Picker when any work beneath it,
/// `PageUp`/`PageDown` and follow-latest scroll the Transcript, and `Tab` stays Rune's to reach the bar's buttons
/// (`Subagents`, `Stop`, `Back`). `Esc` is handled centrally by E10's priority chain.
fn handle_bar_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open() || window.model.key_surface() != KeySurface::SubagentBar {
        return false;
    }
    if list_step(window.platform, ev) == Some(ListStep::Next) {
        return window.open_subagent_picker();
    }
    reading_key(window, ev, tx)
}

/// Key handler for whatever stands at a Session's foot with no draft in it: `PageUp`/`PageDown` and follow-latest
/// scroll the Transcript.
pub(crate) fn handle_reading_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    !window.overlay_open() && reading_key(window, ev, tx)
}

fn reading_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if bare(ev.mods) && matches!(ev.key, Key::PageUp | Key::PageDown) {
        let pages = if ev.key == Key::PageUp { -1 } else { 1 };
        if let Some(session) = window.model.open().reference() {
            tx.scroll_page(viewport_key(session), pages);
        }
        return true;
    }
    let follow = match window.platform {
        Platform::Mac => "mod+down",
        Platform::Windows | Platform::Linux => "ctrl+end",
    };
    if Chord::parse(follow).is_ok_and(|chord| chord.matches_on(ev, keys_of(window.platform))) {
        if let Some(session) = window.model.open().reference() {
            tx.scroll_to_bottom(viewport_key(session));
        }
        return true;
    }
    false
}

/// Draws the Subagent Picker docked directly over the composer or Subagent bar
/// while open.
pub(crate) fn picker_view(window: &Window, kit: &Kit) -> Option<El> {
    if !window.model.subagent_picker().is_open() {
        return None;
    }
    let rows: Vec<SubagentPickerRow> = window.model.subagent_picker_rows();
    if !rows.iter().any(SubagentPickerRow::opens) {
        return None;
    }
    let c = &kit.c;
    let selected = window.model.subagent_picker().selected();

    let selected_stoppable = selected
        .and_then(|sel| rows.iter().find(|r| r.session == *sel))
        .is_some_and(SubagentPickerRow::stoppable);
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
    let hints_text = if selected_stoppable {
        format!("{enter_hint} open · x stop · {esc_hint} close")
    } else {
        format!("{enter_hint} open · {esc_hint} close")
    };
    let header = row()
        .key(SUBAGENT_PICKER_HEADER_KEY)
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pb(2.0)
        .justify_between()
        .center_y()
        .child(
            text(SUBAGENTS_LABEL)
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        )
        .child(
            text(hints_text)
                .key(SUBAGENT_PICKER_HINTS_KEY)
                .font(kit.ty.small)
                .color(c.text_faint),
        );

    let mut list = col()
        .key("subagent-picker-list")
        .w_full()
        .min_w(0.0)
        .max_h(260.0)
        .scroll(ScrollSpec::default())
        .gap(2.0);
    for entry in &rows {
        let is_selected = selected == Some(&entry.session);
        list = list.child(picker_row(window, entry, is_selected, kit));
    }

    Some(
        col()
            .key(SUBAGENT_PICKER_KEY)
            .role("listbox")
            .label(SUBAGENTS_LABEL)
            .focusable(true)
            .w_full()
            .min_w(0.0)
            .padding(8.0)
            .gap(2.0)
            .radius(kit.radius.lg)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .on_key_preview(handle_picker_key)
            .on_key(|_: &mut Window, _, _| false)
            .child(header)
            .child(list),
    )
}

/// One row of the Subagent Picker: depth indent, working Marker, dimmed
/// metadata, where it works where that differs from its spawner, bright
/// title, and a Stop button where stoppable. One on a Server this Client holds
/// no Pairing with keeps its place and says so after it, names no Model,
/// stands dimmed, and neither opens nor stops.
fn picker_row(window: &Window, entry: &SubagentPickerRow, is_selected: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let row_key = picker_row_key(&entry.session);
    let (spinner, _) = mark(WorkStanding::Running, kit);
    let indent = 6.0 + entry.depth() as f32 * 16.0;

    let SubagentPickerRowKind::Subagent {
        name,
        title,
        model,
        waiting,
        location,
        reach,
        ..
    } = &entry.kind;
    let meta = match model {
        Some(model) => format!("{name}{}{model}", Separator::Middot.text()),
        None => name.clone(),
    };
    let mut details = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(spinner)
        .child(text(meta).font(kit.ty.small).color(c.text_faint));
    let mut spoken = vec![name.clone()];
    if let Some(place) = location.as_ref().and_then(|location| {
        crate::place::drawn(
            window,
            picker_place_key(&entry.session),
            location,
            reach,
            kit,
        )
    }) {
        details = details.child(place.line);
        spoken.push(place.spoken);
    }
    if let Some(not_paired) = reach.not_paired() {
        details = details.child(
            text(not_paired.clone())
                .key(picker_not_paired_key(&entry.session))
                .font(kit.ty.small)
                .color(c.text_faint),
        );
        spoken.push(not_paired);
    }
    if !title.is_empty() {
        details = details.child(
            row().grow(1.0).min_w(0.0).child(
                text(title.clone())
                    .font(kit.ty.ui)
                    .color(c.text_base)
                    .truncate(),
            ),
        );
    } else {
        details = details.child(el().grow(1.0));
    }
    if let Some(waiting) = waiting {
        details = details.child(
            text(waiting.words())
                .key(picker_intervention_key(&entry.session))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning)),
        );
    }
    if !title.is_empty() {
        spoken.push(title.clone());
    }
    spoken.extend(waiting.map(|waiting| waiting.words().to_owned()));
    let accessible_label = spoken.join(", ");

    let inner = row()
        .grow(1.0)
        .min_w(0.0)
        .h(30.0)
        .pl(indent)
        .pr(4.0)
        .center_y()
        .child(details);
    let main_area = if entry.opens() {
        let open_target = entry.session.clone();
        let hover_target = entry.session.clone();
        kit.interactive(inner)
            .key(row_key)
            .role("option")
            .label(accessible_label.clone())
            .focus_selected(is_selected)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.open_from_subagent_picker(open_target.clone(), tx);
            })
            .on_hover_change(move |window: &mut Window, over: bool, _| {
                if over {
                    window
                        .model
                        .subagent_picker_mut()
                        .select(hover_target.clone());
                }
            })
    } else {
        inner
            .key(row_key)
            .role("option")
            .label(accessible_label.clone())
            .opacity(0.7)
    };

    let mut container = row()
        .w_full()
        .min_w(0.0)
        .h(30.0)
        .pr(4.0)
        .gap(4.0)
        .center_y()
        .radius(kit.radius.sm)
        .child(main_area);
    if is_selected {
        container = container.fill(c.layer_03);
    }

    if entry.offers_stop() {
        let stop_target = entry.session.clone();
        let stop_btn = Button::new(format!("{STOP_LABEL} {accessible_label}"))
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(entry.stop_disabled())
            .label_with(button_label_with_key(STOP_LABEL, "X"))
            .on_press(move |window: &mut Window| {
                window.stop_subagent(stop_target.clone());
            })
            .build(kit)
            .key(picker_stop_key(&entry.session))
            .help(tooltip_with_chord(STOP_LABEL, "X"))
            .preserve_focus_on_press(true);
        container = container.child(stop_btn);
    }

    container
}

/// Key handler for the docked Subagent Picker: list keys move (`↑`/`↓`, plus
/// `⌃N`/`⌃P` on a Mac alone), `Return` opens, `X` stops immediately without
/// asking first, and `Esc` shuts and returns focus to the composer or bar.
fn handle_picker_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open() || window.model.key_surface() != KeySurface::SubagentPicker {
        return false;
    }
    if let Some(step) = list_step(window.platform, ev) {
        window.model.move_subagent_picker(step.delta());
        return true;
    }
    if bare(ev.mods) && ev.key == Key::Enter {
        if let Some(selected) = window.model.subagent_picker().selected().cloned() {
            window.open_from_subagent_picker(selected, tx);
        }
        return true;
    }
    if is_stop_key(ev) {
        if let Some(selected) = window.model.subagent_picker().selected().cloned()
            && window
                .model
                .subagent_picker_rows()
                .iter()
                .any(|r| r.session == selected && r.offers_stop())
        {
            window.stop_subagent(selected);
        }
        return true;
    }
    false
}

/// Polled at the start of every frame to keep Rune's focus aligned with the
/// Subagent Picker and Subagent bar.
pub(crate) fn poll(window: &mut Window, tx: &mut Tx) -> bool {
    let mut changed = false;
    let attached = matches!(window.server, ServerStanding::Attached);
    let overlay_open = window.overlay_open() || window.model.has_open_intervention();

    let picker_open = attached && !overlay_open && window.model.subagent_picker().is_open();
    if picker_open != window.subagent_focus.picker_was_open {
        window.subagent_focus.picker_was_open = picker_open;
        if picker_open {
            window.composer.focused = false;
            window.leave_aside();
            tx.focus_when_shown(SUBAGENT_PICKER_KEY, false);
            changed = true;
        } else if attached
            && !overlay_open
            && window.model.focused_surface() == FocusedSurface::Main
            && !window.aside_focused
            && !window.queue.focused
            && !matches!(
                window.model.composer_mode(),
                ComposerMode::QueuedPrompts { .. }
            )
            && !window.sidebar.search.focused
            && !window.sidebar.choosing_scope
            && window.sidebar.menu.is_none()
            && window.sidebar.unreachable_menu.is_none()
        {
            window.focus_main_foot(tx);
            changed = true;
        }
    }

    let open_route = window.model.open().route().cloned();
    if open_route != window.subagent_focus.bar.session {
        window.subagent_focus.bar.switch_session(open_route);
    }
    if window.model.open().opening_error().is_some()
        || window.model.open().waiting_for_remote().is_some()
    {
        window.subagent_focus.bar.held = None;
    } else if window.model.open().snapshot().is_some() {
        let live_bar = window.model.subagent_bar();
        window.subagent_focus.bar.record_live(live_bar);
    }

    let bar_session = (attached && !overlay_open && !picker_open && resolved_bar(window).is_some())
        .then(|| window.model.open().route().cloned())
        .flatten();
    if bar_session != window.subagent_focus.bar_session {
        let was_subagent = window.subagent_focus.bar_session.is_some();
        window.subagent_focus.bar_session = bar_session.clone();
        if bar_session.is_some()
            && window.model.focused_surface() == FocusedSurface::Main
            && !window.aside_focused
        {
            window.composer.focused = false;
            tx.focus_when_shown(SUBAGENT_BAR_KEY, false);
            changed = true;
        } else if was_subagent
            && attached
            && !overlay_open
            && !picker_open
            && window.model.focused_surface() == FocusedSurface::Main
            && !window.aside_focused
            && !window.queue.focused
            && !matches!(
                window.model.composer_mode(),
                ComposerMode::QueuedPrompts { .. }
            )
            && !window.sidebar.search.focused
            && !window.sidebar.choosing_scope
            && window.sidebar.menu.is_none()
            && window.sidebar.unreachable_menu.is_none()
        {
            window.composer.focused = true;
            tx.focus_when_shown("composer", false);
            changed = true;
        }
    }

    changed
}

impl Window {
    /// Opens the docked Subagent Picker over the composer or Subagent bar,
    /// returning `true` when opened and `false` when nothing is working.
    pub(crate) fn open_subagent_picker(&mut self) -> bool {
        if self.model.open_subagent_picker() {
            self.composer.focused = false;
            self.leave_aside();
            true
        } else {
            false
        }
    }

    /// Shuts the docked Subagent Picker.
    pub(crate) fn close_subagent_picker(&mut self) {
        self.model.close_subagent_picker();
    }

    /// Opens `session` from the Subagent Picker, shutting the picker and
    /// returning focus to the newly opened Session's foot.
    pub(crate) fn open_from_subagent_picker(&mut self, session: SessionReference, tx: &mut Tx) {
        self.model.close_subagent_picker();
        self.open_tree_entry(session);
        self.focus_main_foot(tx);
    }

    /// Returns focus to whichever foot surface stands for the open Session:
    /// the standing Approval panel, the Subagent bar, or the composer.
    pub(crate) fn focus_main_foot(&mut self, tx: &mut Tx) {
        self.leave_aside();
        self.queue.focused = false;
        self.sidebar.search.focused = false;
        self.set_model_focus(FocusedSurface::Main);
        if self.reconnect_overlay_open() {
            return;
        }
        if self.model.has_open_intervention() {
            self.composer.focused = false;
            self.focus_open_intervention(tx);
        } else if self.model.subagent_bar().is_some() {
            self.composer.focused = false;
            tx.focus_when_shown(SUBAGENT_BAR_KEY, false);
        } else {
            self.composer.focused = true;
            tx.focus_when_shown("composer", false);
        }
        self.synced_surface = Some(self.model.key_surface());
    }
}
