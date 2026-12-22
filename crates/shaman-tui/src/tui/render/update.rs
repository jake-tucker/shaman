//! How the TUI draws its software update: the indicator a footer carries,
//! `/update`'s split inspector and the confirmation stacked over it, and the
//! overlay an apply is watched through.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use shaman_client_model::{
    issues::plain,
    update::{
        ApplyStep, LocalWork, NOT_CHECKED, ReleaseNotesReading, apply_step_words, download_percent,
        install_kind_words, manual_reason_words, rollback_reassurance, rolling_back_words,
        scope_sentence, track_words, verification_items, working_sentence,
    },
};
use unicode_width::UnicodeWidthStr;

use crate::{
    protocol::update::{UpdateEligibility, UpdateSnapshot, UpdateState},
    theme::Theme,
};

use super::super::{
    commands::{SemanticCommandId, SemanticInvocation},
    selection::SelectionSurface,
    slots::{SlotText, truncate_middle_to_width, truncate_to_width},
    spinner,
    state::TuiState,
    update::{DEV_BUILD, IndicatorTone, NON_LASTING, UpdateTarget, actions, indicator_words},
};
use super::{
    SplitBox, centered_rect, clear_over, record_overlay_selection_parts, rows, titled_overlay_block,
};

/// The width `/update` splits at, past its border and margin, narrower than
/// a [`SplitBox`]'s own, its release notes reading well at less; once split,
/// it stands at a split box's width.
const SPLIT_MIN_WIDTH: u16 = 92;
/// How much of the split body the release notes keep, in twentieths.
const NOTES_TWENTIETHS: u16 = 12;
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
    let split = main.width.saturating_sub(4) >= SPLIT_MIN_WIDTH;
    let area = if split {
        SplitBox::area(main, HEIGHT)
    } else {
        centered_rect(
            main,
            main.width.saturating_sub(4).min(STACKED_WIDTH),
            main.height.saturating_sub(2).min(HEIGHT),
        )
    };
    clear_over(frame, state, area);
    frame.render_widget(titled_overlay_block(" Software update ", theme), area);
    let [body, foot] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(SplitBox::inner(area));

    let (notes_area, rail_content) = if split {
        // The rail stands in the split box's pane, behind its accented rule:
        // its actions hold the keys.
        let split = SplitBox::new(area, body, NOTES_TWENTIETHS);
        let rail = split.pane_content();
        let lines = rail_body(state, rail, theme);
        split.draw_pane(frame, lines, true, theme);
        (split.list, rail)
    } else {
        let rail_lines = u16::try_from(rail_lines(state, body.width, theme).len()).unwrap_or(0);
        let [rail, notes] = Layout::vertical([
            Constraint::Length(rail_lines.min(body.height / 2 + 2)),
            Constraint::Min(1),
        ])
        .areas(body);
        let lines = rail_body(state, rail, theme);
        frame.render_widget(Paragraph::new(lines), rail);
        (notes, rail)
    };
    render_notes(frame, state, notes_area, theme);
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
    state.update.notes_area.set(area);
    let width = usize::from(area.width);
    let standing = state.model.update();
    let head = vec![
        Line::from(vec![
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
        ]),
        Line::styled("─".repeat(width), theme.border.subdued),
    ];
    let head_height = u16::try_from(head.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    let head_area = Rect {
        height: head_height,
        ..area
    };
    let body_area = Rect {
        y: area.y.saturating_add(head_height),
        height: area.height.saturating_sub(head_height),
        ..area
    };
    frame.render_widget(Paragraph::new(head), head_area);

    let body = notes_rows(state, width, theme);
    state.update.rendered.borrow_mut().keep_read();
    let shown = usize::from(body_area.height);
    state.update.notes_rows.set(body.len());
    state.update.notes_page.set(shown);
    let scroll = state
        .update
        .notes_scroll()
        .min(body.len().saturating_sub(shown));
    let visible = &body[scroll.min(body.len())..];
    rows::draw(
        frame,
        &state.update.targets,
        body_area,
        visible,
        |drawn, url| {
            state
                .update
                .targets
                .record(drawn, UpdateTarget::Link(url.to_owned()));
        },
    );
}

fn notes_rows(state: &TuiState, width: usize, theme: &Theme) -> Vec<rows::Row<UpdateTarget>> {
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
        return rows::wrapped(&said, theme.text.primary, width, None);
    };
    let mut out = Vec::new();
    match standing.release_notes() {
        None | Some(ReleaseNotesReading::Reading) => {
            out.push(rows::Row::styled(
                "Reading release notes…",
                theme.text.subdued,
            ));
        }
        Some(ReleaseNotesReading::Failed(_)) => {
            out.extend(rows::wrapped(
                "The release notes could not be read.",
                theme.feedback.warning,
                width,
                None,
            ));
        }
        Some(ReleaseNotesReading::Read(notes)) => {
            let markdown_width = u16::try_from(width).unwrap_or(u16::MAX).max(1);
            for (index, entry) in notes.entries.iter().enumerate() {
                if index > 0 {
                    out.push(rows::Row::default());
                }
                let date = entry
                    .published_at
                    .and_then(|at| i64::try_from(at.0).ok())
                    .and_then(|millis| jiff::Timestamp::from_millisecond(millis).ok())
                    .map(|at| format!("  {}", at.strftime("%b %-d, %Y")))
                    .unwrap_or_default();
                out.push(rows::Row {
                    line: Line::from(vec![
                        Span::styled(
                            format!("v{}", entry.version),
                            theme.text.primary.add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(date, theme.text.subdued),
                    ]),
                    targets: Vec::new(),
                    links: Vec::new(),
                });
                let rendered =
                    state
                        .update
                        .rendered
                        .borrow_mut()
                        .body(&entry.markdown, theme, markdown_width);
                out.extend(rows::prose(&rendered, "", Style::default(), width));
            }
            if notes.truncated {
                out.push(rows::Row::default());
                out.push(rows::Row::styled(
                    "Older releases are left out:",
                    theme.text.subdued,
                ));
                out.push(link_row(&notes.compare_url, width, theme.accent.primary));
            }
        }
    }
    out.push(rows::Row::default());
    out.push(rows::Row::styled("GitHub release:", theme.text.subdued));
    out.push(link_row(&release.release_url, width, theme.accent.primary));
    out
}

fn link_row(url: &str, width: usize, style: Style) -> rows::Row<UpdateTarget> {
    let shown = truncate_middle_to_width(url, width);
    let links = plain::web_url(url)
        .map(|web| vec![(0, shown.width(), web.to_owned())])
        .unwrap_or_default();
    rows::Row {
        line: Line::styled(shown, style),
        targets: Vec::new(),
        links,
    }
}

/// The right of `/update`, to be drawn across `area`: the versions, the
/// install, how the update stands, and the actions, each recorded where it is
/// drawn for a press to run.
fn rail_body(state: &TuiState, area: Rect, theme: &Theme) -> Vec<Line<'static>> {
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
                state
                    .update
                    .targets
                    .record_row(area, row, UpdateTarget::Command(action.command));
            }
            lines.push(Line::styled(
                truncate_to_width(&format!("{marker}{}", action.label), width),
                style,
            ));
        }
    }
    if let Some(said) = state.update.said(state.model.update()) {
        lines.push(Line::default());
        lines.extend(wrap(&said, width, theme.text.subdued));
    }
    lines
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
    let kind = install_kind_words(snapshot.install_kind);
    lines.push(Line::styled(
        truncate_to_width(&format!("{kind} · {}", track_words(snapshot.track)), width),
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
    // Where the rollback's Notice pointed its reader, "the log", is named here.
    if let Some(rolled_back) = standing.rolled_back() {
        lines.push(Line::default());
        lines.extend(wrap(
            &format!(
                "Update to v{} was rolled back. Log:",
                rolled_back.attempted_version
            ),
            width,
            theme.text.subdued,
        ));
        lines.push(Line::styled(
            truncate_middle_to_width(&rolled_back.log_path.display().to_string(), width),
            theme.text.subdued,
        ));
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
        UpdateEligibility::DevBuild => return wrap(DEV_BUILD, width, theme.text.subdued),
        UpdateEligibility::NonLastingPath => {
            return wrap(NON_LASTING, width, theme.text.subdued);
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
        UpdateState::Ready { checks, .. } => verification_items(checks)
            .into_iter()
            .map(|(passed, what)| checked(passed, what))
            .collect(),
        UpdateState::Downloading {
            release,
            bytes_downloaded,
            total_bytes,
        } => {
            let percent = download_percent(*bytes_downloaded, *total_bytes);
            let bar = width.saturating_sub(6).clamp(8, 26);
            let filled = bar * usize::from(percent) / 100;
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
        }
        | UpdateState::Failed {
            manual: Some(guidance),
            ..
        } => {
            let badge = manual_reason_words(guidance.reason);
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
        UpdateState::Idle { .. } => wrap(&format!("{NOT_CHECKED}."), width, theme.text.subdued),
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
        &scope_sentence(state.model.open_origin()),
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
    } else {
        theme.selection.focused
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
    state.update.targets.forget();
    let row = buttons.y.saturating_add(1);
    let cancel_width = u16::try_from(CANCEL.width()).unwrap_or(u16::MAX);
    state.update.targets.record(
        Rect::new(buttons.x, row, cancel_width, 1),
        UpdateTarget::Command(SemanticCommandId::UpdateApplyCancel),
    );
    state.update.targets.record(
        Rect::new(
            buttons.x.saturating_add(cancel_width).saturating_add(3),
            row,
            u16::try_from(ACCEPT.width()).unwrap_or(u16::MAX),
            1,
        ),
        UpdateTarget::Command(SemanticCommandId::UpdateApply),
    );
}

/// The overlay an apply is watched through, over the whole frame: each step
/// the helper's journal has reached, done, under way or to come, and what
/// becomes of a version that fails to start.
pub(in crate::tui) fn render_applying(frame: &mut Frame<'_>, state: &TuiState, theme: &Theme) {
    let Some(apply) = state.model.update().applying_overlay() else {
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
        let label = apply_step_words(step, target).unwrap_or_else(|| {
            if apply.initiated() && cfg!(unix) {
                format!("Restarting this terminal on v{target}…")
            } else {
                format!("Handing over to v{target}…")
            }
        });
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
                "{} {}",
                spinner::frame(state.spinner_frame),
                rolling_back_words(from, target)
            ),
            content,
            theme.feedback.error,
        ));
    }
    lines.push(Line::default());
    lines.extend(wrap(
        &rollback_reassurance(from, target),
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
