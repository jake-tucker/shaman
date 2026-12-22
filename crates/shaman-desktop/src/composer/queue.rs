//! The open Session's queued Prompts as interactive cards stacked above the composer (or a standing Approval panel),
//! with pointer-revealed actions and single-Tab-stop keyboard navigation (spec E4, E10).
//!
//! Each queued Prompt stands as a card showing its text; hovering a card (or selecting it from the keyboard) reveals
//! "Steer now", "Edit", and a cancel cross. A steer its Provider refused leaves the Transcript's foot to stand first
//! among the cards, reading "Waiting for this turn to end", offering "Edit" and the cancel cross, and never "Steer
//! now"; nor does any card of a Session whose Provider takes no steer.
//!
//! The cards are one list (`"queued-prompts"`), a single Tab stop immediately before the composer's field (even on
//! macOS with Full Keyboard Access off, since the list owns its keyboard via `on_key`). `Shift+Tab` from the draft
//! lands on the list, as the "Queued prompts" command (`SemanticCommandId::QueuedPromptsOpen`) does. Inside the list:
//! `↑` / `↓` (and `⌃N` / `⌃P` on macOS alone) move selection, `Return` promotes to steer (inert on a refused steer,
//! and saying why wherever the Provider takes no steer), `E` edits, `⌘D` / `Ctrl+D` cancels, and `Esc` returns focus to
//! the draft (or standing Approval panel).

use rune::{El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey};
use shaman_client_model::client::{AvailabilityContext, CommandAvailability};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::keys::{ComposerMode, FocusedSurface, KeySurface, QueuedPromptStep};
use shaman_client_model::status::StatusRole;
use shaman_client_runtime::owed;
use shaman_protocol::PromptId;

use crate::chords::{
    self, ListStep, bare_chord, button_label_with_key, format_chord, list_step, tooltip_with_chord,
};
use crate::composer::bare;
use crate::theme;
use crate::whole_window::ServerStanding;
use crate::window::Window;

/// Element key for the queued Prompts list container.
pub(crate) const QUEUED_PROMPTS_KEY: &str = "queued-prompts";

/// Words on a refused steer's card, waiting for the working Turn to finish.
pub(crate) const WAITING_FOR_TURN: &str = "Waiting for this turn to end";

/// Labels of the pointer-revealed actions on a queued Prompt card.
pub(crate) const STEER_NOW: &str = "Steer now";
pub(crate) const EDIT: &str = "Edit";
pub(crate) const CANCEL: &str = "Cancel";

/// Desktop-only view state for the open Session's queued Prompt cards: which card the pointer rests over, and whether
/// Rune's keyboard focus currently stands on the list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct QueueView {
    pub(crate) hovered: Option<PromptId>,
    pub(crate) focused: bool,
}

/// Element key for one queued Prompt's card.
pub(crate) fn card_key(id: PromptId) -> String {
    format!("queued-prompt-{id}")
}

/// Element key for the Prompt text inside a queued Prompt card.
pub(crate) fn card_text_key(id: PromptId) -> String {
    format!("queued-prompt-{id}-text")
}

/// Element key for the status line ("Waiting for this turn to end") on a refused steer card.
pub(crate) fn card_status_key(id: PromptId) -> String {
    format!("queued-prompt-{id}-status")
}

/// Element key for the "Steer now" button on a queued Prompt card.
pub(crate) fn card_steer_key(id: PromptId) -> String {
    format!("queued-prompt-{id}-steer")
}

/// Element key for the "Edit" button on a queued Prompt card.
pub(crate) fn card_edit_key(id: PromptId) -> String {
    format!("queued-prompt-{id}-edit")
}

/// Element key for the cancel cross button on a queued Prompt card.
pub(crate) fn card_cancel_key(id: PromptId) -> String {
    format!("queued-prompt-{id}-cancel")
}

/// The open Session's queued Prompts as interactive cards, stacked directly above whichever foot surface stands (the
/// composer or a standing Approval panel).
pub(crate) fn queued_prompts(window: &Window, kit: &Kit) -> Option<El> {
    let session_id = window.model.open().reference()?.session_id;
    let queued = window.model.queued_prompts(session_id);
    if queued.is_empty() {
        return None;
    }
    let selected = match window.model.composer_mode() {
        ComposerMode::QueuedPrompts { selected } => Some(selected),
        _ => None,
    };
    let mut list = col()
        .key(QUEUED_PROMPTS_KEY)
        .role("list")
        .label("Queued prompts")
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .radius(kit.radius.md)
        .on_focus_within_change(handle_focus_change)
        .on_key(handle_key);

    let refused = window
        .model
        .acts_on_origin_are_refused(window.model.open_origin());
    // A Prompt joining the work at hand would join it past this side's limit.
    let above_ceiling = window.model.open_above_ceiling().is_some();
    for prompt in queued {
        let id = prompt.id;
        let is_selected = selected == Some(id);
        let is_hovered = window.queue.hovered == Some(id);
        let show_actions = prompt.admitted && (is_hovered || is_selected);
        let summary = prompt.text.replace('\n', " ");
        let item_label = if prompt.refused {
            format!("{summary}, {WAITING_FOR_TURN}")
        } else {
            summary.clone()
        };

        let fill = if is_selected {
            kit.c.layer_03
        } else {
            kit.c.layer_02
        };
        let border = if is_selected {
            kit.c.border_focus
        } else if prompt.refused {
            theme::role(kit, StatusRole::Warning)
        } else {
            kit.c.border_muted
        };

        let mut content = col().grow(1.0).min_w(0.0).gap(2.0).child(
            text(summary)
                .key(card_text_key(id))
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        );
        if prompt.refused {
            content = content.child(
                text(WAITING_FOR_TURN)
                    .key(card_status_key(id))
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .truncate()
                    .min_w(0.0),
            );
        }

        let actions = show_actions.then(|| {
            let mut bar = row().gap(4.0).center_y();
            // A refused steer steers already, and a Provider taking no steer is offered none.
            if prompt.offers_steer() {
                let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
                let steer = Button::new(STEER_NOW)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(refused || above_ceiling)
                    .label_with(button_label_with_key(STEER_NOW, enter_hint))
                    .on_press(move |window: &mut Window| window.promote_queued_prompt(id))
                    .build(kit)
                    .key(card_steer_key(id))
                    .tab_index(-1)
                    .preserve_focus_on_press(true);
                bar = bar.child(steer);
            }
            let edit_hint = format_chord(window.platform, bare_chord(ModelKey::Char('e')));
            let edit = Button::new(EDIT)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(refused)
                .label_with(button_label_with_key(EDIT, edit_hint))
                .on_press(move |window: &mut Window| window.edit_queued_prompt(id))
                .build(kit)
                .key(card_edit_key(id))
                .tab_index(-1)
                .preserve_focus_on_press(true);
            let cancel_chord = format_chord(window.platform, ModelChord::primary('d'));
            let cancel = IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(refused)
                .label(CANCEL)
                .on_press(move |window: &mut Window| window.cancel_queued_prompt(id))
                .build(kit)
                .key(card_cancel_key(id))
                .help(tooltip_with_chord(CANCEL, &cancel_chord))
                .shortcut_hint(cancel_chord)
                .tab_index(-1)
                .preserve_focus_on_press(true);
            bar.child(edit).child(cancel)
        });

        let card = row()
            .key(card_key(id))
            .role("listitem")
            .label(item_label)
            .w_full()
            .min_w(0.0)
            .min_h(32.0)
            .px(10.0)
            .py(4.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .fill(fill)
            .border(1.0, border)
            .preserve_focus_on_press(true)
            .on_hover_change(move |window: &mut Window, over: bool, _| {
                if over {
                    window.queue.hovered = Some(id);
                } else if window.queue.hovered == Some(id) {
                    window.queue.hovered = None;
                }
            })
            .child(content)
            .children(actions);
        list = list.child(card);
    }

    Some(list)
}

/// Keeps the model's `ComposerMode::QueuedPrompts` in step with Rune's focus entering or leaving the queue list (e.g.
/// via `Shift+Tab` from the draft, or `Tab` moving on).
fn handle_focus_change(window: &mut Window, focused: bool, _tx: &mut Tx) {
    if !focused && window.model.command_palette().is_open() {
        window.queue.focused = false;
        return;
    }
    window.queue.focused = focused;
    if focused {
        window.leave_aside();
        window.composer.focused = false;
        window.sidebar.search.focused = false;
        if !matches!(
            window.model.composer_mode(),
            ComposerMode::QueuedPrompts { .. }
        ) {
            window.apply(ClientEvent::Reader(ReaderAct::OpenQueuedPrompts));
        }
    } else if matches!(
        window.model.composer_mode(),
        ComposerMode::QueuedPrompts { .. }
    ) {
        window.apply(ClientEvent::Reader(ReaderAct::CloseComposerMode));
    }
    window.synced_surface = Some(window.model.key_surface());
}

/// Keys while the queued Prompts list holds focus: list keys move, `Return` steers now (or says why not, where the
/// Provider takes no steer), `E` edits, `⌘D` / `Ctrl+D` cancels, and `Esc` returns to the draft (or standing Approval
/// panel). Where nothing done to the Session reaches its Server, the model says why and the list keeps the keys.
fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open() || window.model.key_surface() != KeySurface::QueuedPrompts {
        return false;
    }
    let ComposerMode::QueuedPrompts { selected } = window.model.composer_mode() else {
        return false;
    };
    if ev.key == Key::Escape && bare(ev.mods) {
        return window.handle_escape(tx);
    }
    if let Some(step) = list_step(window.platform, ev) {
        let step = match step {
            ListStep::Previous => QueuedPromptStep::Previous,
            ListStep::Next => QueuedPromptStep::Next,
        };
        window.apply(ClientEvent::Reader(ReaderAct::SelectQueuedPrompt(step)));
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        if !tx.key_repeat() {
            if window.model.refuse_act_on_open_session() {
                return true;
            }
            // Return is inert on a refused steer. On a card offered no steer because its Provider takes none, the
            // model says why where the reader looks, and the keys go back to the draft.
            let refused = window.model.open().reference().and_then(|session| {
                window
                    .model
                    .queued_prompts(session.session_id)
                    .iter()
                    .find(|prompt| prompt.id == selected)
                    .map(|prompt| prompt.refused)
            });
            if refused.is_none_or(|refused| !refused) {
                let applied = window.apply(ClientEvent::Reader(ReaderAct::PromoteSelectedPrompt));
                window.reply(owed::owed(applied));
                window.return_focus_from_queue(tx);
            }
        }
        return true;
    }
    let plain_letter = !(ev.mods.alt || ev.mods.ctrl || ev.mods.cmd || ev.mods.logo);
    if plain_letter && matches!(&ev.key, Key::Text(s) if s.eq_ignore_ascii_case("e")) {
        if !tx.key_repeat() {
            if window.model.refuse_act_on_open_session() {
                return true;
            }
            let applied = window.apply(ClientEvent::Reader(ReaderAct::EditSelectedPrompt));
            window.reply(owed::owed(applied));
            window.return_focus_from_queue(tx);
        }
        return true;
    }
    if chords::matches(window.platform, ev, ModelChord::primary('d')) {
        if !tx.key_repeat() {
            if window.model.refuse_act_on_open_session() {
                return true;
            }
            let applied = window.apply(ClientEvent::Reader(ReaderAct::CancelSelectedPrompt));
            window.reply(owed::owed(applied));
            window.return_focus_from_queue(tx);
        }
        return true;
    }
    false
}

/// Polled each frame from [`crate::composer::poll`]: prunes stale hover ids and keeps Rune's focus aligned with
/// `ComposerMode::QueuedPrompts` when entered programmatically (such as `"Queued prompts"`) or emptied by the Server.
pub(crate) fn poll(window: &mut Window, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(hovered) = window.queue.hovered {
        let still_present = window.model.open().reference().is_some_and(|session| {
            window
                .model
                .queued_prompts(session.session_id)
                .iter()
                .any(|prompt| prompt.id == hovered)
        });
        if !still_present {
            window.queue.hovered = None;
            changed = true;
        }
    }
    let overlay_open = !matches!(window.server, ServerStanding::Attached) || window.overlay_open();
    let want_focus = !overlay_open && window.model.key_surface() == KeySurface::QueuedPrompts;
    if want_focus && !window.queue.focused {
        window.leave_aside();
        window.composer.focused = false;
        window.sidebar.search.focused = false;
        window.queue.focused = true;
        window.synced_surface = Some(KeySurface::QueuedPrompts);
        tx.focus_when_shown(QUEUED_PROMPTS_KEY, true);
        return true;
    }
    if !want_focus && window.queue.focused {
        window.queue.focused = false;
        if !overlay_open
            && window.model.focused_surface() == FocusedSurface::Main
            && !window.model.subagent_picker().is_open()
            && !window.aside_focused
            && !window.sidebar.search.focused
            && !window.choosing_scope_or_machine()
            && window.sidebar.menu.is_none()
            && window.sidebar.unreachable_menu.is_none()
        {
            window.focus_main_foot(tx);
            return true;
        }
    }
    changed
}

impl Window {
    /// Carries out `"Queued prompts"` (`SemanticCommandId::QueuedPromptsOpen`): focuses the queued Prompts list with
    /// the first card selected, or explains why none is queued on the composer line.
    pub(crate) fn open_queued_prompts(&mut self) {
        if let CommandAvailability::Unavailable(reason) = self.model.command_availability(
            SemanticCommandId::QueuedPromptsOpen,
            &AvailabilityContext::for_desktop(),
        ) {
            self.model.say(reason);
            return;
        }
        self.apply(ClientEvent::Reader(ReaderAct::OpenQueuedPrompts));
        self.queue.focused = false;
        self.composer.focused = false;
        self.sidebar.search.focused = false;
    }

    /// Promotes `prompt_id` to steer the working Turn ("Steer now" under the pointer).
    pub(crate) fn promote_queued_prompt(&mut self, prompt_id: PromptId) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::PromoteQueuedPrompt(
            prompt_id,
        )));
        self.reply(owed::owed(applied));
    }

    /// Cancels `prompt_id` (the cross under the pointer).
    pub(crate) fn cancel_queued_prompt(&mut self, prompt_id: PromptId) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::CancelQueuedPrompt(
            prompt_id,
        )));
        self.reply(owed::owed(applied));
    }

    /// Asks the Server to cancel `prompt_id` so that, once confirmed, its text and bindings replace the composer's
    /// draft and whatever was being typed moves into Prompt history ("Edit" under the pointer).
    pub(crate) fn edit_queued_prompt(&mut self, prompt_id: PromptId) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::EditQueuedPrompt(prompt_id)));
        self.reply(owed::owed(applied));
    }

    /// Returns keyboard focus from the queued Prompts list back to the draft (or standing Approval panel).
    fn return_focus_from_queue(&mut self, tx: &mut Tx) {
        self.queue.focused = false;
        self.focus_main_foot(tx);
    }
}
