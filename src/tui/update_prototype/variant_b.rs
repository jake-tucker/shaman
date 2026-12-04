//! Variant B — Persistent Footer Indicator + Wide `SplitBox` Inspector (`/update`) + Stacked Confirm Modal.
//!
//! Philosophy:
//! - Reserves `ApplicationNotice` strictly for post-rollback failures and diagnostics (never routine updates).
//! - Surfaces a quiet, clickable, snoozable indicator in the right edge of the Landing/Session footer.
//! - `/update` opens Shaman's native `SplitBox` (`116` cols wide on wide terminals, stacked on narrow):
//!   Left pane = full scrollable multi-version release notes; Right pane = version metadata,
//!   cryptographic verification checklist, and focusable action rows.
//! - Confirming opens a dedicated stacked `restart.rs`-style confirmation modal centered over `/update`,
//!   mirroring the desktop app's validated confirmation dialog.
//! - Applying shows a stepped phase checklist (`✓` / `⠋` / `·`).
//! - Settings (`General` tab) adds a top "Software update" summary/action row above `updates.mode`.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

use super::shared::{
    APPLY_PHASES, ActiveSurface, ApplyOutcome, CURRENT_VERSION, ClickAction, OsTarget, ProtoState,
    RELEASE_URL, TARGET_VERSION, UpdateState, WORKING_SESSION_NAMES, build_release_note_lines,
    centered_rect, render_host_chrome, rollback_notice_line, scope_sentence, spinner_glyph,
    titled_overlay_block, truncate, working_sentence, wrap_text,
};
use super::variant_a::render_settings_tabs;

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, app_area: Rect, theme: &Theme) {
    // Variant B keeps ApplicationNotice strictly for post-rollback recovery.
    let top_notice = rollback_notice_line(state, theme);
    let footer_pill = footer_update_indicator(state, theme);

    let (main, _composer) =
        render_host_chrome(frame, state, app_area, theme, top_notice, footer_pill, None);

    match state.surface {
        ActiveSurface::UpdateOverlay => {
            render_split_update_inspector(frame, state, main, theme);
        }
        ActiveSurface::ConfirmModal => {
            render_split_update_inspector(frame, state, main, theme);
            render_stacked_confirm_modal(frame, state, main, theme);
        }
        ActiveSurface::SettingsPanel => {
            render_settings_panel(frame, state, main, theme);
        }
        _ => {}
    }

    if let UpdateState::Applying { step, outcome } = state.update_state {
        render_stepped_applying_modal(frame, state, app_area, step, outcome, theme);
    }
}

fn footer_update_indicator(
    state: &ProtoState,
    theme: &Theme,
) -> Option<(String, Style, ClickAction)> {
    if state.is_snoozed() {
        return None;
    }
    match state.update_state {
        UpdateState::Ready => Some((
            format!("↑ v{TARGET_VERSION} ready (/update)"),
            theme.feedback.info.add_modifier(Modifier::BOLD),
            ClickAction::OpenUpdate,
        )),
        UpdateState::Available { manual: None } => Some((
            format!("↑ v{TARGET_VERSION} (/update)"),
            theme.text.primary,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Available { manual: Some(_) } => Some((
            format!("! v{TARGET_VERSION} manual (/update)"),
            theme.feedback.warning,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Downloading { pct } => Some((
            format!("{} v{TARGET_VERSION} {pct}%", spinner_glyph(state.spinner_frame)),
            theme.feedback.info,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Verifying => Some((
            format!("{} verifying v{TARGET_VERSION}", spinner_glyph(state.spinner_frame)),
            theme.feedback.info,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Error { .. } => Some((
            "× update failed (/update)".to_owned(),
            theme.feedback.error,
            ClickAction::OpenUpdate,
        )),
        UpdateState::UpToDate | UpdateState::Checking | UpdateState::Applying { .. } => None,
    }
}

pub(super) fn action_labels(state: &ProtoState) -> Vec<(&'static str, ClickAction)> {
    match state.update_state {
        UpdateState::Ready => vec![
            ("Update & restart…", ClickAction::OverlayPrimary),
            ("Snooze v0.6.0", ClickAction::OverlaySnooze),
            ("Check for updates", ClickAction::OverlayCheck),
            ("Copy GitHub release URL", ClickAction::OverlaySecondary),
        ],
        UpdateState::Available { manual: None } => vec![
            ("Download & stage v0.6.0", ClickAction::OverlayPrimary),
            ("Snooze v0.6.0", ClickAction::OverlaySnooze),
            ("Check for updates", ClickAction::OverlayCheck),
            ("Copy GitHub release URL", ClickAction::OverlaySecondary),
        ],
        UpdateState::Available { manual: Some(_) } => vec![
            ("Copy upgrade command", ClickAction::OverlayPrimary),
            ("Snooze v0.6.0", ClickAction::OverlaySnooze),
            ("Check for updates", ClickAction::OverlayCheck),
            ("Copy GitHub release URL", ClickAction::OverlaySecondary),
        ],
        UpdateState::Error { .. } => vec![
            ("Retry check now", ClickAction::OverlayCheck),
            ("Copy GitHub release URL", ClickAction::OverlaySecondary),
        ],
        UpdateState::UpToDate => vec![
            ("Check for updates", ClickAction::OverlayCheck),
            ("Copy GitHub release URL", ClickAction::OverlaySecondary),
        ],
        UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Verifying => vec![
            ("Close (continues in background)", ClickAction::OverlayClose),
        ],
        UpdateState::Applying { .. } => vec![],
    }
}

fn render_split_update_inspector(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    main: Rect,
    theme: &Theme,
) {
    let split_fits = main.width.saturating_sub(4) >= 92;
    let width = if split_fits {
        main.width.saturating_sub(4).min(116)
    } else {
        main.width.saturating_sub(4).min(76)
    };
    let height = main.height.saturating_sub(2).min(24);
    let area = centered_rect(main, width, height);
    frame.render_widget(Clear, area);

    let block = titled_overlay_block(" Software Update (Variant B: SplitBox) ", theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [body_area, foot_area] =
        Layout::vertical([Constraint::Min(6), Constraint::Length(1)]).areas(inner);

    if split_fits {
        let [left_area, right_area] = Layout::horizontal([
            Constraint::Percentage(58),
            Constraint::Percentage(42),
        ])
        .spacing(1)
        .areas(body_area);

        render_notes_pane(frame, state, left_area, theme);
        render_right_rail(frame, state, right_area, true, theme);
    } else {
        let [top_rail, bottom_notes] = Layout::vertical([
            Constraint::Length(10),
            Constraint::Min(4),
        ])
        .areas(body_area);
        render_right_rail(frame, state, top_rail, false, theme);
        render_notes_pane(frame, state, bottom_notes, theme);
    }

    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate(
                "↑↓ select action · Enter run · PgUp/PgDn scroll notes · s snooze · c check · Esc close",
                usize::from(foot_area.width),
            ),
            theme.text.subdued,
        )),
        foot_area,
    );
}

fn render_notes_pane(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    let w = usize::from(area.width);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("Release notes", theme.text.primary.add_modifier(Modifier::BOLD)),
            Span::styled("  (installed < v ≤ target)", theme.text.subdued),
        ]),
        Line::styled("─".repeat(w), theme.border.subdued),
    ];

    let body = if state.update_state == UpdateState::UpToDate {
        vec![
            Line::styled(
                format!("Shaman v{CURRENT_VERSION} is the latest stable release."),
                theme.text.primary,
            ),
            Line::default(),
            Line::styled(format!("GitHub Releases: {RELEASE_URL}"), theme.accent.primary),
        ]
    } else {
        build_release_note_lines(w, false, theme)
    };

    let avail = usize::from(area.height).saturating_sub(2);
    let max_scroll = body.len().saturating_sub(avail);
    let scroll = state.notes_scroll.min(max_scroll);
    state.notes_scroll = scroll;
    lines.extend(body.into_iter().skip(scroll).take(avail));

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_right_rail(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    vertical_rule: bool,
    theme: &Theme,
) {
    let content_area = if vertical_rule {
        let block = Block::default()
            .borders(Borders::LEFT)
            .border_style(theme.accent.primary);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(1), inner.height)
    } else {
        area
    };

    let w = usize::from(content_area.width);
    let mut lines: Vec<Line<'static>> = Vec::new();

    // Version transition card
    lines.push(Line::styled(
        match state.update_state {
            UpdateState::UpToDate => format!("v{CURRENT_VERSION} (up to date)"),
            _ => format!("v{CURRENT_VERSION} → v{TARGET_VERSION}"),
        },
        theme.text.primary.add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::styled(
        truncate(state.os_target.install_kind_short(), w),
        theme.text.subdued,
    ));
    lines.push(Line::styled(
        truncate(state.os_target.install_target(), w),
        theme.text.subdued,
    ));
    lines.push(Line::default());

    // Verification / status block
    match state.update_state {
        UpdateState::Ready => {
            lines.push(Line::styled("✓ Ed25519 manifest verified", theme.feedback.success));
            lines.push(Line::styled("✓ SHA-256 archive digest", theme.feedback.success));
            let smoke = if state.os_target == OsTarget::MacOsApp {
                "✓ Apple Developer ID + smoke test"
            } else {
                "✓ Pre-swap --version smoke test"
            };
            lines.push(Line::styled(truncate(smoke, w), theme.feedback.success));
        }
        UpdateState::Downloading { pct } => {
            let bar_w = w.saturating_sub(8).clamp(8, 26);
            let filled = (bar_w * usize::from(pct)) / 100;
            lines.push(Line::styled(
                format!("{} Downloading v{TARGET_VERSION}…", spinner_glyph(state.spinner_frame)),
                theme.feedback.info,
            ));
            lines.push(Line::from(vec![
                Span::styled("█".repeat(filled), theme.accent.primary),
                Span::styled("░".repeat(bar_w.saturating_sub(filled)), theme.text.subdued),
                Span::styled(format!(" {pct:>3}%"), theme.text.primary),
            ]));
        }
        UpdateState::Verifying => {
            lines.push(Line::styled(
                format!("{} Verifying & smoke-testing…", spinner_glyph(state.spinner_frame)),
                theme.feedback.info,
            ));
        }
        UpdateState::Checking => {
            lines.push(Line::styled(
                format!("{} Checking GitHub Releases…", spinner_glyph(state.spinner_frame)),
                theme.feedback.info,
            ));
        }
        UpdateState::Available { manual: None } => {
            lines.push(Line::styled(
                "Mode is check_only — ready to download.",
                theme.feedback.info,
            ));
        }
        UpdateState::Available { manual: Some(reason) } => {
            lines.push(Line::styled(
                reason.badge(),
                theme.feedback.warning.add_modifier(Modifier::BOLD),
            ));
            for l in wrap_text(reason.explanation(state.os_target), w) {
                lines.push(Line::styled(l, theme.text.subdued));
            }
            lines.push(Line::styled(
                truncate(&format!("$ {}", reason.command(state.os_target)), w),
                theme.accent.primary,
            ));
        }
        UpdateState::Error { signature: true } => {
            lines.push(Line::styled(
                "× Ed25519 signature mismatch",
                theme.feedback.error.add_modifier(Modifier::BOLD),
            ));
            for l in wrap_text("Manifest failed verification; staging refused.", w) {
                lines.push(Line::styled(l, theme.feedback.error));
            }
        }
        UpdateState::Error { signature: false } => {
            lines.push(Line::styled(
                "× Network error checking releases",
                theme.feedback.error.add_modifier(Modifier::BOLD),
            ));
            lines.push(Line::styled("Retry below or inspect update.log.", theme.text.subdued));
        }
        UpdateState::UpToDate => {
            lines.push(Line::styled(
                format!("Mode: {} · checked 12m ago", state.updates_mode.key_value()),
                theme.text.subdued,
            ));
        }
        UpdateState::Applying { .. } => {}
    }

    lines.push(Line::default());
    lines.push(Line::styled("Actions", theme.text.subdued));

    let actions = action_labels(state);
    if !actions.is_empty() {
        let sel = state.variant_b_action.min(actions.len() - 1);
        state.variant_b_action = sel;
        let base_y = content_area.y + lines.len() as u16;
        for (idx, &(label, act)) in actions.iter().enumerate() {
            let focused = idx == sel;
            let marker = if focused { "› " } else { "  " };
            let style = if focused {
                theme.selection.focused
            } else if idx == 0 {
                theme.accent.primary
            } else {
                theme.text.primary
            };
            lines.push(Line::styled(truncate(&format!("{marker}{label}"), w), style));
            let row_y = base_y + idx as u16;
            if row_y < content_area.bottom() {
                state.record_hit(Rect::new(content_area.x, row_y, content_area.width, 1), act);
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), content_area);
}

fn render_stacked_confirm_modal(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    main: Rect,
    theme: &Theme,
) {
    let w = main.width.saturating_sub(6).min(60);
    let extra_sessions = state.working_sessions.min(WORKING_SESSION_NAMES.len());
    let h = (11 + extra_sessions as u16).min(main.height.saturating_sub(2));
    let area = centered_rect(main, w, h);
    frame.render_widget(Clear, area);

    let title = format!(" Update Shaman to v{TARGET_VERSION} ");
    let block = titled_overlay_block(title, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cw = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for l in wrap_text(&scope_sentence(state.outlook), cw) {
        lines.push(Line::styled(l, theme.text.primary));
    }
    lines.push(Line::default());

    let work_style = if state.working_sessions > 0 {
        theme.feedback.warning.add_modifier(Modifier::BOLD)
    } else {
        theme.text.subdued
    };
    for l in wrap_text(&working_sentence(state.working_sessions), cw) {
        lines.push(Line::styled(l, work_style));
    }
    for name in WORKING_SESSION_NAMES.iter().take(state.working_sessions) {
        lines.push(Line::styled(
            truncate(&format!("  • {name}"), cw),
            theme.text.subdued,
        ));
    }

    let [text_area, btn_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(2)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), text_area);

    let accept_label = "[ Update & restart (Enter) ]";
    let cancel_label = "[ Cancel (Esc) ]";
    let accept_style = if state.confirm_focus_accept {
        if state.working_sessions > 0 {
            theme.feedback.error.add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            theme.selection.focused
        }
    } else {
        theme.text.primary
    };
    let cancel_style = if !state.confirm_focus_accept {
        theme.selection.focused
    } else {
        theme.text.subdued
    };

    let btn_row = Line::from(vec![
        Span::styled(cancel_label, cancel_style),
        Span::raw("   "),
        Span::styled(accept_label, accept_style),
    ]);
    let btn_lines = vec![
        Line::styled("─".repeat(cw), theme.border.subdued),
        btn_row,
    ];
    frame.render_widget(Paragraph::new(btn_lines), btn_area);

    let y = btn_area.y + 1;
    let cancel_w = cancel_label.width() as u16;
    let accept_x = btn_area.x + cancel_w + 3;
    state.record_hit(Rect::new(btn_area.x, y, cancel_w, 1), ClickAction::ConfirmCancel);
    state.record_hit(
        Rect::new(accept_x, y, accept_label.width() as u16, 1),
        ClickAction::ConfirmAccept,
    );
}

fn render_stepped_applying_modal(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    app_area: Rect,
    step: usize,
    outcome: ApplyOutcome,
    theme: &Theme,
) {
    frame.render_widget(Block::default().style(theme.surface.overlay), app_area);
    let area = centered_rect(app_area, 64, 13);
    frame.render_widget(Clear, area);

    let block = titled_overlay_block(format!(" Updating Shaman to v{TARGET_VERSION} "), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, phase) in APPLY_PHASES.iter().enumerate() {
        let (glyph, style) = if idx < step {
            ("✓ ", theme.feedback.success)
        } else if idx == step {
            (spinner_glyph(state.spinner_frame), theme.feedback.warning)
        } else {
            ("· ", theme.text.subdued)
        };
        let label = if idx == APPLY_PHASES.len() - 1 {
            match outcome {
                ApplyOutcome::UnixReexec => "Re-execing shaman v0.6.0 in this terminal…",
                ApplyOutcome::CleanExit => "Exiting cleanly (run `shaman` again)…",
                ApplyOutcome::Rollback => "Verifying health gate…",
            }
        } else {
            *phase
        };
        let pad = if idx == step { " " } else { "" };
        lines.push(Line::from(vec![
            Span::styled(format!("{glyph}{pad}"), style),
            Span::styled(
                truncate(label, usize::from(inner.width.saturating_sub(3))),
                if idx == step {
                    theme.text.primary.add_modifier(Modifier::BOLD)
                } else if idx < step {
                    theme.text.subdued
                } else {
                    theme.text.subdued
                },
            ),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::styled(
        format!(
            "If /health fails, Shaman restores v{CURRENT_VERSION} + shaman.db automatically."
        ),
        theme.text.subdued,
    ));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_settings_panel(frame: &mut Frame<'_>, state: &mut ProtoState, main: Rect, theme: &Theme) {
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(112),
        main.height.saturating_sub(2).min(20),
    );
    frame.render_widget(Clear, area);
    let block = titled_overlay_block(" Settings (Variant B: Top Software Update Row) ", theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [tab_area, body_area, foot_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(inner);

    render_settings_tabs(frame, state, tab_area, theme);

    let [list_area, pane_area] = Layout::horizontal([
        Constraint::Percentage(48),
        Constraint::Percentage(52),
    ])
    .spacing(1)
    .areas(body_area);

    let status_val = match state.update_state {
        UpdateState::Ready => format!("v{TARGET_VERSION} ready →"),
        UpdateState::Available { manual: Some(_) } => format!("v{TARGET_VERSION} manual →"),
        UpdateState::Available { manual: None } => format!("v{TARGET_VERSION} available →"),
        UpdateState::Checking => "checking…".to_owned(),
        UpdateState::Downloading { pct } => format!("downloading {pct}%"),
        UpdateState::Verifying => "verifying…".to_owned(),
        UpdateState::Error { .. } => "check failed →".to_owned(),
        UpdateState::UpToDate | UpdateState::Applying { .. } => format!("v{CURRENT_VERSION} · up to date"),
    };

    let rows: &[(&str, String, bool)] = &[
        ("Software update", status_val, true),
        ("updates.mode", state.updates_mode.key_value().to_owned(), false),
        ("auto_settle_after", "7d".to_owned(), false),
        ("workspace_roots", "1 path".to_owned(), false),
        ("serve.enabled", "off".to_owned(), false),
    ];
    let focused = state.settings_row.min(rows.len() - 1);
    state.settings_row = focused;

    let lw = usize::from(list_area.width);
    let mut list_lines = Vec::new();
    for (idx, (key, val, is_action)) in rows.iter().enumerate() {
        let sel = idx == focused;
        let marker = if sel { "› " } else { "  " };
        let gap = lw
            .saturating_sub(marker.width() + key.width() + val.width())
            .max(1);
        let style = if sel {
            theme.selection.focused
        } else if *is_action {
            theme.accent.primary
        } else {
            theme.text.primary
        };
        let val_style = if sel {
            style
        } else if *is_action && matches!(state.update_state, UpdateState::Ready) {
            theme.feedback.info
        } else {
            theme.text.subdued
        };
        list_lines.push(Line::from(vec![
            Span::styled(format!("{marker}{key}"), style),
            Span::styled(" ".repeat(gap), style),
            Span::styled(val.clone(), val_style),
        ]));
        state.record_hit(
            Rect::new(list_area.x, list_area.y + idx as u16, list_area.width, 1),
            ClickAction::SettingsRow(idx),
        );
    }
    frame.render_widget(Paragraph::new(list_lines), list_area);

    let pane_block = Block::default()
        .borders(Borders::LEFT)
        .border_style(theme.border.default);
    let pane_inner = pane_block.inner(pane_area);
    let padded = Rect::new(
        pane_inner.x + 1,
        pane_inner.y,
        pane_inner.width.saturating_sub(1),
        pane_inner.height,
    );
    frame.render_widget(pane_block, pane_area);

    let pw = usize::from(padded.width);
    let mut pane_lines = Vec::new();
    if focused == 0 {
        pane_lines.push(Line::styled(
            format!("Software update · Shaman v{CURRENT_VERSION}"),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled(
            format!("{} · stable track", state.os_target.install_target()),
            theme.text.subdued,
        ));
        pane_lines.push(Line::default());
        let summary = match state.update_state {
            UpdateState::Ready => {
                "Shaman v0.6.0 is verified and staged. Press Enter to open /update and review release notes."
            }
            UpdateState::UpToDate => {
                "You're on the latest stable release. Press Enter or c to check GitHub Releases now."
            }
            _ => "Press Enter to open /update for full details, release notes, or manual instructions.",
        };
        for l in wrap_text(summary, pw) {
            pane_lines.push(Line::styled(l, theme.text.primary));
        }
    } else if focused == 1 {
        pane_lines.push(Line::styled(
            "updates.mode",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled("Server Setting · General · Fixed", theme.text.subdued));
        pane_lines.push(Line::default());
        for l in wrap_text(state.updates_mode.summary(), pw) {
            pane_lines.push(Line::styled(l, theme.text.primary));
        }
    } else {
        pane_lines.push(Line::styled(
            rows[focused].0,
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled("Existing General Setting.", theme.text.subdued));
    }
    frame.render_widget(Paragraph::new(pane_lines), padded);

    let foot = if focused == 0 {
        "Enter open /update · c check now · ↑↓ move · ←→ tabs · Esc close"
    } else {
        "Enter/Space cycle value · ↑↓ move · ←→ tabs · Esc close"
    };
    frame.render_widget(Paragraph::new(Line::styled(foot, theme.text.subdued)), foot_area);
}
