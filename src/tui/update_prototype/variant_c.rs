//! Variant C — Sidebar Footer Badge + Docked Above-Composer Drawer + Interactive `updates.mode` Details.
//!
//! Philosophy:
//! - Leaves top `ApplicationNotice`, Session header, AND Composer footer completely untouched.
//! - Surfaces an ambient, clickable, snoozable badge pinned to the bottom of the Sidebar
//!   (falling back to a tiny footer tag ONLY when the Sidebar is hidden).
//! - `/update` opens as a **docked drawer directly above the composer** (like `Subagent Picker`),
//!   keeping the open Session Transcript and Working Indicator visible above it!
//! - Supports tabbed `[1] Overview` / `[2] Release notes` plus an in-place Confirm step naming
//!   each working local Session right beneath your live Transcript.
//! - Settings (`General` tab) stays 100% pure schema in the left list (zero synthetic rows),
//!   while giving the right Details pane live update status + direct `c check` / `u /update` shortcuts
//!   when `updates.mode` is focused.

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
    APPLY_PHASES, ActiveSurface, ApplyOutcome, CURRENT_VERSION, ClickAction, DrawerTab, OsTarget,
    ProtoState, RELEASE_URL, TARGET_VERSION, UpdateState, WORKING_SESSION_NAMES,
    build_release_note_lines, centered_rect, render_host_chrome, rollback_notice_line,
    scope_sentence, spinner_glyph, titled_overlay_block, truncate, working_sentence, wrap_text,
};
use super::variant_a::render_settings_tabs;

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, app_area: Rect, theme: &Theme) {
    let top_notice = rollback_notice_line(state, theme);

    let badge = sidebar_update_badge(state, theme);
    // If Sidebar is closed, gracefully show a compact fallback tag in the footer so the user isn't blind.
    let (sidebar_pill, footer_fallback) = if state.sidebar_open && app_area.width >= 76 {
        (badge, None)
    } else {
        (None, badge)
    };

    let (main, composer_area) = render_host_chrome(
        frame,
        state,
        app_area,
        theme,
        top_notice,
        footer_fallback,
        sidebar_pill,
    );

    match state.surface {
        ActiveSurface::UpdateOverlay | ActiveSurface::ConfirmModal => {
            render_docked_drawer(frame, state, main, composer_area, theme);
        }
        ActiveSurface::SettingsPanel => {
            render_settings_panel(frame, state, main, theme);
        }
        _ => {}
    }

    if let UpdateState::Applying { step, outcome } = state.update_state {
        render_applying_banner(frame, state, app_area, step, outcome, theme);
    }
}

fn sidebar_update_badge(
    state: &ProtoState,
    theme: &Theme,
) -> Option<(String, Style, ClickAction)> {
    if state.is_snoozed() {
        return None;
    }
    match state.update_state {
        UpdateState::Ready => Some((
            format!("↑ Update v{TARGET_VERSION}  /update"),
            theme.feedback.info.add_modifier(Modifier::BOLD),
            ClickAction::OpenUpdate,
        )),
        UpdateState::Available { manual: None } => Some((
            format!("↑ v{TARGET_VERSION} available"),
            theme.text.primary,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Available { manual: Some(_) } => Some((
            format!("! v{TARGET_VERSION} · manual"),
            theme.feedback.warning,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Downloading { pct } => Some((
            format!("{} Updating {pct}%", spinner_glyph(state.spinner_frame)),
            theme.feedback.info,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Verifying => Some((
            format!("{} Verifying v{TARGET_VERSION}", spinner_glyph(state.spinner_frame)),
            theme.feedback.info,
            ClickAction::OpenUpdate,
        )),
        UpdateState::Error { .. } => Some((
            "× Update failed · /update".to_owned(),
            theme.feedback.error,
            ClickAction::OpenUpdate,
        )),
        UpdateState::UpToDate | UpdateState::Checking | UpdateState::Applying { .. } => None,
    }
}

fn render_docked_drawer(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    main: Rect,
    composer_area: Rect,
    theme: &Theme,
) {
    let desired_h: u16 = match state.drawer_tab {
        DrawerTab::Overview => 12,
        DrawerTab::ReleaseNotes => 16,
        DrawerTab::Confirm => 10 + state.working_sessions.min(2) as u16,
    };
    let max_h = composer_area
        .y
        .saturating_sub(main.y + 1)
        .max(8)
        .min(main.height.saturating_sub(4));
    let h = desired_h.min(max_h);
    let w = composer_area.width.min(main.width.saturating_sub(4));
    let y = composer_area.y.saturating_sub(h);
    let area = Rect::new(composer_area.x, y, w, h);

    frame.render_widget(Clear, area);

    let title = match state.drawer_tab {
        DrawerTab::Confirm => format!(" Confirm Update to v{TARGET_VERSION} (Variant C: Docked) "),
        _ => " /update (Variant C: Docked Drawer — Transcript stays visible above) ".to_owned(),
    };
    let block = titled_overlay_block(title, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cw = usize::from(inner.width);

    if state.drawer_tab == DrawerTab::Confirm {
        render_drawer_confirm(frame, state, inner, theme);
        return;
    }

    let [tab_row, content_area, foot_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);

    // Tab bar inside drawer
    let overview_label = "[1] Overview";
    let notes_label = "[2] Release notes (2)";
    let badge = match state.update_state {
        UpdateState::Ready => format!("v{CURRENT_VERSION} → v{TARGET_VERSION} · ✓ verified"),
        UpdateState::UpToDate => format!("v{CURRENT_VERSION} · up to date"),
        UpdateState::Available { manual: Some(r) } => format!("v{TARGET_VERSION} · {}", r.badge()),
        UpdateState::Available { manual: None } => format!("v{CURRENT_VERSION} → v{TARGET_VERSION}"),
        UpdateState::Downloading { pct } => format!("{} downloading {pct}%", spinner_glyph(state.spinner_frame)),
        UpdateState::Verifying => format!("{} verifying…", spinner_glyph(state.spinner_frame)),
        UpdateState::Checking => format!("{} checking…", spinner_glyph(state.spinner_frame)),
        UpdateState::Error { .. } => "× failed".to_owned(),
        UpdateState::Applying { .. } => "applying…".to_owned(),
    };
    let gap = cw
        .saturating_sub(overview_label.width() + 2 + notes_label.width() + badge.width())
        .max(1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                overview_label,
                if state.drawer_tab == DrawerTab::Overview {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                } else {
                    theme.text.subdued
                },
            ),
            Span::raw("  "),
            Span::styled(
                notes_label,
                if state.drawer_tab == DrawerTab::ReleaseNotes {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                } else {
                    theme.text.subdued
                },
            ),
            Span::raw(" ".repeat(gap)),
            Span::styled(truncate(&badge, cw / 2), theme.text.subdued),
        ])),
        tab_row,
    );
    state.record_hit(
        Rect::new(tab_row.x, tab_row.y, overview_label.width() as u16, 1),
        ClickAction::DrawerTab(DrawerTab::Overview),
    );
    state.record_hit(
        Rect::new(
            tab_row.x + overview_label.width() as u16 + 2,
            tab_row.y,
            notes_label.width() as u16,
            1,
        ),
        ClickAction::DrawerTab(DrawerTab::ReleaseNotes),
    );

    match state.drawer_tab {
        DrawerTab::Overview => {
            let mut lines: Vec<Line<'static>> = Vec::new();
            match state.update_state {
                UpdateState::Ready => {
                    let mac = if state.os_target == OsTarget::MacOsApp {
                        " · Apple Developer ID"
                    } else {
                        ""
                    };
                    lines.push(Line::styled(
                        format!(
                            "✓ Staged for {} · Ed25519 + SHA-256{mac}",
                            state.os_target.install_target()
                        ),
                        theme.feedback.success,
                    ));
                    lines.extend(build_release_note_lines(cw, true, theme));
                    lines.push(Line::default());
                    let impact_style = if state.working_sessions > 0 {
                        theme.feedback.warning
                    } else {
                        theme.text.subdued
                    };
                    lines.push(Line::styled(
                        truncate(
                            &format!(
                                "Impact: {} · {}",
                                match state.outlook {
                                    super::shared::ProtoOutlook::Local => "this machine",
                                    super::shared::ProtoOutlook::Remote(r) => r,
                                },
                                working_sentence(state.working_sessions)
                            ),
                            cw,
                        ),
                        impact_style,
                    ));
                }
                UpdateState::Available { manual: None } => {
                    lines.push(Line::styled(
                        format!("Shaman v{TARGET_VERSION} is available (mode: check_only)."),
                        theme.feedback.info,
                    ));
                    lines.extend(build_release_note_lines(cw, true, theme));
                }
                UpdateState::Available { manual: Some(reason) } => {
                    for l in wrap_text(reason.explanation(state.os_target), cw) {
                        lines.push(Line::styled(l, theme.feedback.warning));
                    }
                    lines.push(Line::default());
                    lines.push(Line::from(vec![
                        Span::styled("Upgrade command: ", theme.text.subdued),
                        Span::styled(
                            truncate(reason.command(state.os_target), cw.saturating_sub(17)),
                            theme.accent.primary.add_modifier(Modifier::BOLD),
                        ),
                    ]));
                }
                UpdateState::Downloading { pct } => {
                    let bar_w = cw.saturating_sub(26).clamp(10, 36);
                    let filled = (bar_w * usize::from(pct)) / 100;
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!("{} Downloading v{TARGET_VERSION} ", spinner_glyph(state.spinner_frame)),
                            theme.feedback.info,
                        ),
                        Span::styled("█".repeat(filled), theme.accent.primary),
                        Span::styled("░".repeat(bar_w.saturating_sub(filled)), theme.text.subdued),
                        Span::styled(format!(" {pct:>3}%"), theme.text.primary),
                    ]));
                    lines.push(Line::styled(
                        "You can press Esc to keep working while Shaman stages in the background.",
                        theme.text.subdued,
                    ));
                }
                UpdateState::Verifying => {
                    lines.push(Line::styled(
                        format!(
                            "{} Verifying Ed25519 signature, SHA-256 digest, and smoke test…",
                            spinner_glyph(state.spinner_frame)
                        ),
                        theme.feedback.info,
                    ));
                }
                UpdateState::Checking => {
                    lines.push(Line::styled(
                        format!("{} Checking GitHub Releases…", spinner_glyph(state.spinner_frame)),
                        theme.feedback.info,
                    ));
                }
                UpdateState::Error { signature: true } => {
                    for l in wrap_text(
                        "× Ed25519 manifest signature verification failed. Staging was refused; existing staged updates were not modified.",
                        cw,
                    ) {
                        lines.push(Line::styled(l, theme.feedback.error));
                    }
                }
                UpdateState::Error { signature: false } => {
                    lines.push(Line::styled(
                        "× Network error reaching GitHub Releases. Press c to retry or inspect update.log.",
                        theme.feedback.error,
                    ));
                }
                UpdateState::UpToDate => {
                    lines.push(Line::styled(
                        format!(
                            "Shaman v{CURRENT_VERSION} is up to date (checked 12m ago · mode: {}).",
                            state.updates_mode.key_value()
                        ),
                        theme.feedback.success,
                    ));
                    lines.push(Line::styled(format!("Releases: {RELEASE_URL}"), theme.text.subdued));
                }
                UpdateState::Applying { .. } => {}
            }
            frame.render_widget(Paragraph::new(lines), content_area);
        }
        DrawerTab::ReleaseNotes => {
            let notes = build_release_note_lines(cw, false, theme);
            let avail = usize::from(content_area.height);
            let max_scroll = notes.len().saturating_sub(avail);
            let scroll = state.notes_scroll.min(max_scroll);
            state.notes_scroll = scroll;
            let visible: Vec<Line<'static>> = notes.into_iter().skip(scroll).take(avail).collect();
            frame.render_widget(Paragraph::new(visible), content_area);
        }
        DrawerTab::Confirm => unreachable!(),
    }

    let foot_keys = match state.update_state {
        UpdateState::Ready => "Enter update & restart · Tab/n release notes · s snooze · c check · Esc close",
        UpdateState::Available { manual: None } => "Enter download & stage · Tab/n release notes · s snooze · Esc close",
        UpdateState::Available { manual: Some(_) } => "Enter copy command · Tab/n release notes · s snooze · Esc close",
        UpdateState::Error { .. } => "Enter/c retry check · Esc close",
        UpdateState::UpToDate => "c check now · Esc close",
        _ => "Tab/n release notes · Esc close (keeps running)",
    };
    frame.render_widget(
        Paragraph::new(Line::styled(truncate(foot_keys, cw), theme.text.subdued)),
        foot_row,
    );
    state.record_hit(foot_row, ClickAction::OverlayPrimary);
}

fn render_drawer_confirm(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    inner: Rect,
    theme: &Theme,
) {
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
            truncate(&format!("  ▎ {name}"), cw),
            theme.feedback.info,
        ));
    }

    let post_note = if state.os_target.supports_unix_reexec() {
        "After the new server passes /health, this TUI will automatically re-exec v0.6.0."
    } else {
        "After the new server passes /health, this TUI will exit cleanly so you can run `shaman`."
    };
    lines.push(Line::default());
    lines.push(Line::styled(truncate(post_note, cw), theme.text.subdued));

    let [body, foot] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(inner);
    frame.render_widget(Paragraph::new(lines), body);

    let confirm_style = if state.working_sessions > 0 {
        theme.feedback.error.add_modifier(Modifier::BOLD)
    } else {
        theme.accent.primary.add_modifier(Modifier::BOLD)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Enter: Update & restart", confirm_style),
            Span::styled("   ·   Esc: Back to overview", theme.text.subdued),
        ])),
        foot,
    );
    state.record_hit(foot, ClickAction::ConfirmAccept);
}

fn render_applying_banner(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    app_area: Rect,
    step: usize,
    outcome: ApplyOutcome,
    theme: &Theme,
) {
    frame.render_widget(Block::default().style(theme.surface.overlay), app_area);
    let area = centered_rect(app_area, 66, 9);
    frame.render_widget(Clear, area);

    let block = titled_overlay_block(format!(" Updating Shaman to v{TARGET_VERSION} "), theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = usize::from(inner.width);
    let pct = ((step + 1) * 100 / APPLY_PHASES.len()).min(100);
    let bar_w = w.saturating_sub(8).clamp(12, 44);
    let filled = (bar_w * pct) / 100;
    let phase = APPLY_PHASES.get(step).copied().unwrap_or("Finishing…");
    let handoff = match outcome {
        ApplyOutcome::UnixReexec => "Handoff: this Unix TUI will auto-re-exec v0.6.0",
        ApplyOutcome::CleanExit => "Handoff: Windows / peer TUI will exit cleanly",
        ApplyOutcome::Rollback => "Safety: automatic rollback to v0.5.3 if /health fails",
    };

    let lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{} {phase}", spinner_glyph(state.spinner_frame)),
                theme.feedback.warning.add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::default(),
        Line::from(vec![
            Span::styled("█".repeat(filled), theme.accent.primary),
            Span::styled("░".repeat(bar_w.saturating_sub(filled)), theme.text.subdued),
            Span::styled(format!(" {pct:>3}%"), theme.text.primary),
        ]),
        Line::default(),
        Line::styled(truncate(handoff, w), theme.text.primary),
        Line::styled(
            truncate(
                &format!("If startup fails, v{CURRENT_VERSION} and your sessions are restored."),
                w,
            ),
            theme.text.subdued,
        ),
    ];

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_settings_panel(frame: &mut Frame<'_>, state: &mut ProtoState, main: Rect, theme: &Theme) {
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(112),
        main.height.saturating_sub(2).min(20),
    );
    frame.render_widget(Clear, area);
    let block = titled_overlay_block(" Settings (Variant C: Pure List + Live Details) ", theme);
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

    // Pure schema rows only — no synthetic Software update row in the left list.
    let rows: &[(&str, String)] = &[
        ("updates.mode", state.updates_mode.key_value().to_owned()),
        ("auto_settle_after", "7d".to_owned()),
        ("workspace_roots", "1 path".to_owned()),
        ("serve.enabled", "off".to_owned()),
        ("derivation.enabled", "on".to_owned()),
    ];
    let focused = state.settings_row.min(rows.len() - 1);
    state.settings_row = focused;

    let lw = usize::from(list_area.width);
    let mut list_lines = Vec::new();
    for (idx, (key, val)) in rows.iter().enumerate() {
        let sel = idx == focused;
        let marker = if sel { "› " } else { "  " };
        let gap = lw
            .saturating_sub(marker.width() + key.width() + val.width())
            .max(1);
        let style = if sel {
            theme.selection.focused
        } else {
            theme.text.primary
        };
        list_lines.push(Line::from(vec![
            Span::styled(format!("{marker}{key}"), style),
            Span::styled(" ".repeat(gap), style),
            Span::styled(val.clone(), if sel { style } else { theme.text.subdued }),
        ]));
        state.record_hit(
            Rect::new(list_area.x, list_area.y + idx as u16, list_area.width, 1),
            ClickAction::SettingsRow(idx),
        );
    }
    frame.render_widget(Paragraph::new(list_lines), list_area);

    let pane_block = Block::default()
        .borders(Borders::LEFT)
        .border_style(theme.accent.primary);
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
            "updates.mode",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled("Server Setting · General · Fixed", theme.text.subdued));
        pane_lines.push(Line::default());
        for l in wrap_text(state.updates_mode.summary(), pw) {
            pane_lines.push(Line::styled(l, theme.text.primary));
        }
        pane_lines.push(Line::default());
        pane_lines.push(Line::styled("─".repeat(pw), theme.border.subdued));
        let (status, style) = match state.update_state {
            UpdateState::Ready => (format!("v{TARGET_VERSION} verified & ready"), theme.feedback.success),
            UpdateState::Available { manual: Some(r) } => (format!("v{TARGET_VERSION} ({})", r.badge()), theme.feedback.warning),
            UpdateState::Available { manual: None } => (format!("v{TARGET_VERSION} available"), theme.feedback.info),
            UpdateState::Checking => ("Checking GitHub Releases…".to_owned(), theme.feedback.info),
            UpdateState::Downloading { pct } => (format!("Downloading v{TARGET_VERSION} ({pct}%)…"), theme.feedback.info),
            UpdateState::Verifying => ("Verifying signature…".to_owned(), theme.feedback.info),
            UpdateState::Error { .. } => ("Last check failed".to_owned(), theme.feedback.error),
            UpdateState::UpToDate | UpdateState::Applying { .. } => (format!("v{CURRENT_VERSION} · up to date"), theme.text.subdued),
        };
        pane_lines.push(Line::from(vec![
            Span::styled("Status: ", theme.text.subdued),
            Span::styled(status, style.add_modifier(Modifier::BOLD)),
        ]));
        pane_lines.push(Line::styled(
            format!("Install: {}", state.os_target.install_target()),
            theme.text.subdued,
        ));
        pane_lines.push(Line::default());
        pane_lines.push(Line::from(vec![
            Span::styled("c", theme.accent.primary.add_modifier(Modifier::BOLD)),
            Span::styled(" check now   ", theme.text.primary),
            Span::styled("u", theme.accent.primary.add_modifier(Modifier::BOLD)),
            Span::styled(" open /update", theme.text.primary),
        ]));
    } else {
        pane_lines.push(Line::styled(
            rows[focused].0,
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled(
            "Focus updates.mode to see Variant C's live status & inline actions.",
            theme.text.subdued,
        ));
    }
    frame.render_widget(Paragraph::new(pane_lines), padded);

    let foot = if focused == 0 {
        "Enter/Space cycle · c check now · u open /update · ↑↓ move · ←→ tabs · Esc close"
    } else {
        "Enter/Space cycle · ↑↓ move · ←→ tabs · Esc close"
    };
    frame.render_widget(Paragraph::new(Line::styled(foot, theme.text.subdued)), foot_area);
}
