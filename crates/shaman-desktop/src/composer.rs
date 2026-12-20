//! The composer at the foot of the open Session's column, and in the middle of the Landing ([`composer`], one element
//! wherever it stands): Rune's multiline editor, not a rich field (which would bind ⌘B and ⌘I itself), in a box that
//! grows with its draft, with the composer line over it and one button at its right.
//!
//! The keys are taken in the field's own key hook ([`key`]), which Rune runs before its editor sees them. Return
//! sends, or steers a working Turn; Alt+Return queues; Shift+Return, Ctrl+Return and Ctrl+J are a new line, and so is
//! ⌘Return on a Mac. Esc never leaves the field and never clears a draft: once, where there is something to interrupt,
//! it arms the interrupt, which the composer line then says in the model's words; a second stops, held Esc repeats
//! nothing, and any other key disarms. An armed interrupt lapses when the model says, timed on Rune's frame clock
//! ([`poll`]). Nothing clears a draft by key.
//!
//! The keys rest in the field while the reader reads, so a press on the Transcript leaves them there, and a selection
//! made in the Transcript is the latest of the two: it collapses one in the field ([`Window::transcript_selected`]),
//! and ⌘C or Ctrl+C with nothing selected in the field copies what is selected in the Transcript. ⌘A and Shift with an
//! arrow act on the draft, not on a selection in the Transcript, since the field holds the keys; what a screen reader
//! and the keyboard reach in the Transcript is E16's.
//!
//! Prompt history hangs on the
//! draft's ends: ↑ with the caret at the very start recalls the Prompt before, ↓ at the very end the one after, since a
//! hook is told the caret's offset and not the wrapped row it stands on, and Rune's editor takes the caret to the
//! start on ↑ from the first row and to the end on ↓ from the last. PageUp and PageDown page the Transcript, and ⌘↓
//! (Ctrl+End off a Mac) follows the latest once the caret is at the draft's end. Tab is Rune's, and leaves the field
//! for the button.
//!
//! Who holds a draft: the editor holds it while it is edited, and the model holds its text and spans, handed over at
//! each change (`Window::composed`); the model hands a draft back where it changes one itself, as a recall or a send
//! does (`Window::show_draft`, [`Window::hand_draft_over`]). Where the view under the field is replaced the window
//! sets the editor's focus again, since Rune hands focus on; the button keeps focus where it was when pressed.
//!
//! What later surfaces add here stands in its own place: the completion list as the head of the box, hung from a
//! holder of no height over it (#870); the tray of pictures at the head of the box, a paste and a drop (#871); the
//! queued Prompts' cards over the composer (#872); an Approval in the composer's place (#873); and the reading under
//! the field beside the button (E7).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use rune::{Chord, KeyPlatform, PillStyle};
use rune::{
    Cursor, El, Key, KeyEvent, LiveRegion, Mods, Tx, auto_grow, col, el, icon, row, text,
    text_input,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, ScrollBar, ScrollBarStyle, TextAreaMetrics,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::draft::DraftKey;
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::keys::{ComposerAct, ComposerMode, FocusedSurface};
use shaman_client_model::model_picker::{FROM_NEXT_TURN, PostureStatus};
use shaman_client_runtime::owed;
use shaman_protocol::PromptDelivery;

use crate::approval::{APPROVAL_WAY_BACK_KEY, way_back_label, way_back_text};
use crate::chords::{ListStep, command_label, list_step, tooltip_with_chord};
use crate::icons;
use crate::platform::Platform;
use crate::theme::{self, Styles};
use crate::transcript::COLUMN;
use crate::window::Window;

pub(crate) mod attachments;
#[cfg(test)]
mod attachments_tests;
pub(crate) mod completion;
#[cfg(test)]
mod completion_tests;
pub(crate) mod queue;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod tests;

pub(crate) use attachments::ComposerAttachments;
pub(crate) use completion::{ComposerCompletion, ComposerPills, PillKind, SkillCatalogState};
pub(crate) use queue::QueueView;

/// What the composer says while it is empty.
pub(crate) const PLACEHOLDER: &str = "Type a prompt, run a /command, use a $skill";

/// What the composer's button says: what Return does, sending, steering the Turn at work or queueing for it where its
/// Provider takes no steer, or stopping what works.
pub(crate) const SEND: &str = "Send";
pub(crate) const STEER: &str = "Steer";
pub(crate) const QUEUE: &str = "Queue";
pub(crate) const STOP: &str = "Stop";

/// The key Stop is pressed by, printed on it and said by the composer line, and what Stop reads once one press has
/// armed the interrupt.
pub(crate) const STOP_KEY: &str = "esc";
pub(crate) const STOP_ARMED: &str = "esc again";

/// How far the composer stands from the pane's sides and foot, in points.
const INSET_X: f32 = 24.0;
const INSET_BOTTOM: f32 = 16.0;

/// How many lines the field shows at least, and at most before it scrolls inside.
const LINES: (usize, usize) = (1, 8);

/// Where the caret stands in a draft the model hands over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Caret {
    Start,
    End,
}

/// The composer at the foot of the Session Content Column, no wider than its cap: the composer line, then the box
/// holding the field and, under it at its right, the button.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    // It stands in the Session Content Column, no wider than its cap.
    col()
        .w_full()
        .px(INSET_X)
        .pb(INSET_BOTTOM)
        .items_center()
        .child(composer(window, kit).max_w(COLUMN))
}

/// The foot of an open Session's content column: queued Prompts (on non-Subagent
/// Sessions) and the docked Subagent Picker (while open) stacked above the
/// standing Approval panel (in the composer's or Subagent bar's place), the
/// Subagent bar (for a Subagent's Session), or the composer itself.
pub(crate) fn session_foot(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let mut stack = col()
        .key("session-foot")
        .w_full()
        .max_w(COLUMN)
        .gap(8.0)
        .instant_changes();
    if !window.model.is_subagent_session()
        && let Some(queue) = queue::queued_prompts(window, kit)
    {
        stack = stack.child(queue);
    }
    if let Some(picker) = crate::subagent::picker_view(window, kit) {
        stack = stack.child(picker);
    }
    if window.model.open_approval().is_some() {
        stack = stack
            .child(line(window, kit))
            .child(crate::approval::view(window, styles));
    } else if window.model.open_questionnaire().is_some() {
        stack = stack
            .child(line(window, kit))
            .child(crate::questionnaire::view(window, styles));
    } else if crate::subagent::resolved_bar(window).is_some() {
        if let Some(unreachable) = crate::unreachable::composer_banner(window, kit) {
            stack = stack.child(unreachable);
        }
        stack = stack
            .children(crate::restricted::stale_line(window, kit))
            .child(line(window, kit))
            .child(crate::subagent::bar_view(window, kit));
    } else {
        stack = stack.child(composer(window, kit));
    }
    col()
        .w_full()
        .px(INSET_X)
        .pb(INSET_BOTTOM)
        .items_center()
        .child(stack)
}

/// The pill a Skill Invocation or an uploaded Attachment's label is drawn as, in the composer and in the Prompt it is
/// sent as (`transcript::prompt_with_attachments`).
pub(crate) fn bound_pill(kit: &Kit) -> PillStyle {
    PillStyle::new()
        .bg(kit.c.info.bg)
        .fg(kit.c.info.fg)
        .radius(5.0)
}

/// The composer as it stands wherever it stands, at a Session's foot or on the Landing, as wide as it is given: the
/// composer line, then the box holding the field and, under it at its right, the button. It is one element under one
/// key wherever it stands, its field's own model holding the keys as it moves.
///
/// Where its Server lets nothing be sent there, a line saying why stands in its place ([`crate::restricted`]), and over
/// a composer whose Session runs past this side's limit stands what brings it down.
pub(crate) fn composer(window: &Window, kit: &Kit) -> El {
    if let Some(bar) = crate::restricted::bar(window, kit) {
        return col()
            .key("composer-foot")
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .children(crate::unreachable::composer_banner(window, kit))
            .child(line(window, kit))
            .child(bar);
    }
    let completion_open = window.composer_completion.is_visible();
    let draft_key = window.model.draft_in_view();
    // From an issue, the Landing's composer left empty asks for the issue in these very words.
    let issue_prompt = (draft_key == DraftKey::Landing && window.model.provisional().is_none())
        .then(|| window.model.landing().beginning_prompt())
        .flatten();
    let issue_pills: HashSet<String> = window
        .model
        .drafts()
        .get(&draft_key)
        .map(|draft| {
            let issues = draft.skill_issues();
            window
                .composer
                .pills()
                .filter(|(span, _)| issues.iter().any(|issue| issue.span == *span))
                .map(|(_, id)| id.to_owned())
                .collect()
        })
        .unwrap_or_default();
    let bound = bound_pill(kit);
    let danger_bg = kit.c.danger.bg;
    let danger_fg = kit.c.danger.fg;
    let neutral_bg = kit.c.layer_02;
    let neutral_fg = kit.c.text_base;
    let muted_fg = kit.c.text_muted;
    let border_base = kit.c.border_base;
    // Pills absent from the editor remain registered for undo. Only keep
    // clipboard text and link metadata for the ones currently visible.
    let mut pill_kinds = HashMap::new();
    let mut pill_copy_map = HashMap::new();
    let mut reference_icons = HashMap::new();
    let mut links = Vec::new();
    for (range, id) in window.composer.pills() {
        if let Some(kind) = window.composer_pills.kind_of(id) {
            pill_kinds.insert(id.to_owned(), kind);
        }
        if let Some(target) = window.composer_pills.reference(id) {
            reference_icons.insert(id.to_owned(), reference_icon(target));
            links.push(reference_link(range, target));
            pill_copy_map.insert(id.to_owned(), target.url.clone());
        } else if let Some(paste) = window.composer_pills.paste(id) {
            pill_copy_map.insert(id.to_owned(), paste.text.clone());
        }
    }

    let area_metrics = kit
        .metrics
        .text_area
        .unwrap_or_else(|| TextAreaMetrics::kit(kit));

    let labels = window
        .composer
        .pills()
        .filter_map(|(span, id)| {
            if pill_kinds.get(id) != Some(&PillKind::Model) {
                return None;
            }
            let label = window
                .model
                .model_mention_label(&window.composer.text[span.clone()])?;
            Some((span, label))
        })
        .collect::<Vec<_>>();
    let style = if labels.is_empty() {
        area_metrics.style
    } else {
        area_metrics.style.family(icons::WITH_SYMBOLS)
    };
    // Rune only paints an input pill when its display and source lengths
    // match. Decorations follow the replacement even when its size changes.
    let highlights = labels
        .iter()
        .filter(|(span, label)| span.len() != label.len())
        .map(|(span, _)| {
            rune::Span::new(span.start, span.end)
                .color(kit.c.info.fg)
                .bg(kit.c.info.bg, 2.0)
        })
        .collect::<Vec<_>>();
    let mut field = text_input(&window.composer, style)
        .replace_ranges(labels)
        .decorations(highlights)
        .span_radius(5.0)
        .key("composer")
        .label("Prompt")
        .placeholder(
            issue_prompt
                .clone()
                .unwrap_or_else(|| PLACEHOLDER.to_owned()),
            // What would be sent is there to be read, not only to hint.
            if issue_prompt.is_some() {
                kit.c.text_muted
            } else {
                kit.c.text_faint
            },
        )
        .color(kit.c.text_base)
        .caret(kit.c.text_base, kit.selection())
        .w_full()
        .min_w(0.0)
        .expanded(completion_open)
        .pill_style(move |id| {
            if issue_pills.contains(id) {
                return PillStyle::new().bg(danger_bg).fg(danger_fg).radius(5.0);
            }
            match pill_kinds.get(id).copied() {
                Some(PillKind::AttachmentUploading) => PillStyle::new()
                    .bg(neutral_bg)
                    .fg(muted_fg)
                    .ring(border_base, 1.0)
                    .radius(5.0),
                Some(PillKind::Paste) => PillStyle::new()
                    .bg(neutral_bg)
                    .fg(neutral_fg)
                    .ring(border_base, 1.0)
                    .radius(5.0),
                Some(
                    PillKind::Model
                    | PillKind::Skill
                    | PillKind::Reference
                    | PillKind::AttachmentUploaded,
                )
                | None => bound,
            }
        })
        .pill_copy_text(move |id| pill_copy_map.get(id).cloned())
        .on_edit(|window: &mut Window| &mut window.composer)
        .on_input_change(|window: &mut Window, tx| {
            window.composed();
            completion::reveal_active(window, tx);
        })
        .on_input_selection(|window: &mut Window, tx| {
            let before = window.composer_completion.active_row_key();
            window.composer_selection_changed();
            if window.composer_completion.active_row_key() != before {
                completion::reveal_active(window, tx);
            }
        })
        .on_input_paste(|window: &mut Window, content, _| window.handle_paste_content(content))
        .on_pill_secondary(|window: &mut Window, id, press, tx| {
            window.handle_pill_secondary(id, press, tx)
        })
        .on_input_key(key);
    if completion_open {
        if window.composer_completion.has_list() {
            field = field.controls(completion::COMPLETION_LIST_KEY);
        }
        if let Some(active_key) = window.composer_completion.active_row_key() {
            field = field.active_descendant(active_key);
        }
    }
    if !links.is_empty() {
        field = field
            .pill_icon(move |id| reference_icons.get(id).copied())
            .link_menu(false);
        for link in links {
            field = field.link(link);
        }
    }
    let field_viewport = ScrollBar::scroll_bar_styled(
        auto_grow(field, LINES.0, LINES.1),
        ScrollBarStyle::from_kit(kit),
    );
    let field_wrap = col()
        .w_full()
        .min_w(0.0)
        .padding(area_metrics.padding)
        .child(field_viewport);
    let foot = row()
        .key("composer-row")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .justify_between()
        .center_y()
        .child(agent_reading(window, kit))
        .child(button(window, kit));
    let mut boxed = col()
        .key("composer-box")
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .corners(if completion_open {
            [0.0, 0.0, 10.0, 10.0]
        } else {
            [10.0, 10.0, 10.0, 10.0]
        })
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        // Workaround over Rune at rev `07bf8c5`: records `composer-box`'s top Y so
        // `completion::panel` can clamp its height below `BAND` inside a zero-height
        // `.pin(...)` holder; see `completion::panel` for the upstream `El::anchored_fit`
        // capability that removes this measurement.
        .on_layout(|window: &mut Window, rect| {
            window.composer_box_top = rect[1];
        })
        // A press anywhere in the box puts the keys in the field: on its padding, beside the button, or on the button
        // disabled, which takes no press of its own.
        .preserve_focus_on_press(true)
        .on_press(|window: &mut Window| {
            window.leave_aside();
            window.composer.focused = true;
        });
    if let Some(tray) = attachments::tray(window, kit) {
        boxed = boxed.child(tray);
    }
    let boxed = boxed.child(field_wrap).child(foot);
    let box_with_completion = col()
        .key("composer-frame")
        .w_full()
        .min_w(0.0)
        .gap(0.0)
        .animated_changes()
        .child(completion::holder(window, kit))
        .child(boxed);
    let mut foot_col = col()
        .key("composer-foot")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.surface_entered_from_view(FocusedSurface::Main);
            }
        });
    if let Some(unreachable) = crate::unreachable::composer_banner(window, kit) {
        foot_col = foot_col.child(unreachable);
    }
    foot_col
        .children(crate::restricted::above_ceiling(window, kit))
        .child(line(window, kit))
        .child(box_with_completion)
}

/// The composer line, which says a refusal, a dismissed Intervention's way back, and what else the model has to say
/// of the composer. It is a polite status region, standing whether or not it says anything so that what it comes to
/// say is announced.
fn line(window: &Window, kit: &Kit) -> El {
    let mut region = col()
        .key("composer-status")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .role("status")
        .live_region(LiveRegion::Polite);
    // An interrupt armed, or held for the Session a claim asked for, says so in the model's words, whatever the button
    // stands for; otherwise the model's own line, or the warning standing over a draft its Provider can't take.
    let said = window
        .model
        .interrupt_armed_said(STOP_KEY)
        .or_else(|| window.model.interrupt_requested_said())
        .or_else(|| {
            window
                .model
                .composer_notice()
                .map(std::borrow::Cow::into_owned)
        })
        // Said already by the line in the composer's place.
        .filter(|said| window.model.why_no_composer().as_ref() != Some(said));
    if let Some(said) = said {
        region = region.child(
            text(said)
                .key("composer-line")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    if !window.model.has_open_intervention()
        && let Some((key, glyph, prompt, label)) = intervention_way_back(window)
    {
        let way_back = kit
            .interactive(
                row()
                    .w_full()
                    .min_w(0.0)
                    .px(6.0)
                    .py(4.0)
                    .gap(6.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .child(crate::icons::glyph(
                        glyph,
                        12.0,
                        theme::role(kit, shaman_client_model::status::StatusRole::Warning),
                    ))
                    .child(
                        text(prompt)
                            .font(kit.ty.small_medium)
                            .color(kit.c.text_base)
                            .wrap()
                            .min_w(0.0),
                    ),
            )
            .key(key)
            .role("button")
            .label(label)
            .on_press(|window: &mut Window| {
                window.open_or_cycle_intervention();
            });
        region = region.child(way_back);
    }
    region
}

/// Key, icon glyph, visible wording, and accessible label for the composer line's dismissed-Intervention way back.
/// When both Approvals and Questionnaires are pending, counts each kind and matches the oldest Intervention
/// that `⌘I` / `Ctrl+I` (or pressing the way back) will open first.
fn intervention_way_back(window: &Window) -> Option<(&'static str, char, String, String)> {
    let pending = window.model.pending_interventions();
    let oldest = *pending.first()?;
    let approvals = window.model.pending_approval_count();
    let questionnaires = window.model.pending_questionnaire_count();
    let platform = window.platform;
    Some(match (approvals, questionnaires) {
        (a, 0) => (
            APPROVAL_WAY_BACK_KEY,
            shaman_icons::activity::APPROVAL,
            way_back_text(a, platform),
            way_back_label(a, platform),
        ),
        (0, q) => (
            crate::questionnaire::QUESTIONNAIRE_WAY_BACK_KEY,
            shaman_icons::activity::QUESTIONNAIRE,
            crate::questionnaire::way_back_text(q, platform),
            crate::questionnaire::way_back_label(q, platform),
        ),
        (a, q) => {
            let chord = crate::approval::intervention_chord_label(platform);
            let approvals = if a == 1 { "approval" } else { "approvals" };
            let questionnaires = if q == 1 {
                "questionnaire"
            } else {
                "questionnaires"
            };
            let (key, glyph) = match oldest {
                shaman_client_model::approval::InterventionId::Approval(_) => {
                    (APPROVAL_WAY_BACK_KEY, shaman_icons::activity::APPROVAL)
                }
                shaman_client_model::approval::InterventionId::Questionnaire(_) => (
                    crate::questionnaire::QUESTIONNAIRE_WAY_BACK_KEY,
                    shaman_icons::activity::QUESTIONNAIRE,
                ),
            };
            (
                key,
                glyph,
                format!("{a} {approvals}, {q} {questionnaires} pending · Press {chord} to open"),
                format!("Open pending {approvals} and {questionnaires} ({chord})"),
            )
        }
    })
}

/// The one reading under the composer's field (spec E7): the Provider's glyph, the Model and its Model Options,
/// `"from the next turn"` when changed while a Turn works, then the Approval Posture in plain words and its
/// application status (`"applying…"`, `"posture from the next turn"`, or `"posture not applied"` with `"Try again"`).
/// Pressing it opens the Model Picker, except where disabled (Provisional Session, Subagent Session, or Unreachable
/// Remote).
fn agent_reading(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let reading = window.model.composer_agent_reading();
    let selection_text = reading.selection_parts.join(" · ");
    let picker_open = window.model.model_picker().is_open();

    let mut spoken = vec![selection_text.clone()];
    if reading.from_next_turn {
        spoken.push(FROM_NEXT_TURN.to_owned());
    }
    if let Some(posture) = &reading.posture_words {
        spoken.push(posture.clone());
    }
    if let Some(status) = reading.posture_status {
        spoken.push(status.text().to_owned());
    }

    let mut inner = row()
        .key("composer-agent-reading")
        .role("button")
        .label(spoken.join(", "))
        .shrink()
        .min_w(0.0)
        .h(24.0)
        .px(7.0)
        .gap(6.0)
        .center_y()
        .radius(kit.radius.md)
        .border(1.0, c.border_muted);

    if picker_open {
        inner = inner.fill(c.layer_03);
    }

    if let Some(glyph) = reading.provider_glyph {
        inner = inner.child(icons::glyph(
            glyph,
            12.0,
            if reading.interactive {
                c.icon_muted
            } else {
                c.icon_faint
            },
        ));
    }

    inner = inner.child(
        text(selection_text)
            .key("composer-agent-selection")
            .font(kit.ty.small)
            .color(if reading.interactive {
                c.text_muted
            } else {
                c.text_faint
            })
            .truncate()
            .min_w(0.0),
    );

    if let Some(posture) = reading.posture_words {
        inner = inner
            .child(el().w(1.0).h(12.0).fill(c.border_base).a11y_hidden())
            .child(icons::glyph(
                shaman_icons::activity::APPROVAL,
                12.0,
                if reading.posture_unknown {
                    c.warning.fg
                } else if reading.interactive {
                    c.icon_muted
                } else {
                    c.icon_faint
                },
            ))
            .child(
                text(posture)
                    .key("composer-agent-posture")
                    .font(kit.ty.small)
                    .color(if reading.posture_unknown {
                        c.warning.fg
                    } else if reading.interactive {
                        c.text_muted
                    } else {
                        c.text_faint
                    })
                    .nowrap(),
            );
    }

    if reading.interactive {
        inner = inner.child(icon(kit.glyph.chevron_down, 11.0).color(c.icon_faint));
    }

    let reading_el = if reading.interactive {
        let button = kit
            .interactive(inner)
            .expanded(picker_open)
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(true)
            .on_press(Window::open_model_picker);
        if let Some(chord) = command_label(window.platform, SemanticCommandId::ModelList) {
            button.help(tooltip_with_chord("Choose model and posture", &chord))
        } else {
            button.help("Choose model and posture")
        }
    } else {
        inner.aria_disabled(true)
    };

    let mut container = row()
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(reading_el);

    if reading.from_next_turn {
        container = container.child(
            text(FROM_NEXT_TURN)
                .key("composer-agent-next-turn")
                .font(kit.ty.small)
                .color(c.info.icon)
                .nowrap(),
        );
    }

    if let Some(status) = reading.posture_status {
        let status_color = match status {
            PostureStatus::Failed { .. } => c.danger.fg,
            PostureStatus::Applying | PostureStatus::NextTurn => c.text_muted,
        };
        container = container.child(
            text(status.text())
                .key("composer-posture-status")
                .font(kit.ty.small)
                .color(status_color)
                .nowrap(),
        );
    }

    if matches!(
        reading.posture_status,
        Some(PostureStatus::Failed { can_retry: true })
    ) && reading.interactive
    {
        container = container.child(
            Button::new(crate::landing::TRY_AGAIN)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(Window::retry_approval_posture)
                .build(kit)
                .key("composer-posture-retry")
                .preserve_focus_on_press(true),
        );
    }

    container
}

/// The one button, as the model reads it: Stop with nothing typed where there is something to interrupt, reading
/// "esc again" once Esc has armed it, the Provisional Session on its way among them; "Try again" with nothing typed
/// where the Session the Landing's Prompt asked for was refused; otherwise what Return does, Steer where a Turn is at
/// work and Send where none is, disabled where the model would send nothing, as while the Session in view is on its way
/// or failed to open. A press leaves the keys where they were.
fn button(window: &Window, kit: &Kit) -> El {
    let reading = window.model.composer_button();
    let button = match reading.act {
        ComposerAct::Stop { armed } => {
            let keys = if armed { STOP_ARMED } else { STOP_KEY }.to_owned();
            Button::new(STOP)
                .variant(if armed {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Outline
                })
                // Its key in words, fainter than its name, where a shortcut's label would draw Esc as a glyph.
                .label_with(move |font, ink| {
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(text(STOP).font(font).color(ink))
                        .child(
                            text(keys)
                                .key("composer-button-keys")
                                .font(font)
                                .color(ink)
                                .opacity(0.6),
                        )
                })
                .on_press(Window::stop)
        }
        ComposerAct::Steer => Button::new(STEER)
            .variant(ButtonVariant::Contrast)
            .on_press(|window: &mut Window, tx: &mut Tx| {
                window.submit_tx(PromptDelivery::Steer, tx)
            }),
        // The Provider takes no steer, so what Return sends waits for the Turn at work to end.
        ComposerAct::Queue => Button::new(QUEUE)
            .variant(ButtonVariant::Contrast)
            .on_press(|window: &mut Window, tx: &mut Tx| {
                window.submit_tx(PromptDelivery::Queue, tx)
            }),
        ComposerAct::Send => Button::new(SEND).variant(ButtonVariant::Contrast).on_press(
            |window: &mut Window, tx: &mut Tx| window.submit_tx(PromptDelivery::Steer, tx),
        ),
        // The interrupt is held for the Session a claim asked for: Stop, saying so in the model's words, with nothing
        // more to press.
        ComposerAct::Interrupting => {
            let said = window.model.interrupt_requested_said().unwrap_or_default();
            Button::new(STOP)
                .variant(ButtonVariant::Outline)
                .label_with(move |font, ink| {
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(text(STOP).font(font).color(ink))
                        .child(
                            text(said)
                                .key("composer-button-keys")
                                .font(font)
                                .color(ink)
                                .opacity(0.6),
                        )
                })
        }
        ComposerAct::Retry => Button::new(crate::landing::TRY_AGAIN)
            .variant(ButtonVariant::Contrast)
            .on_press(Window::try_again),
    };
    let uploading = window.has_uploading_attachments_in_view()
        && matches!(
            reading.act,
            ComposerAct::Send | ComposerAct::Steer | ComposerAct::Queue
        );
    button
        .control_size(ControlSize::Small)
        .disabled(!reading.enabled || uploading)
        .build(kit)
        .key("composer-button")
        .preserve_focus_on_press(true)
}

/// The platform's keys, as Rune resolves a chord for it.
pub(crate) fn keys_of(platform: Platform) -> KeyPlatform {
    match platform {
        Platform::Mac => KeyPlatform::Mac,
        Platform::Windows => KeyPlatform::Windows,
        Platform::Linux => KeyPlatform::Linux,
    }
}

/// Whether `ev` is `chord` as the window's platform says it.
pub(super) fn is(window: &Window, ev: &KeyEvent, chord: &str) -> bool {
    Chord::parse(chord).is_ok_and(|chord| chord.matches_on(ev, keys_of(window.platform)))
}

/// Whether no modifier is held with the key.
pub(crate) fn bare(mods: Mods) -> bool {
    !(mods.shift || mods.alt || mods.ctrl || mods.cmd || mods.logo)
}

/// The composer's key hook, which Rune runs before its editor sees a key: whether the composer took it.
pub(crate) fn key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    window.leave_aside();
    // Esc never leaves the field and never clears the draft; E10's priority chain is handled centrally.
    if ev.key == Key::Escape {
        return window.handle_escape(tx);
    }
    // Any other key disarms the interrupt, and then does what it does.
    window.disarm();
    if window.composer_completion.is_visible() {
        if let Some(step) = list_step(window.platform, ev) {
            match step {
                ListStep::Previous => window.composer_completion.select_previous(),
                ListStep::Next => window.composer_completion.select_next(),
            }
            completion::reveal_active(window, tx);
            return true;
        }
        if bare(ev.mods) && matches!(ev.key, Key::Enter | Key::Tab) {
            if (ev.key == Key::Tab || window.composer_completion.accepts_enter())
                && window.accept_completion(tx)
            {
                return true;
            }
            if ev.key == Key::Tab {
                return false;
            }
        }
    }
    if ev.key == Key::Enter {
        let mods = ev.mods;
        if mods.shift || mods.ctrl || mods.cmd || mods.logo {
            window.new_line();
        } else if mods.alt {
            window.submit_tx(PromptDelivery::Queue, tx);
        } else {
            window.submit_tx(PromptDelivery::Steer, tx);
        }
        return true;
    }
    if is(window, ev, "ctrl+j") {
        window.new_line();
        return true;
    }
    let caret = window.composer.focus;
    let collapsed = window.composer.anchor == caret;
    // The keys rest in the field while the reader selects in the Transcript, so with nothing selected in the field the
    // copy chord copies what is selected there, which the field would otherwise take and copy nothing of. It copies the
    // selection's text, as the Transcript's own "Copy" does: the HTML Rune writes beside it when it copies a selection
    // itself is Rune's own (`RuntimeCore::copy_html`), and an app is handed none. Rune giving a selection's HTML to an
    // app (on `TextSelection`, or a `Tx` act that copies the selection as Rune does) removes this difference.
    if collapsed
        && is(window, ev, "mod+c")
        && let Some(selected) = tx.text_selection()
    {
        let selected = window.copy_selection_text(selected);
        window.services.clipboard.copy(tx, selected);
        return true;
    }
    let at_end = collapsed && caret == window.composer.text.len();
    if let Some(step) = list_step(window.platform, ev) {
        match step {
            ListStep::Previous if collapsed && caret == 0 => return window.recall(true),
            ListStep::Next if at_end => {
                if window.recall(false) {
                    return true;
                }
                if window.composer.text.is_empty() {
                    return window.open_subagent_picker();
                }
                return false;
            }
            _ => {}
        }
    }
    // Follow latest, once the caret is at the draft's end; before then the chord takes the caret there, as the
    // editor's own.
    crate::transcript::nav::scroll_key(window, ev, tx, at_end)
}

/// An interrupt armed, as the window times its lapse on Rune's frame clock: when the model says it lapses, and the
/// frame clock's reading as the window first saw it armed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Armed {
    lapses_at: Instant,
    seen_at: f64,
}

/// What the window does at the start of every frame for the composer, at `clock`, Rune's frame clock: an interrupt
/// armed lapses as long after the window saw it armed as the model gives it, measured on that clock, when the model
/// settles the composer's mode at a moment dated at the lapse it named. So a test passes the time as the `dt` of its frames, and nothing reads
/// the wall. Answers whether anything changed.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let mut changed = queue::poll(window, tx);
    changed |= window.composer_attachments.poll_previews();
    let ComposerMode::InterruptConfirmation { armed_at, .. } = window.model.composer_mode() else {
        window.armed = None;
        return changed;
    };
    let Some(lapses_at) = window.model.interrupt_lapses_at() else {
        return changed;
    };
    let seen_at = match window.armed {
        Some(armed) if armed.lapses_at == lapses_at => armed.seen_at,
        _ => {
            window.armed = Some(Armed {
                lapses_at,
                seen_at: clock,
            });
            clock
        }
    };
    let stands = lapses_at.saturating_duration_since(armed_at).as_secs_f64();
    let left = seen_at + stands - clock;
    if left > 0.0 {
        tx.wake_after(Duration::from_secs_f64(left));
        return changed;
    }
    window.armed = None;
    // The composer's mode alone, settled at the lapse the model named; nothing else a tick moves.
    window.model.settle_composer_mode(lapses_at);
    true
}

impl Window {
    /// A selection began or moved in the Transcript: it is the latest, so a selection in the field collapses where its
    /// caret stands, and the copy chord copies the Transcript's.
    pub(crate) fn transcript_selected(&mut self) {
        if self.composer.anchor != self.composer.focus {
            let caret = self.composer.focus;
            self.composer.set_caret(caret);
        }
    }

    /// Esc: the interrupt's first press arms it, where there is anything to stop, and its second carries it out.
    /// Arms an interrupt of a working Turn, or carries it out on the second press, or disarms if nothing is working.
    pub(crate) fn interrupt(&mut self) {
        let now = Instant::now();
        let act = if self.model.interrupt_armed() {
            ReaderAct::ConfirmInterrupt(now)
        } else {
            ReaderAct::RequestInterrupt(now)
        };
        let applied = self.apply(ClientEvent::Reader(act));
        self.reply(owed::owed(applied));
        self.show_draft();
    }

    /// Stop, pressed: the interrupt armed where it is not, and carried out, as Esc twice would.
    fn stop(&mut self) {
        if !self.model.interrupt_armed() {
            let now = Instant::now();
            self.apply(ClientEvent::Reader(ReaderAct::RequestInterrupt(now)));
        }
        self.interrupt();
    }

    /// Gives the keys back to the draft from an armed interrupt.
    fn disarm(&mut self) {
        if self.model.interrupt_armed() {
            self.apply(ClientEvent::Reader(ReaderAct::CloseComposerMode));
        }
    }

    /// A line break where the caret is, handed to the model as any edit is.
    fn new_line(&mut self) {
        self.composer.insert("\n");
        self.composed();
    }

    /// Recalls the Prompt before the draft (`back`) or after it, which the model holds, and answers whether there was
    /// one: going back, the caret stands at the recalled Prompt's start, so ↑ again goes on back; going on, at its end.
    fn recall(&mut self, back: bool) -> bool {
        let key = self.model.draft_in_view();
        let draft = self.model.drafts_mut().draft_mut(key.clone());
        let recalled = if back {
            draft.recall_previous()
        } else {
            draft.recall_next()
        };
        let Some(recalled_attachments) = recalled else {
            return false;
        };
        self.hand_draft_over(if back { Caret::Start } else { Caret::End });
        // Recalling a Prompt that ends in a `$word` or `/word` token must not pop completion open
        // and hijack subsequent `↑`/`↓` history recall presses (matching TUI recall rules).
        self.composer_completion.dismiss_active();
        if !recalled_attachments.is_empty() {
            self.check_recalled_attachments(key, recalled_attachments);
        }
        true
    }

    /// Puts the draft of the Session in view in the composer as the model holds it, restoring any bound Skill
    /// Invocations, Attachments, Collapsed Pastes, and still-uploading Attachment labels as atomic Rune pills,
    /// the caret at `caret`, the keys staying where they were.
    pub(crate) fn hand_draft_over(&mut self, caret: Caret) {
        let key = self.model.draft_in_view();
        let focused = self.composer.focused;
        let mut edit = rune::TextEdit::new(self.model.drafts().text(&key));
        self.composer_pills.clear();
        let pending = self.composer_attachments.pending_for_draft(&key);
        if let Some(draft) = self.model.drafts().get(&key) {
            let marks = self.composer_pills.marks_for_draft(draft, &pending);
            if !marks.is_empty() {
                edit.set_marks(marks);
            }
        }
        edit.focused = focused;
        if caret == Caret::Start {
            edit.set_caret(0);
        }
        self.composer = edit;
        self.composing = Some(key);
        self.sync_attachment_undo_baseline();
        self.composer_completion.reset();
        self.sync_composer_skills_and_completion();
        self.fetch_draft_attachment_thumbnails();
    }
}

pub(crate) fn reference_icon(target: &shaman_protocol::ComposerReference) -> &'static rune::Icon {
    if target.pull_request_ref().is_some() {
        &crate::pr::parts::PR_ICON
    } else {
        &crate::issues::ISSUES_ICON
    }
}

pub(crate) fn reference_link(
    range: std::ops::Range<usize>,
    target: &shaman_protocol::ComposerReference,
) -> rune::Link {
    let kind = target.kind();
    let mut label = format!("{kind} {}", target.label());
    for detail in [target.title.as_deref(), target.state.as_deref()]
        .into_iter()
        .flatten()
    {
        label.push_str(" · ");
        label.push_str(&shaman_client_model::issues::plain::one_line(detail));
    }
    rune::Link::new(range, target.url.clone())
        .label(label.clone())
        .help(label)
}
