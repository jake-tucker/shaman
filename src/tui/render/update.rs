//! How the TUI draws its software update: the indicator a footer carries,
//! `/update`'s split inspector and the confirmation stacked over it, and the
//! overlay an apply is watched through.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use shaman_client_model::update::{
    ApplyStep, LocalWork, ReleaseNotesReading, release_note_items, scope_sentence, working_sentence,
};
use unicode_width::UnicodeWidthStr;

use crate::{
    protocol::update::{InstallKind, ManualReason, UpdateEligibility, UpdateSnapshot, UpdateState},
    theme::Theme,
};

use super::super::{
    commands::{SemanticCommandId, SemanticInvocation},
    selection::SelectionSurface,
    slots::{SlotText, truncate_middle_to_width, truncate_to_width},
    spinner,
    state::TuiState,
    update::{IndicatorTone, actions, indicator_words},
};
use super::{centered_rect, clear_over, record_overlay_selection_parts, titled_overlay_block};

/// The width `/update` splits at, past its border and margin, and the width
/// it stands at once it does.
const SPLIT_MIN_WIDTH: u16 = 92;
const SPLIT_WIDTH: u16 = 116;
/// The width it stands at, stacked, on a narrower terminal.
const STACKED_WIDTH: u16 = 76;
const HEIGHT: u16 = 24;
/// How many of the Sessions working on this machine the confirmation names.
const WORKING_NAMED: usize = 5;

/// The indicator the footers carry at their right, where the updater has
/// anything to tell: a way into `/update`.
pub(in crate::tui) fn indicator(state: &TuiState, theme: &Theme) -> Option<SlotText> {
    let indicator = state.model.update().indicator()?;
    let (words, tone) = indicator_words(&indicator, state.spinner_frame);
    let style = match tone {
        IndicatorTone::Ready => theme.feedback.info.add_modifier(Modifier::BOLD),
        IndicatorTone::Primary => theme.text.primary,
        IndicatorTone::Warning => theme.feedback.warning,
        IndicatorTone::Info => theme.feedback.info,
        IndicatorTone::Error => theme.feedback.error,
    };
    Some(
        SlotText::new(words, style).pressing(Some(SemanticInvocation::from(
            SemanticCommandId::UpdateOpen,
        ))),
    )
}

/// Draws `/update` over `main`, and its confirmation over it where the
/// reader is confirming.
pub(in crate::tui) fn render_inspector(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    theme: &Theme,
) {
    state.update.targets.forget();
    let room = main.width.saturating_sub(4);
    let split = room >= SPLIT_MIN_WIDTH;
    let width = room.min(if split { SPLIT_WIDTH } else { STACKED_WIDTH });
    let area = centered_rect(main, width, main.height.saturating_sub(2).min(HEIGHT));
    clear_over(frame, state, area);
    let block = titled_overlay_block(" Software update ", theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [body, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    let (notes_area, rail_area) = if split {
        let [notes, rail] =
            Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
                .spacing(1)
                .areas(body);
        (notes, rail)
    } else {
        let rail_lines = u16::try_from(rail_lines(state, body.width, theme).len()).unwrap_or(0);
        let [rail, notes] = Layout::vertical([
            Constraint::Length(rail_lines.min(body.height / 2 + 2)),
            Constraint::Min(1),
        ])
        .areas(body);
        (notes, rail)
    };
    render_notes(frame, state, notes_area, theme);
    let rail_content = if split {
        let ruled = Block::default()
            .borders(Borders::LEFT)
            .border_style(theme.accent.primary);
        let ruled_inner = ruled.inner(rail_area);
        frame.render_widget(ruled, rail_area);
        Rect::new(
            ruled_inner.x.saturating_add(1),
            ruled_inner.y,
            ruled_inner.width.saturating_sub(1),
            ruled_inner.height,
        )
    } else {
        rail_area
    };
    render_rail(frame, state, rail_content, theme);
    let keys = if state.update.confirming() {
        "Enter update & restart · Esc cancel"
    } else {
        "↑↓ select · Enter run · PgUp/PgDn notes · s snooze · c check · Esc close"
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate_to_width(keys, usize::from(foot.width)),
            theme.text.subdued,
        )),
        foot,
    );
    record_overlay_selection_parts(
        frame,
        state,
        area,
        SelectionSurface::Update,
        &[(notes_area, &[]), (rail_content, &[]), (foot, &[])],
    );
    if state.update.confirming() {
        render_confirmation(frame, state, main, theme);
    }
}

/// The release notes, scrolled as the reader left them, with where to read
/// them whole at their foot.
fn render_notes(frame: &mut Frame<'_>, state: &TuiState, area: Rect, theme: &Theme) {
    let width = usize::from(area.width);
    let standing = state.model.update();
    let mut head = vec![Line::from(vec![
        Span::styled(
            "Release notes",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            standing
                .snapshot()
                .map(|snapshot| format!("  since v{}", snapshot.current_version))
                .unwrap_or_default(),
            theme.text.subdued,
        ),
    ])];
    head.push(Line::styled("─".repeat(width), theme.border.subdued));
    let body = notes_lines(state, width, theme);
    let shown = usize::from(area.height).saturating_sub(head.len());
    state.update.notes_rows.set(body.len());
    state.update.notes_page.set(shown);
    let scroll = state
        .update
        .notes_scroll()
        .min(body.len().saturating_sub(shown));
    head.extend(body.into_iter().skip(scroll).take(shown));
    frame.render_widget(Paragraph::new(head), area);
}

fn notes_lines(state: &TuiState, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let standing = state.model.update();
    let Some(release) = standing.release() else {
        let said = match standing.snapshot() {
            Some(snapshot) => match snapshot.state {
                UpdateState::UpToDate { .. } => format!(
                    "Shaman v{} is the latest stable release.",
                    snapshot.current_version
                ),
                _ => "No newer release is known yet.".to_owned(),
            },
            None => "Reading how updates stand…".to_owned(),
        };
        return wrap(&said, width, theme.text.primary);
    };
    let mut lines = Vec::new();
    match standing.release_notes() {
        None | Some(ReleaseNotesReading::Reading) => {
            lines.push(Line::styled("Reading release notes…", theme.text.subdued));
        }
        Some(ReleaseNotesReading::Failed(_)) => {
            lines.extend(wrap(
                "The release notes could not be read.",
                width,
                theme.feedback.warning,
            ));
        }
        Some(ReleaseNotesReading::Read(notes)) => {
            for (index, entry) in notes.entries.iter().enumerate() {
                if index > 0 {
                    lines.push(Line::default());
                }
                let date = entry
                    .published_at
                    .and_then(|at| i64::try_from(at.0).ok())
                    .and_then(|millis| jiff::Timestamp::from_millisecond(millis).ok())
                    .map(|at| format!("  {}", at.strftime("%b %-d, %Y")))
                    .unwrap_or_default();
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("v{}", entry.version),
                        theme.text.primary.add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(date, theme.text.subdued),
                ]));
                for item in release_note_items(&entry.markdown) {
                    let tag = item
                        .tag
                        .as_ref()
                        .map(|tag| format!("[{tag}] "))
                        .unwrap_or_default();
                    let tag_style = match item.tag.as_deref() {
                        Some("Added") => theme.feedback.info,
                        Some("Fixed") => theme.feedback.success,
                        _ => theme.text.subdued,
                    };
                    let indent = 2 + tag.width();
                    for (row, text) in wrap_words(&item.text, width.saturating_sub(indent).max(12))
                        .into_iter()
                        .enumerate()
                    {
                        lines.push(if row == 0 {
                            Line::from(vec![
                                Span::raw("  "),
                                Span::styled(tag.clone(), tag_style),
                                Span::styled(text, theme.text.primary),
                            ])
                        } else {
                            Line::from(vec![
                                Span::raw(" ".repeat(indent)),
                                Span::styled(text, theme.text.primary),
                            ])
                        });
                    }
                }
            }
            if notes.truncated {
                lines.push(Line::default());
                lines.extend(wrap(
                    &format!("Older releases are left out: {}", notes.compare_url),
                    width,
                    theme.text.subdued,
                ));
            }
        }
    }
    lines.push(Line::default());
    lines.push(Line::styled("GitHub release:", theme.text.subdued));
    lines.push(Line::styled(
        truncate_middle_to_width(&release.release_url, width),
        theme.accent.primary,
    ));
    lines
}

/// The right of `/update`: the versions, the install, how the update stands,
/// and the actions.
fn render_rail(frame: &mut Frame<'_>, state: &TuiState, area: Rect, theme: &Theme) {
    let mut lines = rail_lines(state, area.width, theme);
    let width = usize::from(area.width);
    let offered = actions(state.model.update());
    if !offered.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled("Actions", theme.text.subdued));
        let focused = state.update.focused_action(offered.len());
        for (index, action) in offered.iter().enumerate() {
            let held = index == focused && !state.update.confirming();
            let marker = if held { "› " } else { "  " };
            let style = if held {
                theme.selection.focused
            } else if index == 0 {
                theme.accent.primary
            } else {
                theme.text.primary
            };
            let row = area
                .y
                .saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
            if row < area.bottom() {
                state.update.targets.record_row(area, row, action.command);
            }
            lines.push(Line::styled(
                truncate_to_width(&format!("{marker}{}", action.label), width),
                style,
            ));
        }
    }
    if let Some(said) = state.update.said() {
        lines.push(Line::default());
        lines.extend(wrap(said, width, theme.text.subdued));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn rail_lines(state: &TuiState, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let width = usize::from(width);
    let standing = state.model.update();
    let Some(snapshot) = standing.snapshot() else {
        return vec![Line::styled(
            format!(
                "{} Reading how updates stand…",
                spinner::frame(state.spinner_frame)
            ),
            theme.feedback.info,
        )];
    };
    let bold = theme.text.primary.add_modifier(Modifier::BOLD);
    let mut lines = vec![Line::styled(
        truncate_to_width(&transition(snapshot), width),
        bold,
    )];
    let kind = match snapshot.install_kind {
        InstallKind::Desktop => "Desktop app",
        InstallKind::Bare => "Bare shaman",
    };
    lines.push(Line::styled(
        truncate_to_width(&format!("{kind} · stable track"), width),
        theme.text.subdued,
    ));
    lines.push(Line::styled(
        truncate_middle_to_width(&snapshot.install_path.display().to_string(), width),
        theme.text.subdued,
    ));
    lines.push(Line::default());
    lines.extend(status_lines(state, snapshot, width, theme));
    if standing.is_snoozed() {
        lines.extend(wrap(
            "Snoozed: the footer stays quiet until a newer release.",
            width,
            theme.text.subdued,
        ));
    }
    if let Some(refusal) = standing.refusal() {
        lines.extend(wrap(refusal, width, theme.feedback.error));
    }
    lines
}

/// `v<current> → v<target>`, or the running version alone where there is no
/// newer one.
fn transition(snapshot: &UpdateSnapshot) -> String {
    match (&snapshot.state, snapshot.state.release()) {
        (UpdateState::Applying { target_version }, _) => {
            format!("v{} → v{target_version}", snapshot.current_version)
        }
        (_, Some(release)) => format!("v{} → v{}", snapshot.current_version, release.version),
        (UpdateState::UpToDate { .. }, None) => {
            format!("v{} (up to date)", snapshot.current_version)
        }
        _ => format!("v{}", snapshot.current_version),
    }
}

fn status_lines(
    state: &TuiState,
    snapshot: &UpdateSnapshot,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let spinner = spinner::frame(state.spinner_frame);
    match &snapshot.eligibility {
        UpdateEligibility::DevBuild => {
            return wrap(
                "This build is not an official release, so it never checks for updates.",
                width,
                theme.text.subdued,
            );
        }
        UpdateEligibility::NonLastingPath => {
            return wrap(
                "Shaman runs from a temporary location, so it never checks for updates. Install it to update it.",
                width,
                theme.text.subdued,
            );
        }
        _ => {}
    }
    let checked = |passed: bool, what: &str| {
        let (glyph, style) = if passed {
            ("✓", theme.feedback.success)
        } else {
            ("×", theme.feedback.error)
        };
        Line::styled(truncate_to_width(&format!("{glyph} {what}"), width), style)
    };
    match &snapshot.state {
        UpdateState::Ready { checks, .. } => {
            let mut lines = vec![
                checked(checks.manifest_signature, "Ed25519 manifest verified"),
                checked(checks.archive_digest, "SHA-256 archive digest"),
            ];
            lines.push(match checks.code_signature {
                Some(signed) => checked(
                    signed && checks.smoke_check,
                    "Apple Developer ID + smoke test",
                ),
                None => checked(checks.smoke_check, "Pre-swap --version smoke test"),
            });
            lines
        }
        UpdateState::Downloading {
            release,
            bytes_downloaded,
            total_bytes,
        } => {
            let percent = bytes_downloaded
                .saturating_mul(100)
                .checked_div(*total_bytes)
                .unwrap_or(0)
                .min(100);
            let bar = width.saturating_sub(6).clamp(8, 26);
            let filled = bar * usize::try_from(percent).unwrap_or(0) / 100;
            vec![
                Line::styled(
                    truncate_to_width(
                        &format!("{spinner} Downloading v{}…", release.version),
                        width,
                    ),
                    theme.feedback.info,
                ),
                Line::from(vec![
                    Span::styled("█".repeat(filled), theme.accent.primary),
                    Span::styled("░".repeat(bar - filled), theme.text.subdued),
                    Span::styled(format!(" {percent:>3}%"), theme.text.primary),
                ]),
            ]
        }
        UpdateState::Verifying { .. } => vec![Line::styled(
            truncate_to_width(&format!("{spinner} Verifying and smoke-testing…"), width),
            theme.feedback.info,
        )],
        UpdateState::Checking => vec![Line::styled(
            truncate_to_width(&format!("{spinner} Checking GitHub Releases…"), width),
            theme.feedback.info,
        )],
        UpdateState::Available {
            manual_only: None, ..
        } => wrap(
            "Not downloaded yet. Download it to verify and stage it here.",
            width,
            theme.feedback.info,
        ),
        UpdateState::Available {
            manual_only: Some(guidance),
            ..
        } => {
            let badge = match guidance.reason {
                ManualReason::ExternallyManaged => "Upgrade with your package manager",
                ManualReason::NotWritable => "Install location is not writable",
                ManualReason::UpdaterTooOld => "Needs a newer installer",
                ManualReason::TargetMissing => "No build for this platform yet",
                ManualReason::AppManagementDenied => "Blocked by macOS",
            };
            let mut lines = vec![Line::styled(
                truncate_to_width(&format!("! {badge}"), width),
                theme.feedback.warning.add_modifier(Modifier::BOLD),
            )];
            lines.extend(wrap(&guidance.message, width, theme.text.subdued));
            if let Some(command) = &guidance.suggested_command {
                lines.push(Line::styled(
                    truncate_to_width(&format!("$ {command}"), width),
                    theme.accent.primary,
                ));
            }
            lines
        }
        UpdateState::Failed { message, .. } => {
            let mut lines = vec![Line::styled(
                "× The update failed",
                theme.feedback.error.add_modifier(Modifier::BOLD),
            )];
            lines.extend(wrap(message, width, theme.feedback.error));
            lines
        }
        UpdateState::UpToDate { .. } => wrap(
            "You're on the latest stable release.",
            width,
            theme.text.subdued,
        ),
        UpdateState::Idle { .. } => wrap("Not checked yet.", width, theme.text.subdued),
        UpdateState::Applying { .. } => vec![Line::styled(
            format!("{spinner} Updating…"),
            theme.feedback.info,
        )],
    }
}

/// The confirmation, centered over `/update`: what an apply reaches, the
/// work on this machine it interrupts, and the two ways out.
fn render_confirmation(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let standing = state.model.update();
    let target = standing
        .release()
        .map(|release| release.version.clone())
        .unwrap_or_default();
    let width = main.width.saturating_sub(6).min(60);
    let content = usize::from(width.saturating_sub(2));
    let mut lines = wrap(
        &scope_sentence(state.model.outlook()),
        content,
        theme.text.primary,
    );
    lines.push(Line::default());
    let working = match standing.local_work() {
        LocalWork::Read(titles) => Some(titles.as_slice()),
        _ => None,
    };
    match standing.local_work() {
        LocalWork::Unread | LocalWork::Reading => lines.push(Line::styled(
            truncate_to_width("Reading which sessions are working here…", content),
            theme.text.subdued,
        )),
        LocalWork::Failed => lines.extend(wrap(
            "Which sessions are working here could not be read.",
            content,
            theme.text.subdued,
        )),
        LocalWork::Read(titles) => {
            let style = if titles.is_empty() {
                theme.text.subdued
            } else {
                theme.feedback.warning.add_modifier(Modifier::BOLD)
            };
            lines.extend(wrap(&working_sentence(titles.len()), content, style));
            for title in titles.iter().take(WORKING_NAMED) {
                lines.push(Line::styled(
                    truncate_to_width(&format!("  • {title}"), content),
                    theme.text.subdued,
                ));
            }
            if titles.len() > WORKING_NAMED {
                lines.push(Line::styled(
                    format!("  … and {} more", titles.len() - WORKING_NAMED),
                    theme.text.subdued,
                ));
            }
        }
    }
    let interrupts = working.is_some_and(|titles| !titles.is_empty());
    let height = u16::try_from(lines.len() + 4)
        .unwrap_or(u16::MAX)
        .min(main.height.saturating_sub(2));
    let area = centered_rect(main, width, height);
    clear_over(frame, state, area);
    let block = titled_overlay_block(format!(" Update Shaman to v{target} "), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [text, buttons] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), text);

    const CANCEL: &str = "[ Cancel (Esc) ]";
    const ACCEPT: &str = "[ Update & restart (Enter) ]";
    let accept: Style = if interrupts {
        theme
            .feedback
            .error
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else if state.update.accept_focused() {
        theme.selection.focused
    } else {
        theme.text.primary
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled("─".repeat(usize::from(buttons.width)), theme.border.subdued),
            Line::from(vec![
                Span::styled(CANCEL, theme.text.subdued),
                Span::raw("   "),
                Span::styled(ACCEPT, accept),
            ]),
        ]),
        buttons,
    );
    let row = buttons.y.saturating_add(1);
    let cancel_width = u16::try_from(CANCEL.width()).unwrap_or(u16::MAX);
    state.update.targets.record(
        Rect::new(buttons.x, row, cancel_width, 1),
        SemanticCommandId::UpdateApplyCancel,
    );
    state.update.targets.record(
        Rect::new(
            buttons.x.saturating_add(cancel_width).saturating_add(3),
            row,
            u16::try_from(ACCEPT.width()).unwrap_or(u16::MAX),
            1,
        ),
        SemanticCommandId::UpdateApply,
    );
}

/// The overlay an apply is watched through, over the whole frame: each step
/// the helper's journal has reached, done, under way or to come, and what
/// becomes of a version that fails to start.
pub(in crate::tui) fn render_applying(frame: &mut Frame<'_>, state: &TuiState, theme: &Theme) {
    let Some(apply) = state.model.update().apply() else {
        return;
    };
    let whole = frame.area();
    frame.render_widget(Block::default().style(theme.surface.overlay), whole);
    state.attachment_previews.cover(whole);
    let target = &apply.target_version;
    let from = &apply.from_version;
    let width = whole.width.saturating_sub(4).min(64);
    let content = usize::from(width.saturating_sub(2));
    let mut lines = Vec::new();
    for step in ApplyStep::ALL {
        let label = match step {
            ApplyStep::Stopping => "Stopping the local server…".to_owned(),
            ApplyStep::Snapshotting => "Snapshotting the session database…".to_owned(),
            ApplyStep::Replacing => "Replacing installed binaries…".to_owned(),
            ApplyStep::Starting => format!("Starting v{target} and verifying /health…"),
            ApplyStep::Handoff if apply.initiated && cfg!(unix) => {
                format!("Restarting this terminal on v{target}…")
            }
            ApplyStep::Handoff => format!("Handing over to v{target}…"),
        };
        let (glyph, glyph_style, text_style) = if step < apply.step {
            ("✓".to_owned(), theme.feedback.success, theme.text.subdued)
        } else if step == apply.step && !apply.rolling_back {
            (
                spinner::frame(state.spinner_frame).to_owned(),
                theme.feedback.warning,
                theme.text.primary.add_modifier(Modifier::BOLD),
            )
        } else {
            ("·".to_owned(), theme.text.subdued, theme.text.subdued)
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{glyph} "), glyph_style),
            Span::styled(
                truncate_to_width(&label, content.saturating_sub(2)),
                text_style,
            ),
        ]));
    }
    if apply.rolling_back {
        lines.push(Line::default());
        lines.extend(wrap(
            &format!(
                "{} v{target} failed to start; restoring v{from}…",
                spinner::frame(state.spinner_frame)
            ),
            content,
            theme.feedback.error,
        ));
    }
    lines.push(Line::default());
    lines.extend(wrap(
        &format!("If v{target} fails to start, Shaman restores v{from} and its session database."),
        content,
        theme.text.subdued,
    ));
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let area = centered_rect(whole, width, height);
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(
            format!(" Updating Shaman to v{target} "),
            theme,
        )),
        area,
    );
}

fn wrap(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    wrap_words(text, width)
        .into_iter()
        .map(|row| Line::styled(row, style))
        .collect()
}

/// `text` broken between words into rows `width` columns wide at most, a word
/// wider than that cut short on a row of its own.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        if row.is_empty() {
            row = truncate_to_width(word, width);
        } else if row.width() + 1 + word.width() <= width {
            row.push(' ');
            row.push_str(word);
        } else {
            rows.push(std::mem::take(&mut row));
            row = truncate_to_width(word, width);
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}
