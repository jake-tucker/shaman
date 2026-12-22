//! An Approval standing in the composer's place at the foot of the open Session's column (spec E5, E10, E16).
//!
//! It presents with its subject, the proposed diff of the File Change it gates (or paths alone when naming no row),
//! the facts the TUI's panel shows for every other kind, and the four Decisions as buttons whose accessible names
//! carry their number keys (`1`–`4`).
//!
//! A self-presented Approval opens with nothing chosen and ignores keys and taps for [`Timings::intervention_arming`]
//! measured on Rune's frame clock ([`poll`]), while Esc still dismisses it at any moment; an Approval the reader asked
//! for (`⌘I` / `Ctrl+I`, the composer line's way back, or a pending row in the Transcript) opens armed on the first
//! Decision.

use std::path::Path;
use std::time::Duration;

use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::approval::{
    self, APPROVAL_DETAIL_TRUNCATED, DECISIONS, InterventionId, desktop_detail_lines,
    subject_description,
};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey, Modifiers};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::file_diffs::FileChangeDiffReading;
use shaman_client_model::keys::{FocusedSurface, KeySurface};
use shaman_client_model::status::StatusRole;
use shaman_client_model::transcript::transcript_path;
use shaman_client_runtime::owed;
use shaman_protocol::{
    Activity, ApprovalId, ApprovalOutcome, ApprovalSubject, Decision, QuestionnaireId,
};

use crate::chords::{self, ListStep, button_label_with_key, format_chord, list_step};
use crate::composer::bare;
use crate::diff_sheet;
use crate::platform::Platform;
use crate::theme::{self, Styles};
use crate::transcript::viewport_key;
use crate::whole_window::ServerStanding;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// Element keys for the Approval panel and its controls.
pub(crate) const APPROVAL_PANEL_KEY: &str = "approval-panel";
pub(crate) const APPROVAL_HEADER_KEY: &str = "approval-header";
pub(crate) const APPROVAL_COUNT_KEY: &str = "approval-count";
pub(crate) const APPROVAL_DETAIL_KEY: &str = "approval-detail";
pub(crate) const APPROVAL_PATHS_KEY: &str = "approval-paths";
pub(crate) const APPROVAL_DIFF_KEY: &str = "approval-diff";
pub(crate) const APPROVAL_DIFF_LOADING_KEY: &str = "approval-diff-loading";
pub(crate) const APPROVAL_DIFF_UNREACHABLE_KEY: &str = "approval-diff-unreachable";
pub(crate) const APPROVAL_DIFF_FAILED_KEY: &str = "approval-diff-failed";
pub(crate) const APPROVAL_DIFF_RETRY_KEY: &str = "approval-diff-retry";
pub(crate) const APPROVAL_OPEN_DIFF_SHEET_KEY: &str = "approval-open-diff-sheet";
pub(crate) const APPROVAL_DISMISS_KEY: &str = "approval-dismiss";
pub(crate) const APPROVAL_WAY_BACK_KEY: &str = "approval-way-back";

/// The key of the Decision button numbered `1` through `4`.
pub(crate) fn decision_button_key(number: usize) -> String {
    format!("approval-decision-{number}")
}

/// Platform wording for the chord that opens or cycles pending Interventions (`⌘I` / `Ctrl+I`), formatted by
/// [`crate::chords`].
pub(crate) fn intervention_chord_label(platform: Platform) -> String {
    chords::command_label(platform, SemanticCommandId::ApprovalOpen).unwrap_or_default()
}

/// Platform wording for the chord that opens the gated File Change diff in the Diff Sheet, formatted by
/// [`crate::chords`].
pub(crate) fn open_diff_chord_label(platform: Platform) -> String {
    format_chord(
        platform,
        ModelChord::new(ModelKey::Enter, Modifiers::PRIMARY),
    )
}

/// A self-presented Intervention's arming guard tracked on Rune's frame clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InterventionArming {
    intervention: InterventionId,
    seen_at: f64,
}

/// Which Intervention surface (and Question index for a Questionnaire) last held focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FocusedIntervention {
    Approval(ApprovalId),
    Questionnaire(QuestionnaireId, usize),
}

/// Draws the Approval panel standing in the composer's place for the open Session.
pub(crate) fn view(window: &Window, styles: &Styles) -> El {
    let k = &styles.kit;
    let c = &k.c;
    let Some(activity) = window.model.open_approval() else {
        return el();
    };
    let Activity::Approval {
        approval,
        tool_activity_id,
        detail_truncated,
        outcome,
        ..
    } = activity
    else {
        return el();
    };
    let workspace = window
        .model
        .open()
        .snapshot()
        .map(|s| s.session.execution_directory.path.as_path())
        .unwrap_or_else(|| Path::new(""));
    let description = subject_description(&approval.subject, workspace);
    let panel_state = window.model.approval_panel();
    let submitting = panel_state.is_submitting() || *outcome == ApprovalOutcome::Submitting;
    let can_open_sheet = window.model.open_approval_can_open_diff_sheet();

    let status_text = if submitting {
        "Submitting…".to_owned()
    } else if *outcome == ApprovalOutcome::SubmissionRejected {
        "Decision not delivered; retry".to_owned()
    } else {
        description.clone()
    };
    let status_color = if *outcome == ApprovalOutcome::SubmissionRejected {
        c.danger.fg
    } else {
        c.text_muted
    };

    let mut header = row()
        .key(APPROVAL_HEADER_KEY)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(crate::icons::glyph(
            shaman_icons::activity::APPROVAL,
            14.0,
            theme::role(k, StatusRole::Warning),
        ))
        .child(text("Approval").font(k.ty.ui_medium).color(c.text_base))
        .child(
            text(status_text)
                .font(k.ty.small)
                .color(status_color)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if let Some((position, total)) = window.model.open_approval_position()
        && total > 1
    {
        header = header.child(
            text(format!("{position} of {total}"))
                .key(APPROVAL_COUNT_KEY)
                .font(k.ty.small)
                .color(c.text_faint),
        );
    }

    if can_open_sheet {
        let chord = open_diff_chord_label(window.platform);
        let sheet_btn = Button::new(diff_sheet::OPEN_IN_DIFF_SHEET)
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .label_with(button_label_with_key("Diff sheet", chord))
            .on_press(|window: &mut Window| {
                window.open_approval_diff_sheet();
            })
            .build(k)
            .key(APPROVAL_OPEN_DIFF_SHEET_KEY)
            .preserve_focus_on_press(true);
        header = header.child(sheet_btn);
    }

    let esc_label = format_chord(window.platform, chords::bare_chord(ModelKey::Esc));
    let dismiss_btn = Button::new("Dismiss approval")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Small)
        .disabled(panel_state.awaits_confirmation())
        .label_with(button_label_with_key("Dismiss", esc_label))
        .on_press(Window::dismiss_intervention)
        .build(k)
        .key(APPROVAL_DISMISS_KEY)
        .preserve_focus_on_press(true);
    header = header.child(dismiss_btn);

    let body = approval_body(
        window,
        approval,
        *tool_activity_id,
        *detail_truncated,
        workspace,
        k,
    );

    let selected = panel_state.selected();
    let mut decisions = row()
        .key("approval-decisions")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .wrap();
    for (index, &(decision, label)) in DECISIONS.iter().enumerate() {
        let number = index + 1;
        let is_selected = selected == Some(index);
        let accessible = format!("{number}. {label}");
        let btn = Button::new(accessible)
            .variant(if is_selected {
                ButtonVariant::Contrast
            } else {
                ButtonVariant::Outline
            })
            .control_size(ControlSize::Small)
            .disabled(submitting)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(text(number.to_string()).font(font).color(ink).opacity(0.6))
                    .child(text(label).font(font).color(ink))
            })
            .on_press(move |window: &mut Window| window.decide_approval(decision))
            .build(k)
            .key(decision_button_key(number))
            .preserve_focus_on_press(true);
        decisions = decisions.child(btn);
    }

    col()
        .key(APPROVAL_PANEL_KEY)
        .role("group")
        .label("Approval")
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
        .child(decisions)
}

/// The Approval's detail content: for a File Change naming a gated row with a showable diff, the proposed diff
/// before anything is written; for a File Change naming no row (or with no diff), its paths alone; for every other
/// kind, the facts the TUI's panel shows.
fn approval_body(
    window: &Window,
    approval: &shaman_protocol::Approval,
    tool_activity_id: Option<shaman_protocol::ActivityId>,
    detail_truncated: bool,
    workspace: &Path,
    k: &Kit,
) -> El {
    let c = &k.c;
    let mut body = col().w_full().min_w(0.0).gap(6.0);

    if let ApprovalSubject::FileChange { paths, grant_root } = &approval.subject {
        let gated_diff = window
            .model
            .open_approval_gated_file_change()
            .filter(|activity| {
                !matches!(
                    window.model.file_change_diff_reading(activity),
                    FileChangeDiffReading::NoDiff
                )
            })
            .and_then(|activity| diff_sheet::approval_diff_view(window, activity, workspace, k));

        if let Some(diff_el) = gated_diff {
            body = body.child(diff_el);
        } else {
            let mut list = col()
                .key(APPROVAL_PATHS_KEY)
                .w_full()
                .min_w(0.0)
                .padding(10.0)
                .gap(4.0)
                .radius(k.radius.md)
                .fill(c.bg_base)
                .border(1.0, c.border_muted);
            for (index, path) in paths.iter().enumerate() {
                let shown = if workspace.as_os_str().is_empty() {
                    path.display().to_string()
                } else {
                    transcript_path(path, workspace)
                };
                let prefix = if index == 0 { "File change" } else { "Path" };
                list = list.child(
                    text(format!("{prefix}: {shown}"))
                        .font(k.ty.mono)
                        .color(c.text_base)
                        .selectable(true)
                        .wrap()
                        .min_w(0.0),
                );
            }
            body = body.child(list);
        }

        if let Some(root) = grant_root {
            let shown = if workspace.as_os_str().is_empty() {
                root.display().to_string()
            } else {
                transcript_path(root, workspace)
            };
            body = body.child(
                text(format!("Grant root: {shown}"))
                    .font(k.ty.small)
                    .color(c.text_muted)
                    .selectable(true)
                    .wrap(),
            );
        }
        if let Some(reason) = &approval.reason {
            body = body.child(
                text(format!("Reason: {reason}"))
                    .font(k.ty.small)
                    .color(c.text_muted)
                    .selectable(true)
                    .wrap(),
            );
        }
        if detail_truncated {
            body = body.child(
                text(APPROVAL_DETAIL_TRUNCATED)
                    .font(k.ty.small)
                    .color(c.text_faint),
            );
        }
        return body;
    }

    let lines = desktop_detail_lines(approval, tool_activity_id, workspace);
    let mut detail = col()
        .key(APPROVAL_DETAIL_KEY)
        .w_full()
        .min_w(0.0)
        .max_h(200.0)
        .scroll(ScrollSpec::default())
        .padding(10.0)
        .gap(4.0)
        .radius(k.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted);
    for line in lines {
        detail = detail.child(
            text(line)
                .font(k.ty.mono)
                .color(c.text_base)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    }
    if detail_truncated {
        detail = detail.child(
            text(APPROVAL_DETAIL_TRUNCATED)
                .font(k.ty.small)
                .color(c.text_faint),
        );
    }
    body.child(detail)
}

/// Key handler for the Approval panel (`on_key_preview` so keys work whether the panel group or one of its buttons
/// holds focus).
fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open() || window.model.key_surface() != KeySurface::Intervention {
        return false;
    }
    // PageUp / PageDown page the Transcript while an Intervention stands.
    if bare(ev.mods) && matches!(ev.key, Key::PageUp | Key::PageDown) {
        let pages = if ev.key == Key::PageUp { -1 } else { 1 };
        if let Some(session) = window.model.open().reference() {
            tx.scroll_page(viewport_key(session), pages);
        }
        return true;
    }

    let open_diff = chords::matches(
        window.platform,
        ev,
        ModelChord::new(ModelKey::Enter, Modifiers::PRIMARY),
    );
    let step = list_step(window.platform, ev);
    let step_up = step == Some(ListStep::Previous);
    let step_down = step == Some(ListStep::Next);
    let number_cmd = if bare(ev.mods) {
        match &ev.key {
            Key::Text(s) if s == "1" => Some(SemanticCommandId::ApprovalAccept),
            Key::Text(s) if s == "2" => Some(SemanticCommandId::ApprovalAcceptForSession),
            Key::Text(s) if s == "3" => Some(SemanticCommandId::ApprovalDecline),
            Key::Text(s) if s == "4" => Some(SemanticCommandId::ApprovalDeclineAndInterrupt),
            _ => None,
        }
    } else {
        None
    };
    let choose = bare(ev.mods) && ev.key == Key::Enter;

    // While the self-presentation guard stands, swallow every key the panel would act on (including ⌘Return /
    // Ctrl+Return, which is also a composer newline chord) so a mid-keystroke reader cannot decide or open a
    // modal by accident.
    if window.approval_is_arming() {
        let swallowed_space = bare(ev.mods) && matches!(&ev.key, Key::Text(s) if s == " ");
        if open_diff || step_up || step_down || number_cmd.is_some() || choose || swallowed_space {
            return true;
        }
        return false;
    }

    // ⌘Return (Mac) / Ctrl+Return (Windows & Linux) opens the gated File Change's diff in the Diff Sheet.
    if open_diff {
        return window.open_approval_diff_sheet();
    }

    if step_up {
        window.approval_command(SemanticCommandId::ApprovalChoicePrevious);
        return true;
    }
    if step_down {
        window.approval_command(SemanticCommandId::ApprovalChoiceNext);
        return true;
    }
    if let Some(cmd) = number_cmd {
        window.approval_command(cmd);
        return true;
    }
    if choose {
        window.approval_command(SemanticCommandId::ApprovalChoose);
        return true;
    }
    false
}

/// Polled at the start of every frame: presents any undismissed pending Intervention (Approval or Questionnaire) when
/// unblocked, times a self-presented Intervention's arming guard on Rune's frame clock, keeps the Questionnaire input
/// synchronized with its model draft, and keeps Rune's focus in step with whether an Intervention stands over the
/// composer.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    if !window.approval_presentation_blocked()
        && !window.model.has_open_intervention()
        && window.model.pending_intervention_count() > 0
        && window.present_intervention_if_unblocked()
    {
        changed = true;
    }

    window.sync_questionnaire_input();

    // Time the arming guard on Rune's frame clock so tests advance time deterministically via `rt.frame(dt)`.
    if window.model.intervention_armed_until().is_some()
        && let Some(intervention) = window.model.open_intervention()
    {
        let seen_at = match window.intervention_arming {
            Some(arming) if arming.intervention == intervention => arming.seen_at,
            _ => {
                window.intervention_arming = Some(InterventionArming {
                    intervention,
                    seen_at: clock,
                });
                clock
            }
        };
        let delay = window.timings.intervention_arming.as_secs_f64();
        let left = seen_at + delay - clock;
        if left > 0.0 {
            tx.wake_after(Duration::from_secs_f64(left));
        } else {
            window.intervention_arming = None;
            window.model.finish_intervention_arming();
            changed = true;
        }
    } else if window.intervention_arming.take().is_some() {
        changed = true;
    }

    // Keep focus on the standing Intervention panel while it stands (unless the reconnect overlay, Diff Sheet, or a
    // picker dialog is open on top of it), and return focus to the composer when it leaves unless the reader is
    // already navigating queued Prompt cards.
    let overlay_open = window.overlay_open();
    let shown = (!overlay_open)
        .then(|| match window.model.open_intervention()? {
            InterventionId::Approval(id) => Some(FocusedIntervention::Approval(id)),
            InterventionId::Questionnaire(id) => {
                let current = window
                    .model
                    .questionnaire_panel()
                    .active_draft()
                    .map_or(0, |draft| draft.current());
                Some(FocusedIntervention::Questionnaire(id, current))
            }
        })
        .flatten();
    if shown != window.intervention_focused {
        let was = window.intervention_focused;
        window.intervention_focused = shown;
        if shown.is_some() {
            window.composer.focused = false;
            window.focus_open_intervention(tx);
            changed = true;
        } else if was.is_some()
            && !overlay_open
            && window.model.focused_surface() == shaman_client_model::keys::FocusedSurface::Main
            && !window.model.subagent_picker().is_open()
            && !window.aside_focused
            && !window.queue.focused
            && !matches!(
                window.model.composer_mode(),
                shaman_client_model::keys::ComposerMode::QueuedPrompts { .. }
            )
            && !window.sidebar.search.focused
            && !window.choosing_scope_or_machine()
            && window.sidebar.menu.is_none()
            && window.sidebar.unreachable_menu.is_none()
            && matches!(window.server, ServerStanding::Attached)
        {
            window.focus_main_foot(tx);
            changed = true;
        }
    }

    changed
}

impl Window {
    /// Whether another surface holds the reader's input, preventing an arriving Intervention from presenting itself
    /// and stealing focus.
    pub(crate) fn approval_presentation_blocked(&self) -> bool {
        !matches!(self.server, ServerStanding::Attached)
            || self.overlay_open()
            // One panel over another view would take the keys from what is being written there.
            || self.issues_open()
            || self.model.subagent_picker().is_open()
            || self.model.focused_surface() != FocusedSurface::Main
            || self.aside_focused
            || self.sidebar.search.focused
            || self.choosing_scope_or_machine()
            || self.sidebar.menu.is_some()
            || self.sidebar.unreachable_menu.is_some()
            || matches!(
                self.model.composer_mode(),
                shaman_client_model::keys::ComposerMode::QueuedPrompts { .. }
            )
    }

    /// Whether the standing Intervention (Approval or Questionnaire) is still inside its self-presentation guard.
    pub(crate) fn intervention_is_arming(&self) -> bool {
        self.intervention_arming.is_some() || self.model.intervention_armed_until().is_some()
    }

    /// Alias used by the Approval panel.
    pub(crate) fn approval_is_arming(&self) -> bool {
        self.intervention_is_arming()
    }

    /// Moves Rune's focus onto whichever Intervention panel is currently open: the Approval group, a freeform-only
    /// Question's text input, or the Questionnaire group.
    pub(crate) fn focus_open_intervention(&mut self, tx: &mut Tx) {
        if self.model.open_approval().is_some() {
            self.questionnaire_input.focused = false;
            tx.focus_when_shown(APPROVAL_PANEL_KEY, false);
        } else if self.model.open_questionnaire().is_some() {
            self.sync_questionnaire_input();
            let freeform_only = self
                .current_questionnaire_question()
                .is_some_and(|q| q.choices.is_empty() && q.freeform);
            if freeform_only {
                self.questionnaire_input.focused = true;
                tx.focus_when_shown(crate::questionnaire::QUESTIONNAIRE_FREEFORM_KEY, false);
            } else {
                self.questionnaire_input.focused = false;
                tx.focus_when_shown(crate::questionnaire::QUESTIONNAIRE_PANEL_KEY, false);
            }
        }
    }

    /// Presents the open Session's oldest undismissed pending Intervention when nothing else holds input, requesting
    /// a gated File Change's proposed diff if an Approval opened. Returns `true` if an Intervention opened.
    pub(crate) fn present_intervention_if_unblocked(&mut self) -> bool {
        let was_open = self.model.has_open_intervention();
        let blocked = self.approval_presentation_blocked();
        let diff_req = self
            .model
            .present_intervention(blocked, std::time::Instant::now());
        if let Some(request) = diff_req {
            self.reply(vec![crate::run::Ask::Runtime(
                shaman_client_runtime::RuntimeRequest::ReadFileChangeDiffs {
                    session: request.session,
                    activity_id: request.activity_id,
                    revision: request.revision,
                },
            )]);
        }
        let now_open = self.model.has_open_intervention();
        if now_open {
            self.sync_diffs();
            self.sync_questionnaire_input();
        }
        !was_open && now_open
    }

    /// Opens the oldest pending Intervention, or cycles to the next pending Intervention when one is standing
    /// (`⌘I` / `Ctrl+I`).
    pub(crate) fn open_or_cycle_intervention(&mut self) -> bool {
        if self.overlay_open() {
            return false;
        }
        if self.model.pending_intervention_count() == 0 {
            return false;
        }
        self.intervention_arming = None;
        let applied = self.apply(ClientEvent::Reader(ReaderAct::OpenIntervention));
        self.sync_diffs();
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
        if self.model.has_open_intervention() {
            // Force focus onto the Intervention panel on the next poll even when the same Intervention was already
            // standing while focus had moved elsewhere (e.g. Sidebar search, Transcript, or Aside).
            self.set_model_focus(FocusedSurface::Main);
            self.intervention_focused = None;
            self.sidebar.search.focused = false;
            self.leave_aside();
            self.model.close_subagent_picker();
            true
        } else {
            false
        }
    }

    /// Opens a specific pending Approval (e.g. from its Transcript row), clearing any guard.
    pub(crate) fn open_specific_approval(&mut self, id: ApprovalId) {
        if self.refuse_open_session_if_unreachable() {
            return;
        }
        self.intervention_arming = None;
        let applied = self.apply(ClientEvent::Reader(ReaderAct::OpenApproval(id)));
        self.sync_diffs();
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
        if self.model.open_approval().is_some() {
            self.set_model_focus(FocusedSurface::Main);
            self.intervention_focused = None;
            self.sidebar.search.focused = false;
            self.leave_aside();
            self.model.close_subagent_picker();
        }
    }

    /// Dismisses the standing Intervention (Esc), leaving its way back on the composer line.
    pub(crate) fn dismiss_intervention(&mut self) {
        self.intervention_arming = None;
        let applied = self.apply(ClientEvent::Reader(ReaderAct::DismissIntervention));
        self.sync_diffs();
        self.sync_questionnaire_input();
        self.reply(owed::owed(applied));
    }

    /// Applies an Approval keyboard command (`↑`, `↓`, `Return`, `1`–`4`).
    pub(crate) fn approval_command(&mut self, command: SemanticCommandId) {
        let applied = self.apply(ClientEvent::Reader(ReaderAct::ApprovalCommand(command)));
        self.reply(owed::owed(applied));
    }

    /// Submits `decision` from a Decision button click (ignored while the self-presentation guard stands).
    pub(crate) fn decide_approval(&mut self, decision: Decision) {
        if self.approval_is_arming() {
            return;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::SubmitApprovalDecision(
            decision,
        )));
        self.reply(owed::owed(applied));
    }

    /// Opens the gated File Change's proposed diff in the Diff Sheet (`⌘Return` / `Ctrl+Return` or button press),
    /// ignored while the self-presentation guard stands.
    pub(crate) fn open_approval_diff_sheet(&mut self) -> bool {
        if self.approval_is_arming() || !self.model.open_approval_can_open_diff_sheet() {
            return false;
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::OpenApprovalDiffSheet));
        self.sync_diffs();
        self.reply(owed::owed(applied));
        self.model.diff_sheet().is_some()
    }
}

/// Way-back wording for the composer line when pending Approvals exist and none is currently open.
pub(crate) fn way_back_text(count: usize, platform: Platform) -> String {
    let chord = intervention_chord_label(platform);
    if count == 1 {
        format!("Approval pending · Press {chord} to decide")
    } else {
        format!("{count} approvals pending · Press {chord} to decide")
    }
}

/// Accessible label for the way-back button on the composer line.
pub(crate) fn way_back_label(count: usize, platform: Platform) -> String {
    let chord = intervention_chord_label(platform);
    if count == 1 {
        format!("Open pending approval ({chord})")
    } else {
        format!("Open pending approvals ({chord})")
    }
}

/// Summary line for an Approval row in the Transcript: what was asked and how it was answered.
pub(crate) fn transcript_row_text(activity: &Activity, workspace: &Path) -> String {
    let Activity::Approval {
        approval,
        outcome,
        decision,
        follow_up_error,
        ..
    } = activity
    else {
        return String::new();
    };
    format!(
        "{} · {}",
        subject_description(&approval.subject, workspace),
        approval::outcome_text(*outcome, *decision, follow_up_error.as_deref()),
    )
}
