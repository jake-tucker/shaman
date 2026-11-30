//! A Questionnaire standing in the composer's place at the foot of the open Session's column, one Question at a time
//! (spec E5, E10, E16).
//!
//! `Return` validates the current Question and moves to the next (or sends the answers on the last Question);
//! `Shift+Return` goes back a Question; `↑` / `↓` (and `⌃P` / `⌃N` on macOS) step among choices and `Space` selects or
//! toggles one; `⌘O` / `Ctrl+O` omits an optional Question (taking the chord before "Switch workspace"); `⌘D` /
//! `Ctrl+D` declines the Questionnaire; `PageUp` and `PageDown` scroll the Question body; `Esc` dismisses while
//! keeping staged answers; and `Tab` stays Rune's.
//!
//! Written answers (`freeform` / `combine_freeform`) and secret Questions match the TUI: a secret Question masks its
//! input with Rune's secure `TextEdit` and hides selected choices behind `Selection: ••••••••`, never echoing secrets
//! in plaintext in the panel or the Transcript row.

use std::path::Path;

use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey, Modifiers};
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::keys::{FocusedSurface, KeySurface};
use shaman_client_model::questionnaire;
use shaman_client_model::status::StatusRole;
use shaman_client_runtime::owed;
use shaman_protocol::{Activity, Question, QuestionnaireId, QuestionnaireOutcome};

use crate::approval::intervention_chord_label;
use crate::chords::{self, ListStep, button_label_with_key, format_chord, list_step};
use crate::composer::bare;
use crate::platform::Platform;
use crate::theme::{self, Styles};
use crate::window::Window;

#[cfg(test)]
mod tests;

/// Element keys for the Questionnaire panel and its controls.
pub(crate) const QUESTIONNAIRE_PANEL_KEY: &str = "questionnaire-panel";
pub(crate) const QUESTIONNAIRE_HEADER_KEY: &str = "questionnaire-header";
pub(crate) const QUESTIONNAIRE_PROGRESS_KEY: &str = "questionnaire-progress";
pub(crate) const QUESTIONNAIRE_TITLE_KEY: &str = "questionnaire-title";
pub(crate) const QUESTIONNAIRE_COUNT_KEY: &str = "questionnaire-count";
pub(crate) const QUESTIONNAIRE_DISMISS_KEY: &str = "questionnaire-dismiss";
pub(crate) const QUESTIONNAIRE_BODY_KEY: &str = "questionnaire-body";
pub(crate) const QUESTIONNAIRE_TEXT_KEY: &str = "questionnaire-text";
pub(crate) const QUESTIONNAIRE_HINT_KEY: &str = "questionnaire-hint";
pub(crate) const QUESTIONNAIRE_ERROR_KEY: &str = "questionnaire-error";
pub(crate) const QUESTIONNAIRE_CHOICES_KEY: &str = "questionnaire-choices";
pub(crate) const QUESTIONNAIRE_SECRET_SELECTION_KEY: &str = "questionnaire-secret-selection";
pub(crate) const QUESTIONNAIRE_FREEFORM_KEY: &str = "questionnaire-freeform";
pub(crate) const QUESTIONNAIRE_ACTIONS_KEY: &str = "questionnaire-actions";
pub(crate) const QUESTIONNAIRE_DECLINE_KEY: &str = "questionnaire-decline";
pub(crate) const QUESTIONNAIRE_OMIT_KEY: &str = "questionnaire-omit";
pub(crate) const QUESTIONNAIRE_BACK_KEY: &str = "questionnaire-back";
pub(crate) const QUESTIONNAIRE_NEXT_KEY: &str = "questionnaire-next";
pub(crate) const QUESTIONNAIRE_WAY_BACK_KEY: &str = "questionnaire-way-back";

/// Element key for choice `index` (0-based) of the current Question.
pub(crate) fn choice_key(index: usize) -> String {
    format!("questionnaire-choice-{index}")
}

/// Platform wording for `⌘O` / `Ctrl+O` (omit Question), formatted through [`crate::chords`].
pub(crate) fn omit_chord_label(platform: Platform) -> String {
    format_chord(platform, ModelChord::primary('o'))
}

/// Platform wording for `⌘D` / `Ctrl+D` (decline Questionnaire), formatted through [`crate::chords`].
pub(crate) fn decline_chord_label(platform: Platform) -> String {
    format_chord(platform, ModelChord::primary('d'))
}

/// Platform wording for `Shift+Return` (previous Question), formatted through [`crate::chords`].
pub(crate) fn back_chord_label(platform: Platform) -> String {
    format_chord(platform, ModelChord::new(ModelKey::Enter, Modifiers::SHIFT))
}

/// Platform wording for `Return` (next Question / send answers), formatted through [`crate::chords`].
pub(crate) fn next_chord_label(platform: Platform) -> String {
    format_chord(platform, chords::bare_chord(ModelKey::Enter))
}

/// Draws the Questionnaire panel standing in the composer's place for the open Session.
pub(crate) fn view(window: &Window, styles: &Styles) -> El {
    let k = &styles.kit;
    let c = &k.c;
    let Some(Activity::Questionnaire {
        questionnaire: q,
        outcome,
        ..
    }) = window.model.open_questionnaire()
    else {
        return el();
    };
    let Some(panel_draft) = window.model.questionnaire_panel().active_draft() else {
        return el();
    };
    let total_questions = q.questions.len();
    let current_index = panel_draft.current().min(total_questions.saturating_sub(1));
    let Some(question) = q.questions.get(current_index) else {
        return el();
    };
    let Some(question_draft) = panel_draft.question(current_index) else {
        return el();
    };
    let submitting = panel_draft.is_submitting() || *outcome == QuestionnaireOutcome::Submitting;
    let submission_rejected =
        panel_draft.submission_rejected() || *outcome == QuestionnaireOutcome::SubmissionRejected;

    let description = match &question.title {
        Some(title) if !title.trim().is_empty() => format!("{}: {}", title.trim(), question.text),
        _ => question.text.clone(),
    };

    let progress = format!("Question {} of {total_questions}", current_index + 1);
    let mut header = row()
        .key(QUESTIONNAIRE_HEADER_KEY)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(crate::icons::glyph(
            shaman_icons::activity::QUESTIONNAIRE,
            14.0,
            theme::role(k, StatusRole::Warning),
        ))
        .child(
            text(progress)
                .key(QUESTIONNAIRE_PROGRESS_KEY)
                .font(k.ty.ui_medium)
                .color(c.text_base),
        );

    let (status_text, status_color) = if submitting {
        (Some("Submitting…".to_owned()), c.text_muted)
    } else if submission_rejected {
        (
            Some("Answer was not delivered. Review your draft and retry.".to_owned()),
            c.danger.fg,
        )
    } else {
        (
            question
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
            c.text_muted,
        )
    };
    if let Some(status) = status_text {
        header = header.child(
            text(status)
                .key(QUESTIONNAIRE_TITLE_KEY)
                .font(k.ty.small)
                .color(status_color)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    } else {
        header = header.child(el().grow(1.0).min_w(0.0));
    }

    if let Some((position, total)) = window.model.open_questionnaire_position()
        && total > 1
    {
        header = header.child(
            text(format!("{position} of {total}"))
                .key(QUESTIONNAIRE_COUNT_KEY)
                .font(k.ty.small)
                .color(c.text_faint),
        );
    }

    let esc_label = format_chord(window.platform, chords::bare_chord(ModelKey::Esc));
    let dismiss_btn = Button::new("Dismiss question")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .disabled(panel_draft.awaits_confirmation())
        .label_with(button_label_with_key("Dismiss", esc_label))
        .on_press(Window::dismiss_intervention)
        .build(k)
        .key(QUESTIONNAIRE_DISMISS_KEY)
        .preserve_focus_on_press(true);
    header = header.child(dismiss_btn);

    let mut body = col()
        .key(QUESTIONNAIRE_BODY_KEY)
        .w_full()
        .min_w(0.0)
        .max_h(240.0)
        .scroll(ScrollSpec::default())
        .gap(8.0);

    body = body.child(
        text(question.text.clone())
            .key(QUESTIONNAIRE_TEXT_KEY)
            .font(k.ty.body)
            .color(c.text_base)
            .selectable(true)
            .wrap()
            .min_w(0.0),
    );

    if let Some(hint) = question_hint(question) {
        body = body.child(
            text(hint)
                .key(QUESTIONNAIRE_HINT_KEY)
                .font(k.ty.small)
                .color(c.text_faint)
                .wrap()
                .min_w(0.0),
        );
    }

    if let Some(error) = question_draft.error() {
        body = body.child(
            text(error.to_owned())
                .key(QUESTIONNAIRE_ERROR_KEY)
                .font(k.ty.small)
                .color(c.danger.fg)
                .wrap()
                .min_w(0.0),
        );
    }

    if !question.choices.is_empty() {
        let mut choices_col = col()
            .key(QUESTIONNAIRE_CHOICES_KEY)
            .w_full()
            .min_w(0.0)
            .gap(4.0);
        for (index, choice) in question.choices.iter().enumerate() {
            let is_selected = question_draft.is_selected(&choice.id);
            let shown_selected = !question.secret && is_selected;
            let is_cursor = index == question_draft.cursor();
            let recommendation = if choice.recommended
                && !choice.label.to_ascii_lowercase().ends_with("(recommended)")
            {
                " (recommended)"
            } else {
                ""
            };
            let display_label = format!("{}{recommendation}", choice.label);
            let indicator = choice_indicator(question.multiple, shown_selected, is_cursor, k);

            let mut text_col = col().min_w(0.0).grow(1.0).gap(2.0).child(
                text(display_label.clone())
                    .font(if shown_selected || is_cursor {
                        k.ty.ui_medium
                    } else {
                        k.ty.body
                    })
                    .color(if shown_selected || is_cursor {
                        c.text_base
                    } else {
                        c.text_muted
                    })
                    .wrap()
                    .min_w(0.0),
            );
            if let Some(desc) = &choice.description {
                text_col = text_col.child(
                    text(desc.clone())
                        .font(k.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .min_w(0.0),
                );
            }

            let inner = row()
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(8.0)
                .radius(k.radius.md)
                .fill(if is_cursor { c.layer_02 } else { c.bg_base })
                .border(
                    1.0,
                    if is_cursor || shown_selected {
                        c.border_strong
                    } else {
                        c.border_muted
                    },
                )
                .child(indicator)
                .child(text_col);

            let mut item = k
                .interactive(inner)
                .key(choice_key(index))
                .focusable(true)
                .role(if question.multiple {
                    "checkbox"
                } else {
                    "radio"
                })
                .label(display_label)
                .checked(shown_selected)
                .on_focus_change(move |window: &mut Window, focused: bool, _| {
                    if focused {
                        window.questionnaire_focus_choice(index);
                    }
                })
                .on_press(move |window: &mut Window| {
                    window.questionnaire_toggle_choice(Some(index));
                });
            if let Some(desc) = &choice.description {
                item = item.description(desc.clone());
            }
            choices_col = choices_col.child(item);
        }
        body = body.child(choices_col);
    }

    if question.secret && !question_draft.choices().is_empty() {
        body = body.child(
            text("Selection: ••••••••")
                .key(QUESTIONNAIRE_SECRET_SELECTION_KEY)
                .font(k.ty.small)
                .color(c.text_muted),
        );
    }

    if question.freeform {
        let field_label = if question.combine_freeform {
            "Additional text"
        } else if !question.choices.is_empty() {
            "Other"
        } else {
            "Answer"
        };
        let placeholder = if question.secret {
            "Enter secret answer…"
        } else if question.combine_freeform {
            "Add details…"
        } else if !question.choices.is_empty() {
            "Write another answer…"
        } else {
            "Write an answer…"
        };
        let field = text_input(&window.questionnaire_input, k.ty.body)
            .key(QUESTIONNAIRE_FREEFORM_KEY)
            .single_line()
            .label(field_label)
            .placeholder(placeholder, c.text_faint)
            .color(c.text_base)
            .w_full()
            .min_w(0.0)
            .on_edit(|window: &mut Window| &mut window.questionnaire_input)
            .on_input_change(|window: &mut Window, _| window.questionnaire_freeform_edited())
            .on_input_key(handle_freeform_key);
        let boxed = col()
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .child(text(field_label).font(k.ty.small).color(c.text_muted))
            .child(
                el().w_full()
                    .min_w(0.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(k.radius.md)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .child(field),
            );
        body = body.child(boxed);
    }

    let decline_chord = decline_chord_label(window.platform);
    let decline_btn = Button::new("Decline questionnaire")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .disabled(submitting)
        .label_with(button_label_with_key("Decline", decline_chord))
        .on_press(Window::decline_questionnaire)
        .build(k)
        .key(QUESTIONNAIRE_DECLINE_KEY)
        .preserve_focus_on_press(true);

    let mut actions = row()
        .key(QUESTIONNAIRE_ACTIONS_KEY)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(decline_btn);

    if !question.required {
        let omit_chord = omit_chord_label(window.platform);
        let omit_btn = Button::new("Omit question")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .disabled(submitting)
            .label_with(button_label_with_key("Omit", omit_chord))
            .on_press(Window::omit_questionnaire_question)
            .build(k)
            .key(QUESTIONNAIRE_OMIT_KEY)
            .preserve_focus_on_press(true);
        actions = actions.child(omit_btn);
    }

    actions = actions.child(el().grow(1.0).min_w(0.0));

    if current_index > 0 {
        let back_chord = back_chord_label(window.platform);
        let back_btn = Button::new("Previous question")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .disabled(submitting)
            .label_with(button_label_with_key("Back", back_chord))
            .on_press(Window::questionnaire_back)
            .build(k)
            .key(QUESTIONNAIRE_BACK_KEY)
            .preserve_focus_on_press(true);
        actions = actions.child(back_btn);
    }

    let is_last = current_index + 1 >= total_questions;
    let (next_visible, next_accessible) = if is_last {
        (
            "Send",
            if total_questions == 1 {
                "Send answer"
            } else {
                "Send answers"
            },
        )
    } else {
        ("Next", "Next question")
    };
    let next_chord = next_chord_label(window.platform);
    let next_btn = Button::new(next_accessible)
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Small)
        .disabled(submitting)
        .label_with(button_label_with_key(next_visible, next_chord))
        .on_press(Window::questionnaire_advance_or_submit)
        .build(k)
        .key(QUESTIONNAIRE_NEXT_KEY)
        .preserve_focus_on_press(true);
    actions = actions.child(next_btn);

    col()
        .key(QUESTIONNAIRE_PANEL_KEY)
        .role("group")
        .label("Question")
        .description(description)
        .focusable(true)
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(10.0)
        .radius(10.0)
        .fill(c.layer_01)
        .border(1.0, theme::role(k, StatusRole::Warning))
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.surface_entered_from_view(FocusedSurface::Main);
            }
        })
        .on_key_preview(handle_key)
        .on_key(|_: &mut Window, _, _| false)
        .child(header)
        .child(body)
        .child(actions)
}

fn question_hint(question: &Question) -> Option<String> {
    let mut parts = Vec::new();
    if question.multiple && !question.choices.is_empty() {
        parts.push("Select one or more");
    }
    if !question.required {
        parts.push("Optional");
    }
    if question.secret {
        parts.push("Secret answer is hidden");
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn choice_indicator(multiple: bool, selected: bool, cursor: bool, k: &Kit) -> El {
    let c = &k.c;
    let radius = if multiple { 3.0 } else { 7.0 };
    let border_color = if selected || cursor {
        c.border_strong
    } else {
        c.border_base
    };
    let mut box_el = row()
        .w(14.0)
        .h(14.0)
        .mt(2.0)
        .center()
        .radius(radius)
        .border(1.5, border_color)
        .fill(if selected { c.text_base } else { c.bg_base });
    if selected {
        box_el = box_el.child(
            el().w(6.0)
                .h(6.0)
                .radius(if multiple { 1.0 } else { 3.0 })
                .fill(c.bg_base),
        );
    }
    box_el
}

/// Key handler for the freeform text input: blocks typing while the self-presentation guard stands or a submission is
/// in flight; lets Rune handle ordinary editing otherwise.
fn handle_freeform_key(window: &mut Window, _ev: &KeyEvent, _tx: &mut Tx) -> bool {
    window.intervention_is_arming() || window.model.questionnaire_panel().is_submitting()
}

/// Key handler for the Questionnaire panel (`on_key_preview` so keys work whether the panel group, a choice, a button,
/// or the freeform field holds focus). `Tab` is never intercepted and stays Rune's.
fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open()
        || window.model.key_surface() != KeySurface::Intervention
        || window.model.open_questionnaire().is_none()
    {
        return false;
    }

    // PageUp / PageDown scroll the Questionnaire's own body (spec E10).
    if bare(ev.mods) && matches!(ev.key, Key::PageUp | Key::PageDown) {
        let pages = if ev.key == Key::PageUp { -1 } else { 1 };
        tx.scroll_page(QUESTIONNAIRE_BODY_KEY, pages);
        return true;
    }

    let omit = chords::matches(window.platform, ev, ModelChord::primary('o'));
    let decline = chords::matches(window.platform, ev, ModelChord::primary('d'));
    let back = chords::matches(
        window.platform,
        ev,
        ModelChord::new(ModelKey::Enter, Modifiers::SHIFT),
    );
    let advance = bare(ev.mods) && ev.key == Key::Enter;
    let step = list_step(window.platform, ev);
    let space = bare(ev.mods) && matches!(&ev.key, Key::Text(s) if s == " ");

    // While the self-presentation guard stands, swallow every key the panel would act on (including Space and Return)
    // so a mid-keystroke reader cannot choose or submit by accident.
    if window.intervention_is_arming() {
        if omit || decline || back || advance || step.is_some() || space {
            return true;
        }
        return false;
    }

    if omit {
        window.omit_questionnaire_question();
        return true;
    }
    if decline {
        window.decline_questionnaire();
        return true;
    }
    if back {
        window.questionnaire_back();
        return true;
    }
    if advance {
        window.questionnaire_advance_or_submit();
        return true;
    }

    let has_choices = window
        .current_questionnaire_question()
        .is_some_and(|q| !q.choices.is_empty());

    if let Some(dir) = step {
        if !has_choices {
            return false;
        }
        let delta = match dir {
            ListStep::Previous => -1,
            ListStep::Next => 1,
        };
        window.questionnaire_step_choice(delta);
        if let Some(cursor) = window
            .model
            .questionnaire_panel()
            .active_draft()
            .and_then(|draft| draft.current_question().map(|q| q.cursor()))
        {
            let target_key = choice_key(cursor);
            tx.scroll_into_view_in(QUESTIONNAIRE_BODY_KEY, target_key.clone());
            if window.questionnaire_input.focused
                || tx.focused() == Some(QUESTIONNAIRE_FREEFORM_KEY)
            {
                window.questionnaire_input.focused = false;
                tx.focus_when_shown(target_key, false);
            } else if tx
                .focused()
                .is_some_and(|key| key.starts_with("questionnaire-choice-"))
            {
                tx.focus_when_shown(target_key, false);
            }
        }
        return true;
    }

    if space {
        let focused = tx.focused();
        // Let Space type into the freeform text field and activate focused action buttons as Rune normally does.
        if focused == Some(QUESTIONNAIRE_FREEFORM_KEY)
            || window.questionnaire_input.focused
            || matches!(
                focused,
                Some(
                    QUESTIONNAIRE_DISMISS_KEY
                        | QUESTIONNAIRE_DECLINE_KEY
                        | QUESTIONNAIRE_OMIT_KEY
                        | QUESTIONNAIRE_BACK_KEY
                        | QUESTIONNAIRE_NEXT_KEY
                )
            )
        {
            return false;
        }
        if has_choices {
            window.questionnaire_toggle_choice(None);
            return true;
        }
    }

    false
}

impl Window {
    /// Returns the currently visible Question of the open Questionnaire, if any.
    pub(crate) fn current_questionnaire_question(&self) -> Option<&Question> {
        let Activity::Questionnaire { questionnaire, .. } = self.model.open_questionnaire()? else {
            return None;
        };
        let draft = self.model.questionnaire_panel().active_draft()?;
        questionnaire.questions.get(draft.current())
    }

    /// Synchronizes `self.questionnaire_input` with the currently visible Question's staged draft text and `secret`
    /// flag, wiping the buffer whenever no Questionnaire is open.
    pub(crate) fn sync_questionnaire_input(&mut self) {
        let Some(session) = self.model.open().reference().cloned() else {
            self.clear_questionnaire_input();
            return;
        };
        let Some(Activity::Questionnaire { questionnaire, .. }) = self.model.open_questionnaire()
        else {
            self.clear_questionnaire_input();
            return;
        };
        let Some(panel_draft) = self.model.questionnaire_panel().active_draft() else {
            self.clear_questionnaire_input();
            return;
        };
        let current = panel_draft.current();
        let Some(question) = questionnaire.questions.get(current) else {
            self.clear_questionnaire_input();
            return;
        };
        let Some(draft) = panel_draft.question(current) else {
            self.clear_questionnaire_input();
            return;
        };
        let key = (session, questionnaire.id, current);
        let switched = self.questionnaire_input_for.as_ref() != Some(&key);
        let secret = question.secret;
        let expected_text = draft.text().to_owned();
        if switched
            || self.questionnaire_input.is_secure() != secret
            || self.questionnaire_input.text != expected_text
        {
            let focused = !switched && self.questionnaire_input.focused;
            let mut next = rune::TextEdit::default();
            if secret {
                next.set_secure(true);
            }
            next.text = expected_text;
            let end = next.text.len();
            next.set_caret(end);
            next.focused = focused;
            self.questionnaire_input = next;
            self.questionnaire_input_for = Some(key);
        }
    }

    fn clear_questionnaire_input(&mut self) {
        if self.questionnaire_input_for.is_some()
            || !self.questionnaire_input.text.is_empty()
            || self.questionnaire_input.is_secure()
        {
            // Dropping a secure TextEdit wipes its buffer in Rune.
            self.questionnaire_input = rune::TextEdit::default();
            self.questionnaire_input_for = None;
        }
    }

    /// Opens a specific pending Questionnaire (e.g. from its Transcript row), clearing any guard.
    pub(crate) fn open_specific_questionnaire(&mut self, id: QuestionnaireId) {
        if self.refuse_open_session_if_unreachable() {
            return;
        }
        self.intervention_arming = None;
        let applied = self.apply(ClientEvent::Reader(ReaderAct::OpenQuestionnaire(id)));
        self.sync_diffs();
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
        if self.model.open_questionnaire().is_some() {
            self.set_model_focus(FocusedSurface::Main);
            self.intervention_focused = None;
            self.sidebar.search.focused = false;
            self.leave_aside();
            self.model.close_subagent_picker();
        }
    }

    /// Moves the highlighted choice on the current Question by `delta`.
    pub(crate) fn questionnaire_step_choice(&mut self, delta: isize) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireStepChoice(
            delta,
        )));
        self.reply(owed::owed(applied));
    }

    /// Moves the highlighted choice cursor to `index` when Tab focuses choice `index`.
    pub(crate) fn questionnaire_focus_choice(&mut self, index: usize) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireFocusChoice(
            index,
        )));
        self.reply(owed::owed(applied));
    }

    /// Selects or toggles choice `index` (or the current cursor if `None`).
    pub(crate) fn questionnaire_toggle_choice(&mut self, index: Option<usize>) {
        if self.intervention_is_arming() {
            return;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireToggleChoice(
            index,
        )));
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
    }

    /// Propagates freeform text edits from `self.questionnaire_input` into the model.
    pub(crate) fn questionnaire_freeform_edited(&mut self) {
        if self.intervention_is_arming() {
            self.sync_questionnaire_input();
            return;
        }
        let text = questionnaire::QuestionText::new(self.questionnaire_input.text.clone());
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireSetText(text)));
        self.reply(owed::owed(applied));
    }

    /// Omits the current Question when permitted (`⌘O` / `Ctrl+O`).
    pub(crate) fn omit_questionnaire_question(&mut self) {
        if self.intervention_is_arming() {
            return;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireOmit));
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
    }

    /// Steps back to the previous Question (`Shift+Return`).
    pub(crate) fn questionnaire_back(&mut self) {
        if self.intervention_is_arming() {
            return;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireBack));
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
    }

    /// Advances to the next Question or validates and submits the answers on the last Question (`Return`).
    pub(crate) fn questionnaire_advance_or_submit(&mut self) {
        if self.intervention_is_arming() {
            return;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireAdvanceOrSubmit));
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
    }

    /// Declines the standing Questionnaire (`⌘D` / `Ctrl+D`).
    pub(crate) fn decline_questionnaire(&mut self) {
        if self.intervention_is_arming() {
            return;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::QuestionnaireDecline));
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
    }
}

/// Way-back wording for the composer line when pending Questionnaires exist and no Intervention is currently open.
pub(crate) fn way_back_text(count: usize, platform: Platform) -> String {
    let chord = intervention_chord_label(platform);
    if count == 1 {
        format!("Questionnaire pending · Press {chord} to answer")
    } else {
        format!("{count} questionnaires pending · Press {chord} to answer")
    }
}

/// Accessible label for the Questionnaire way-back button on the composer line.
pub(crate) fn way_back_label(count: usize, platform: Platform) -> String {
    let chord = intervention_chord_label(platform);
    if count == 1 {
        format!("Open pending questionnaire ({chord})")
    } else {
        format!("Open pending questionnaires ({chord})")
    }
}

/// Summary line for a Questionnaire row in the Transcript: what was asked and how it was answered.
pub(crate) fn transcript_row_text(activity: &Activity, _workspace: &Path) -> String {
    questionnaire::transcript_row_text(activity)
}
