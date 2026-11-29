//! The Subagent bar (standing in the composer's place while a Subagent's
//! Session is open) and the docked Subagent Picker (standing over the composer
//! or bar to browse and stop working Subagents, or in a Sidekick's Session the
//! working Sessions the Sidekick has a hand in).
//!
//! Both read directly from `shaman-client-model` (ADR-0084):
//! - [`bar_view`] draws the Subagent's Marker, name, confirmed Model, standing,
//!   `"Subagents"` while any beneath it work, `"Stop"` while it works and may
//!   be stopped, and `"Back"`.
//! - [`picker_view`] docks over the composer/bar listing working entries as the
//!   tree they spawned in, each opened by a press or `Return` and stopped from
//!   its row or `X` without asking first.

use rune::{Chord, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::keys::{ComposerMode, FocusedSurface, KeySurface};
use shaman_client_model::status::{StatusRole, WorkStanding};
use shaman_client_model::subagent_picker::{
    SubagentBarStanding, SubagentPickerRow, SubagentPickerRowKind,
};
use shaman_client_model::working::working_elapsed;
use shaman_protocol::SessionReference;

use crate::chords::{
    ListStep, bare_chord, button_label_with_key, format_chord, list_step, tooltip_with_chord,
};
use crate::composer::{bare, keys_of};
use crate::icons;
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
pub(crate) const SUBAGENT_BAR_SUBAGENTS_KEY: &str = "subagent-bar-subagents";
pub(crate) const SUBAGENT_BAR_STOP_KEY: &str = "subagent-bar-stop";
pub(crate) const SUBAGENT_BAR_BACK_KEY: &str = "subagent-bar-back";

/// Element keys for the docked Subagent Picker.
pub(crate) const SUBAGENT_PICKER_KEY: &str = "subagent-picker";
pub(crate) const SUBAGENT_PICKER_HEADER_KEY: &str = "subagent-picker-header";
pub(crate) const SUBAGENT_PICKER_CLOSE_KEY: &str = "subagent-picker-close";
pub(crate) const SUBAGENT_PICKER_FOOTER_KEY: &str = "subagent-picker-footer";

/// Shared user-visible words.
pub(crate) const NEEDS_INTERVENTION: &str = "Needs intervention";
pub(crate) const SUBAGENTS_LABEL: &str = "Subagents";
pub(crate) const SESSIONS_LABEL: &str = "Sessions";
pub(crate) const STOP_LABEL: &str = "Stop";
pub(crate) const BACK_LABEL: &str = "Back";

/// The key of one row in the Subagent Picker.
pub(crate) fn picker_row_key(session: &SessionReference) -> String {
    format!("subagent-picker-row-{}", session.session_id)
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

/// Tracks focus synchronization for the Subagent bar and Subagent Picker
/// across frames.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SubagentFocus {
    pub(crate) picker_was_open: bool,
    pub(crate) bar_session: Option<SessionReference>,
}

/// Draws the Subagent bar in place of the composer at the foot of an open
/// Subagent's Session.
pub(crate) fn bar_view(window: &Window, kit: &Kit) -> El {
    let Some(bar) = window.model.subagent_bar() else {
        return el();
    };
    let Some(open_ref) = window.model.open().reference().cloned() else {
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
    let standing_color = match bar.standing {
        SubagentBarStanding::Working { .. } | SubagentBarStanding::Monitoring => {
            theme::role(kit, StatusRole::Info)
        }
        SubagentBarStanding::NeedsIntervention => theme::role(kit, StatusRole::Warning),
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
                    .min_w(0.0),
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

    let mut actions = row().gap(6.0).center_y();
    if bar.has_working_subagents {
        let down_hint = format_chord(window.platform, bare_chord(ModelKey::Down));
        actions = actions.child(
            Button::new(SUBAGENTS_LABEL)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .label_with(button_label_with_key(SUBAGENTS_LABEL, down_hint))
                .on_press(|window: &mut Window| {
                    window.open_subagent_picker();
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
                    window.stop_subagent(target.clone());
                })
                .build(kit)
                .key(SUBAGENT_BAR_STOP_KEY),
        );
    }
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    actions = actions.child(
        Button::new(BACK_LABEL)
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .label_with(button_label_with_key(BACK_LABEL, esc_hint))
            .on_press(|window: &mut Window| {
                window.leave_subagent();
            })
            .build(kit)
            .key(SUBAGENT_BAR_BACK_KEY),
    );

    row()
        .key(SUBAGENT_BAR_KEY)
        .role("group")
        .label(format!("Subagent {}", bar.name))
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .radius(10.0)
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
    let rows = window.model.subagent_picker_rows();
    if rows.is_empty() {
        return None;
    }
    let c = &kit.c;
    let selected = window.model.subagent_picker().selected();
    let is_sidekick = window
        .model
        .open()
        .route()
        .and_then(|open| {
            window
                .model
                .subagent_tree()
                .tree_for(open)
                .map(|tree| tree.is_sidekicks() && tree.top_level_reference() == *open)
        })
        .unwrap_or(false);
    let heading = if is_sidekick {
        SESSIONS_LABEL
    } else {
        SUBAGENTS_LABEL
    };

    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Close")
        .on_press_tx(|window: &mut Window, tx: &mut Tx| {
            window.close_subagent_picker();
            window.focus_main_foot(tx);
        })
        .build(kit)
        .key(SUBAGENT_PICKER_CLOSE_KEY)
        .help(tooltip_with_chord("Close", &esc_hint))
        .shortcut_hint(esc_hint.clone());
    let header = row()
        .key(SUBAGENT_PICKER_HEADER_KEY)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(text(heading).font(kit.ty.small_medium).color(c.text_base))
        .child(
            text(rows.len().to_string())
                .font(kit.ty.small)
                .color(c.text_faint),
        )
        .child(el().grow(1.0))
        .child(close_btn);

    let mut list = col()
        .key("subagent-picker-list")
        .w_full()
        .min_w(0.0)
        .max_h(260.0)
        .scroll(ScrollSpec::default())
        .padding(4.0)
        .gap(2.0);
    for entry in &rows {
        let is_selected = selected == Some(&entry.session);
        list = list.child(picker_row(entry, is_selected, window, kit));
    }

    let selected_stoppable = selected
        .and_then(|sel| rows.iter().find(|r| r.session == *sel))
        .is_some_and(SubagentPickerRow::stoppable);
    let up_hint = format_chord(window.platform, bare_chord(ModelKey::Up));
    let down_hint = format_chord(window.platform, bare_chord(ModelKey::Down));
    let footer_text = if selected_stoppable {
        format!("{up_hint}{down_hint} move · {enter_hint} open · X stop · {esc_hint} close")
    } else {
        format!("{up_hint}{down_hint} move · {enter_hint} open · {esc_hint} close")
    };
    let footer = row()
        .key(SUBAGENT_PICKER_FOOTER_KEY)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(5.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(text(footer_text).font(kit.ty.small).color(c.text_faint));

    Some(
        col()
            .key(SUBAGENT_PICKER_KEY)
            .role("listbox")
            .label(heading)
            .focusable(true)
            .w_full()
            .min_w(0.0)
            .radius(10.0)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .on_key_preview(handle_picker_key)
            .on_key(|_: &mut Window, _, _| false)
            .child(header)
            .child(list)
            .child(footer),
    )
}

/// One row of the Subagent Picker: tree guides, working Marker, details, and a
/// sibling Stop button where stoppable.
fn picker_row(entry: &SubagentPickerRow, is_selected: bool, window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let row_key = picker_row_key(&entry.session);
    let guides = entry.guides();
    let (spinner, _) = mark(WorkStanding::Running, kit);

    let (accessible_label, mut details) = match &entry.kind {
        SubagentPickerRowKind::Subagent {
            name,
            title,
            model,
            needs_intervention,
            ..
        } => {
            let mut line = row().grow(1.0).min_w(0.0).gap(6.0).center_y().child(
                text(name.clone())
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            );
            if let Some(model) = model {
                line = line
                    .child(
                        text("·")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .a11y_hidden(),
                    )
                    .child(text(model.clone()).font(kit.ty.small).color(c.text_muted));
            }
            if !title.is_empty() {
                line = line.child(
                    text(title.clone())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            }
            if *needs_intervention {
                line = line.child(
                    text(NEEDS_INTERVENTION)
                        .key(picker_intervention_key(&entry.session))
                        .font(kit.ty.small_medium)
                        .color(theme::role(kit, StatusRole::Warning)),
                );
            }
            let spoken = if *needs_intervention {
                format!("{name}, {title}, {NEEDS_INTERVENTION}")
            } else if title.is_empty() {
                name.clone()
            } else {
                format!("{name}, {title}")
            };
            (spoken, line)
        }
        SubagentPickerRowKind::Session {
            title,
            remote,
            workspace_name,
            workspace_icon,
            model,
            needs_intervention,
            ..
        } => {
            let mut line = row().grow(1.0).min_w(0.0).gap(6.0).center_y();
            if let Some(remote) = remote {
                let remote_glyph = crate::sessions::remote_icon(window, remote);
                line = line
                    .child(icons::glyph(remote_glyph, 11.0, c.icon_muted))
                    .child(text(remote.clone()).font(kit.ty.small).color(c.text_muted))
                    .child(
                        text("·")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .a11y_hidden(),
                    );
            }
            if !workspace_name.is_empty() {
                line = line
                    .child(icons::glyph(*workspace_icon, 11.0, c.icon_muted))
                    .child(
                        text(workspace_name.clone())
                            .font(kit.ty.small)
                            .color(c.text_muted),
                    );
            }
            if let Some(model) = model {
                line = line
                    .child(
                        text("·")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .a11y_hidden(),
                    )
                    .child(text(model.clone()).font(kit.ty.small).color(c.text_muted));
            }
            if !title.is_empty() {
                line = line.child(
                    text(title.clone())
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            }
            if *needs_intervention {
                line = line.child(
                    text(NEEDS_INTERVENTION)
                        .key(picker_intervention_key(&entry.session))
                        .font(kit.ty.small_medium)
                        .color(theme::role(kit, StatusRole::Warning)),
                );
            }
            let spoken = if *needs_intervention {
                format!("{title}, {NEEDS_INTERVENTION}")
            } else {
                title.clone()
            };
            (spoken, line)
        }
    };

    details = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(guides)
                .font(kit.ty.mono)
                .color(c.text_faint)
                .nowrap()
                .a11y_hidden(),
        )
        .child(spinner)
        .child(details);

    let open_target = entry.session.clone();
    let hover_target = entry.session.clone();
    let mut main_area = kit
        .interactive(
            row()
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .radius(kit.radius.sm)
                .center_y()
                .child(details),
        )
        .key(row_key)
        .role("option")
        .label(accessible_label.clone())
        .focus_selected(is_selected)
        .preserve_focus_on_press(true)
        .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
            window.open_from_subagent_picker(open_target.clone(), tx);
        })
        .on_hover_change(move |window: &mut Window, over: bool, _| {
            if over {
                window
                    .model
                    .subagent_picker_mut()
                    .select(hover_target.clone());
            }
        });
    if is_selected {
        main_area = main_area.fill(c.layer_03);
    }

    let mut container = row()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .center_y()
        .child(main_area);

    if entry.offers_stop() {
        let stop_target = entry.session.clone();
        let stop_btn = Button::new(format!("{STOP_LABEL} {accessible_label}"))
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .disabled(entry.stop_disabled())
            .label_with(|font, ink| text(STOP_LABEL).font(font).color(ink))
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
    let overlay_open = window.overlay_open() || window.model.open_approval().is_some();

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

    let bar_session =
        (attached && !overlay_open && !picker_open && window.model.subagent_bar().is_some())
            .then(|| window.model.open().reference().cloned())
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
        if self.model.open_approval().is_some() {
            self.composer.focused = false;
            tx.focus_when_shown(crate::approval::APPROVAL_PANEL_KEY, false);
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
