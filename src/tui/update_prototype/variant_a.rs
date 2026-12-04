//! Variant A — Transient `ApplicationNotice` + Compact Centered Modal (`/update`) + Inline Arming.
//!
//! Philosophy:
//! - Zero persistent update chrome on Landing, Session footer, or Sidebar.
//! - Routine update availability surfaces once via the existing transient `ApplicationNotice` line
//!   (dismissed by the reader's next interaction, strictly honoring `CONTEXT.md` `Notice` rules).
//! - `/update` opens a single compact centered overlay (`~74` cols, like `/serve` and `/context`).
//! - Confirming over local working turns / Remote Outlook uses `/serve`-style press-again inline
//!   arming inside the same overlay rather than stacking a second modal.
//! - Settings (`General` tab) stays 100% pure schema: `updates.mode` row + passive Details pane.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

use super::shared::{
    APPLY_PHASES, ActiveSurface, CURRENT_VERSION, ClickAction, ProtoState, RELEASE_URL,
    TARGET_VERSION, UpdateState, build_release_note_lines, centered_rect, render_host_chrome,
    rollback_notice_line, scope_sentence, spinner_glyph, titled_overlay_block, truncate,
    working_sentence, wrap_text,
};

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, app_area: Rect, theme: &Theme) {
    let top_notice = rollback_notice_line(state, theme).or_else(|| transient_update_notice(state, theme));

    // Variant A adds zero persistent footer or sidebar chrome.
    let (main, _composer) = render_host_chrome(frame, state, app_area, theme, top_notice, None, None);

    match state.surface {
        ActiveSurface::UpdateOverlay | ActiveSurface::ConfirmModal => {
            render_compact_modal(frame, state, main, theme);
        }
        ActiveSurface::SettingsPanel => {
            render_settings_panel(frame, state, main, theme);
        }
        _ => {}
    }

    if let UpdateState::Applying { step, .. } = state.update_state {
        render_applying_box(frame, state, app_area, step, theme);
    }
}

fn transient_update_notice(
    state: &ProtoState,
    theme: &Theme,
) -> Option<(String, Style, Option<ClickAction>)> {
    if state.notice_dismissed || state.is_snoozed() {
        return None;
    }
    match state.update_state {
        UpdateState::Ready => Some((
            format!("i Shaman v{TARGET_VERSION} is ready · /update to review and install"),
            theme.feedback.info,
            Some(ClickAction::OpenUpdate),
        )),
        UpdateState::Available { manual: None } => Some((
            format!("i Shaman v{TARGET_VERSION} is available · /update to download"),
            theme.feedback.info,
            Some(ClickAction::OpenUpdate),
        )),
        UpdateState::Available { manual: Some(reason) } => Some((
            format!(
                "! Shaman v{TARGET_VERSION} available ({}) · /update for instructions",
                reason.badge()
            ),
            theme.feedback.warning,
            Some(ClickAction::OpenUpdate),
        )),
        UpdateState::Error { .. } => Some((
            "× Update check failed · /update to retry or see the log".to_owned(),
            theme.feedback.error,
            Some(ClickAction::OpenUpdate),
        )),
        _ => None,
    }
}

fn render_compact_modal(frame: &mut Frame<'_>, state: &mut ProtoState, main: Rect, theme: &Theme) {
    let max_w = main.width.saturating_sub(4).min(76);
    let max_h = main.height.saturating_sub(2).min(24);
    let area = centered_rect(main, max_w, max_h);
    frame.render_widget(Clear, area);

    let block = titled_overlay_block(" Update (Variant A: Compact Modal) ", theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let w = usize::from(inner.width);
    let mut header_lines: Vec<Line<'static>> = Vec::new();

    // Version & status headline
    let (status_badge, badge_style) = match state.update_state {
        UpdateState::Ready => ("Ready to install", theme.feedback.success),
        UpdateState::Available { manual: None } => ("Available (not downloaded)", theme.feedback.info),
        UpdateState::Available { manual: Some(reason) } => (reason.badge(), theme.feedback.warning),
        UpdateState::Checking => ("Checking…", theme.feedback.info),
        UpdateState::Downloading { .. } => ("Downloading…", theme.feedback.info),
        UpdateState::Verifying => ("Verifying signature & smoke test…", theme.feedback.info),
        UpdateState::UpToDate => ("Up to date", theme.feedback.success),
        UpdateState::Error { signature: true } => ("Signature verification failed", theme.feedback.error),
        UpdateState::Error { signature: false } => ("Update check/download failed", theme.feedback.error),
        UpdateState::Applying { .. } => ("Applying…", theme.feedback.warning),
    };

    header_lines.push(Line::from(vec![
        Span::styled(
            match state.update_state {
                UpdateState::UpToDate => format!("Shaman v{CURRENT_VERSION}"),
                _ => format!("Shaman v{CURRENT_VERSION} → v{TARGET_VERSION}"),
            },
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(status_badge, badge_style.add_modifier(Modifier::BOLD)),
    ]));

    header_lines.push(Line::styled(
        format!(
            "Target: {} · Track: stable · Mode: {}",
            state.os_target.install_target(),
            state.updates_mode.key_value()
        ),
        theme.text.subdued,
    ));

    // State-specific detail block
    match state.update_state {
        UpdateState::Ready => {
            let mac = if state.os_target == super::shared::OsTarget::MacOsApp {
                " · Apple Developer ID"
            } else {
                ""
            };
            header_lines.push(Line::styled(
                format!("✓ Ed25519 manifest verified · SHA-256 digest{mac} · --version smoke test"),
                theme.feedback.success,
            ));
        }
        UpdateState::Downloading { pct } => {
            let bar_w = w.saturating_sub(24).clamp(10, 32);
            let filled = (bar_w * usize::from(pct)) / 100;
            let bar = format!(
                "{}{}",
                "█".repeat(filled),
                "░".repeat(bar_w.saturating_sub(filled))
            );
            header_lines.push(Line::from(vec![
                Span::styled(
                    format!("{} Downloading ", spinner_glyph(state.spinner_frame)),
                    theme.feedback.info,
                ),
                Span::styled(bar, theme.accent.primary),
                Span::styled(format!(" {pct:>3}%"), theme.text.primary),
            ]));
        }
        UpdateState::Verifying => {
            header_lines.push(Line::styled(
                format!(
                    "{} Verifying Ed25519 signature, SHA-256 archive digest, and smoke test…",
                    spinner_glyph(state.spinner_frame)
                ),
                theme.feedback.info,
            ));
        }
        UpdateState::Checking => {
            header_lines.push(Line::styled(
                format!(
                    "{} Checking GitHub Releases (HEAD /releases/latest)…",
                    spinner_glyph(state.spinner_frame)
                ),
                theme.feedback.info,
            ));
        }
        UpdateState::Available { manual: Some(reason) } => {
            for line in wrap_text(reason.explanation(state.os_target), w) {
                header_lines.push(Line::styled(line, theme.feedback.warning));
            }
            header_lines.push(Line::from(vec![
                Span::styled("Run: ", theme.text.subdued),
                Span::styled(
                    truncate(reason.command(state.os_target), w.saturating_sub(5)),
                    theme.accent.primary.add_modifier(Modifier::BOLD),
                ),
            ]));
        }
        UpdateState::Error { signature: true } => {
            for line in wrap_text(
                "Ed25519 manifest signature did not verify against Shaman's embedded release keys. Staging was refused and any previous staged build was preserved.",
                w,
            ) {
                header_lines.push(Line::styled(line, theme.feedback.error));
            }
        }
        UpdateState::Error { signature: false } => {
            for line in wrap_text(
                "Could not reach GitHub Releases (connection timed out). Background checks back off automatically, or press c to retry now.",
                w,
            ) {
                header_lines.push(Line::styled(line, theme.feedback.error));
            }
        }
        UpdateState::UpToDate => {
            header_lines.push(Line::styled(
                "Last checked 12m ago · No newer stable release found.",
                theme.text.subdued,
            ));
        }
        _ => {}
    }

    header_lines.push(Line::styled("─".repeat(w), theme.border.subdued));

    // Footer (either inline press-again arming OR normal key hint strip)
    let mut footer_lines: Vec<Line<'static>> = Vec::new();
    if state.variant_a_armed && state.update_state == UpdateState::Ready {
        footer_lines.push(Line::styled("─".repeat(w), theme.feedback.warning));
        for l in wrap_text(&scope_sentence(state.outlook), w) {
            footer_lines.push(Line::styled(l, theme.text.primary));
        }
        let work_style = if state.working_sessions > 0 {
            theme.feedback.warning.add_modifier(Modifier::BOLD)
        } else {
            theme.text.subdued
        };
        for l in wrap_text(&working_sentence(state.working_sessions), w) {
            footer_lines.push(Line::styled(l, work_style));
        }
        footer_lines.push(Line::from(vec![
            Span::styled(
                "Press u / Enter again to update & restart",
                if state.working_sessions > 0 {
                    theme.feedback.error.add_modifier(Modifier::BOLD)
                } else {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                },
            ),
            Span::styled("  ·  any other key cancels", theme.text.subdued),
        ]));
    } else {
        footer_lines.push(Line::styled("─".repeat(w), theme.border.subdued));
        let keys = match state.update_state {
            UpdateState::Ready => "u update & restart · ↑↓ scroll notes · c check · g GitHub URL · Esc close",
            UpdateState::Available { manual: None } => "d download & stage · ↑↓ scroll notes · c check · Esc close",
            UpdateState::Available { manual: Some(_) } => "y copy command · ↑↓ scroll notes · c check · Esc close",
            UpdateState::Error { .. } => "c retry check · g GitHub URL · Esc close",
            UpdateState::UpToDate => "c check now · Esc close",
            UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Verifying => {
                "↑↓ scroll notes · Esc close (continues in background)"
            }
            UpdateState::Applying { .. } => "",
        };
        footer_lines.push(Line::styled(truncate(keys, w), theme.text.subdued));
    }

    let header_h = header_lines.len() as u16;
    let footer_h = footer_lines.len() as u16;
    let [head_area, body_area, foot_area] = Layout::vertical([
        Constraint::Length(header_h.min(inner.height.saturating_sub(3))),
        Constraint::Min(1),
        Constraint::Length(footer_h.min(inner.height)),
    ])
    .areas(inner);

    frame.render_widget(Paragraph::new(header_lines), head_area);

    // Scrollable release notes body
    let note_lines = if matches!(state.update_state, UpdateState::UpToDate) {
        vec![
            Line::styled(
                format!("You are running Shaman v{CURRENT_VERSION} (stable)."),
                theme.text.primary,
            ),
            Line::default(),
            Line::styled(format!("Release page: {RELEASE_URL}"), theme.text.subdued),
        ]
    } else {
        build_release_note_lines(w, false, theme)
    };
    let max_scroll = note_lines
        .len()
        .saturating_sub(usize::from(body_area.height));
    let scroll = state.notes_scroll.min(max_scroll);
    state.notes_scroll = scroll;
    let visible: Vec<Line<'static>> = note_lines
        .into_iter()
        .skip(scroll)
        .take(usize::from(body_area.height))
        .collect();
    frame.render_widget(Paragraph::new(visible), body_area);

    frame.render_widget(Paragraph::new(footer_lines), foot_area);
    state.record_hit(foot_area, ClickAction::OverlayPrimary);
}

fn render_applying_box(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    app_area: Rect,
    step: usize,
    theme: &Theme,
) {
    // Mirrors `render_reconnect_overlay`: dim whole frame + compact centered box.
    frame.render_widget(Block::default().style(theme.surface.overlay), app_area);
    let area = centered_rect(app_area, 56, 7);
    frame.render_widget(Clear, area);
    let phase = APPLY_PHASES
        .get(step)
        .copied()
        .unwrap_or("Finishing update…");
    let lines = vec![
        Line::styled(
            format!(
                "{} Updating Shaman to v{TARGET_VERSION}…",
                spinner_glyph(state.spinner_frame)
            ),
            theme.feedback.warning.add_modifier(Modifier::BOLD),
        ),
        Line::default(),
        Line::styled(phase, theme.text.primary),
        Line::styled(
            format!("If startup fails, v{CURRENT_VERSION} and your sessions are restored."),
            theme.text.subdued,
        ),
    ];
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false })
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.border.default)
                    .style(theme.surface.elevated),
            ),
        area,
    );
}

fn render_settings_panel(frame: &mut Frame<'_>, state: &mut ProtoState, main: Rect, theme: &Theme) {
    let area = centered_rect(main, main.width.saturating_sub(4).min(110), main.height.saturating_sub(2).min(20));
    frame.render_widget(Clear, area);
    let block = titled_overlay_block(" Settings (Variant A: Pure Schema Row) ", theme);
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

    let rows: &[(&str, String)] = &[
        ("updates.mode", state.updates_mode.key_value().to_owned()),
        ("auto_settle_after", "7d".to_owned()),
        ("workspace_roots", "1 path".to_owned()),
        ("serve.enabled", "off".to_owned()),
        ("derivation.enabled", "on".to_owned()),
    ];
    let focused = state.settings_row.min(rows.len() - 1);
    state.settings_row = focused;

    let mut list_lines = Vec::new();
    let lw = usize::from(list_area.width);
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

    // Right details pane (passive description only)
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
            "updates.mode",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled("Server Setting · General · Fixed", theme.text.subdued));
        pane_lines.push(Line::default());
        for l in wrap_text(state.updates_mode.summary(), pw) {
            pane_lines.push(Line::styled(l, theme.text.primary));
        }
        pane_lines.push(Line::default());
        pane_lines.push(Line::styled(
            format!("Values: auto (default) · check_only · off"),
            theme.text.subdued,
        ));
        pane_lines.push(Line::default());
        pane_lines.push(Line::styled(
            format!("Installed: Shaman v{CURRENT_VERSION} (stable)"),
            theme.text.subdued,
        ));
        pane_lines.push(Line::styled(
            "Use /update to check for updates or review release notes.",
            theme.text.subdued,
        ));
    } else {
        pane_lines.push(Line::styled(
            rows[focused].0,
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        pane_lines.push(Line::styled(
            "Existing General Setting (focus updates.mode to compare variants).",
            theme.text.subdued,
        ));
    }
    frame.render_widget(Paragraph::new(pane_lines), padded);

    frame.render_widget(
        Paragraph::new(Line::styled(
            "↑↓ move · Enter/Space cycle value · ←→ tabs · Esc close",
            theme.text.subdued,
        )),
        foot_area,
    );
}

pub(super) fn render_settings_tabs(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let tabs = ["General", "Providers", "Appearance", "Transcript", "Source Control", "Experimental"];
    let mut spans = Vec::new();
    let mut x = area.x;
    for (idx, title) in tabs.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::raw("  "));
            x += 2;
        }
        let style = if idx == state.settings_tab {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.subdued
        };
        spans.push(Span::styled(*title, style));
        let tw = title.width() as u16;
        state.record_hit(Rect::new(x, area.y, tw, 1), ClickAction::SettingsTab(idx));
        x += tw;
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
