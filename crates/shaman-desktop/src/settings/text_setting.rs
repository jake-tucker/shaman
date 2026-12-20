//! The row of a Setting holding several lines of text (`chosen_at: Some(Text)`): a bounded multi-line field beneath
//! the row's header, how long its text runs against the most it may, a `Save` that pins the text whole, and, where
//! another Setting leaves the text without effect, a quiet word saying so. The text is shown and kept all the same.
//!
//! What is typed is a draft until it is saved: `Save`, or the platform's primary modifier with `Return`, pins it, and
//! `Esc` gives it up. A save the Server does not answer leaves the draft as it was written, so nothing typed is lost.

use rune::{
    El, Key as RuneKey, KeyEvent, LiveRegion, TextEdit, Tx, auto_grow, col, row, text, text_input,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, ScrollBar, ScrollBarStyle, TextAreaMetrics,
};
use shaman_client_model::chord::{Chord, Key as ModelKey, Modifiers};
use shaman_protocol::{
    EffectiveSettings,
    settings::{SettingChoiceSurface, SettingDescriptor, TextSettingChoice},
};

use super::{
    PendingIntent, ROW_INNER_TAB_INDEX, RowContext, RowPlacement, SETTINGS_LIST_KEY, SettingsView,
    row_control_key, row_inner_button, row_key,
};
use crate::chords::{format_chord, matches as matches_chord, tooltip_with_chord};
use crate::window::Window;

pub(super) const ROW_TEXT_INPUT_KEY_PREFIX: &str = "settings-text-input-";
pub(super) const ROW_TEXT_SAVE_KEY_PREFIX: &str = "settings-text-save-";

/// How many lines the field shows at least, and at most before it scrolls inside.
const LINES: (usize, usize) = (3, 8);
/// What pins the draft from within the field, where `Return` alone breaks a line.
const SAVE_CHORD: Chord = Chord::new(ModelKey::Enter, Modifiers::PRIMARY);

/// Element key for a text Setting's multi-line field.
pub(crate) fn row_text_input_key(setting_key: &str) -> String {
    format!("{ROW_TEXT_INPUT_KEY_PREFIX}{setting_key}")
}

/// Element key for a text Setting's `Save` button.
pub(crate) fn row_text_save_key(setting_key: &str) -> String {
    format!("{ROW_TEXT_SAVE_KEY_PREFIX}{setting_key}")
}

/// Element key for a text Setting's count of characters.
pub(crate) fn row_text_counter_key(setting_key: &str) -> String {
    format!("settings-text-counter-{setting_key}")
}

/// Element key for the word that a text Setting has no effect.
pub(crate) fn row_text_note_key(setting_key: &str) -> String {
    format!("settings-text-note-{setting_key}")
}

/// The text choice of `descriptor`, where it is a text Open Setting.
pub(crate) fn text_choice(descriptor: &SettingDescriptor) -> Option<TextSettingChoice> {
    match descriptor.chosen_at() {
        Some(SettingChoiceSurface::Text(choice)) => Some(choice),
        _ => None,
    }
}

/// How a text row's value is read aloud: that it holds none, or how much it does.
pub(crate) fn text_accessible_value(choice: TextSettingChoice, held: &str) -> String {
    if held.trim().is_empty() {
        "None".to_owned()
    } else {
        format!("{} characters", choice.counter(held))
    }
}

/// One text Setting's row and its schema choice.
#[derive(Clone, Copy)]
pub(super) struct TextTarget {
    pub(super) descriptor: &'static SettingDescriptor,
    pub(super) choice: TextSettingChoice,
}

impl SettingsView {
    /// The text a text Setting holds: that of a pending edit, else the snapshot's.
    pub(super) fn displayed_text(
        &self,
        descriptor: &SettingDescriptor,
        choice: TextSettingChoice,
        settings: &EffectiveSettings,
    ) -> String {
        match self.pending.get(descriptor.key).map(|p| &p.intent) {
            Some(PendingIntent::PinText { text, .. }) => text.clone(),
            Some(PendingIntent::Reset) => choice.seed(&EffectiveSettings::default()),
            _ => choice.seed(settings),
        }
    }

    /// The draft of `key`'s text, where one stands.
    #[cfg(test)]
    pub(crate) fn text_draft(&self, key: &str) -> Option<&TextEdit> {
        self.text_drafts.get(key)
    }

    pub(crate) fn text_draft_mut(&mut self, key: &'static str, held: &str) -> &mut TextEdit {
        self.text_drafts
            .entry(key)
            .or_insert_with(|| TextEdit::new(held))
    }
}

impl Window {
    fn held_text(&self, target: TextTarget) -> String {
        self.settings
            .displayed_text(target.descriptor, target.choice, self.model.settings())
    }

    /// Selects a text row and puts the keys in its field, scrolled into view.
    pub(super) fn focus_text_input(
        &mut self,
        row_index: usize,
        target: TextTarget,
        show_ring: bool,
        tx: &mut Tx,
    ) {
        let key = target.descriptor.key;
        let held = self.held_text(target);
        self.settings
            .set_selected_row(self.settings.group, row_index);
        self.settings.text_draft_mut(key, &held).focused = true;
        let input_key = row_text_input_key(key);
        tx.focus_when_shown(input_key.clone(), show_ring);
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, input_key);
    }

    /// Gives up `setting_key`'s draft and hands the keys back to its row: the first of two steps `Esc` takes out.
    pub(super) fn revert_text_draft(&mut self, setting_key: &str, tx: &mut Tx) {
        self.settings.text_drafts.remove(setting_key);
        self.settings.errors.remove(setting_key);
        let parent = row_key(setting_key);
        tx.focus(parent.clone(), true);
        tx.scroll_into_view_in(self.settings.active_scroll_container_key(), parent);
    }

    /// Pins the draft whole, or says why the Setting refuses it. The draft stands until the Server has answered.
    fn save_text_draft(&mut self, target: TextTarget, tx: &mut Tx) {
        let key = target.descriptor.key;
        let Some(draft) = self.settings.text_drafts.get(key) else {
            return;
        };
        let written = target.choice.normalized(&draft.text);
        if written == self.held_text(target) {
            return;
        }
        match target.choice.accept(&written) {
            Ok(mutation) => {
                self.settings.errors.remove(key);
                self.send_setting_mutation(
                    key,
                    mutation.clone(),
                    PendingIntent::PinText {
                        mutation,
                        text: written,
                    },
                );
                tx.announce(
                    format!("Saved {}", target.choice.label()),
                    LiveRegion::Polite,
                );
            }
            Err(refusal) => {
                let refusal = format!("Couldn't save: {refusal}.");
                self.settings.errors.insert(key, refusal.clone());
                tx.announce(refusal, LiveRegion::Assertive);
            }
        }
    }
}

/// The field, its count and its `Save`, drawn beneath a text row's header.
pub(super) fn controls(
    window: &Window,
    target: TextTarget,
    placement: RowPlacement,
    has_error: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let TextTarget { descriptor, choice } = target;
    let key = descriptor.key;
    let inner_active = placement.inner_controls_active();
    let held = window.held_text(target);
    let untouched;
    let edit = match window.settings.text_drafts.get(key) {
        Some(draft) => draft,
        None => {
            untouched = TextEdit::new(&held);
            &untouched
        }
    };
    let too_long = choice.refusal(&edit.text).is_some();
    let changed = choice.normalized(&edit.text) != held;
    let metrics = kit
        .metrics
        .text_area
        .unwrap_or_else(|| TextAreaMetrics::kit(kit));

    let mut field = text_input(edit, metrics.style)
        .key(row_text_input_key(key))
        .label(choice.label())
        .placeholder(choice.placeholder(), c.text_faint)
        .color(c.text_base)
        .caret(c.text_base, kit.selection())
        .invalid(has_error || too_long)
        .w_full()
        .min_w(0.0)
        .on_edit(move |w: &mut Window| {
            let held = w.held_text(target);
            w.settings.text_draft_mut(key, &held)
        })
        .on_input_change(move |w: &mut Window, _| {
            w.settings.errors.remove(key);
        })
        .on_input_key(move |w: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            if matches_chord(w.platform, ev, SAVE_CHORD)
                || (choice.single_line() && ev.key == RuneKey::Enter)
            {
                if !tx.key_repeat() {
                    w.save_text_draft(target, tx);
                }
                return true;
            }
            if ev.key == RuneKey::Enter {
                let held = w.held_text(target);
                w.settings.text_draft_mut(key, &held).insert("\n");
                w.settings.errors.remove(key);
                return true;
            }
            false
        });
    field = match placement.context {
        RowContext::Group {
            group,
            index,
            selected: true,
            ..
        } => field.tab_index(ROW_INNER_TAB_INDEX).on_focus_change(
            move |w: &mut Window, focused: bool, _| {
                if focused {
                    w.settings.set_selected_row(group, index);
                }
            },
        ),
        RowContext::Group {
            selected: false, ..
        } => field.inert(),
        RowContext::ProviderDetail { .. } => field,
    };

    let mut boxed = col()
        .w_full()
        .min_w(0.0)
        .padding(metrics.padding)
        .radius(8.0)
        .fill(c.bg_base)
        .border(
            1.0,
            if has_error || too_long {
                c.danger.border
            } else {
                c.border_base
            },
        )
        .child(ScrollBar::scroll_bar_styled(
            auto_grow(
                field,
                if choice.single_line() { 1 } else { LINES.0 },
                LINES.1,
            ),
            ScrollBarStyle::from_kit(kit),
        ));
    if !inner_active {
        let row_index = placement.index();
        boxed = boxed.cursor(rune::Cursor::Text).on_background_press(
            move |w: &mut Window, tx: &mut Tx| {
                w.focus_text_input(row_index, target, false, tx);
            },
        );
    }

    let save_hint = format_chord(window.platform, SAVE_CHORD);
    let save = row_inner_button(
        Button::new("Save")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .disabled(!changed || too_long)
            .on_press(move |w: &mut Window, tx: &mut Tx| w.save_text_draft(target, tx))
            .build(kit)
            .key(row_text_save_key(key))
            .help(tooltip_with_chord("Save", &save_hint))
            .shortcut_hint(save_hint),
        placement.context,
    );
    let mut foot = row().w_full().gap(8.0).center_y().child(
        text(choice.counter(&edit.text))
            .key(row_text_counter_key(key))
            .font(kit.ty.small)
            .color(if too_long { c.danger.fg } else { c.text_faint }),
    );
    if let Some(note) = choice.inactive(window.model.settings()) {
        foot = foot.child(
            text(note)
                .key(row_text_note_key(key))
                .font(kit.ty.small)
                .color(c.text_faint)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        );
    } else {
        foot = foot.child(row().grow(1.0));
    }

    let wrap = col()
        .key(row_control_key(key))
        .w_full()
        .gap(6.0)
        .child(boxed)
        .child(foot.child(save));
    if inner_active {
        wrap
    } else {
        wrap.a11y_hidden()
    }
}
