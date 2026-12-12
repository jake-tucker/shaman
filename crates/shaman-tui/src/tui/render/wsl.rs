//! Ratatui rendering for the Windows-only `/wsl` overlay, projecting every
//! host state, distro state, secondary options panel, guarded ADR-0096
//! identity consent, guarded action confirmation, and post-setup handoff
//! directly from [`shaman_client_model::wsl::WslFlow`].

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use shaman_client_model::{
    status::StatusRole,
    wsl::{
        DEFAULT_WINDOWS_REMOTE_NAME, WslConfirmationView, WslDistroAction, WslDistroReading,
        WslHandoffAction, WslHandoffReading, WslHostReading, WslIdentityConsentView, WslNoticeTone,
        WslSetupOptionField,
    },
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

use super::super::{
    selection::SelectionSurface, slots::truncate_to_width, spinner, state::TuiState,
    wsl::WslPointerTarget,
};
use super::{
    SplitBox, centered_rect, clear_over, record_overlay_selection_parts, titled_overlay_block,
    wrapped_lines,
};

const MAX_WIDTH: u16 = 92;
const MAX_HEIGHT: u16 = 24;

/// Draws the `/wsl` overlay over `main`, plus any stacked guarded confirmation
/// or ADR-0096 identity consent prompt.
pub(in crate::tui) fn render_wsl_overlay(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    theme: &Theme,
) {
    state.wsl.targets.forget();
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(MAX_WIDTH),
        main.height.saturating_sub(2).min(MAX_HEIGHT),
    );
    clear_over(frame, state, area);
    let flow = state.model.wsl();
    let title = match flow.host_reading() {
        WslHostReading::Ready {
            wsl_version: Some(version),
        } => format!(" WSL2 distros (WSL {version}) "),
        _ => " WSL2 distros ".to_owned(),
    };
    frame.render_widget(titled_overlay_block(title.as_str(), theme), area);
    let inner = SplitBox::inner(area);
    let [body, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);

    let consent = flow.active_identity_consent();
    let confirmation = flow.confirmation();
    let handoff = flow.handoff();

    if let Some(view) = consent.as_ref() {
        render_identity_consent(frame, state, body, view, theme);
    } else if let Some(view) = confirmation.as_ref() {
        render_confirmation(frame, state, body, view, theme);
    } else if let Some(view) = handoff.as_ref() {
        render_handoff(frame, state, body, view, theme);
    } else {
        render_main_body(frame, state, body, theme);
    }

    let keys = if consent.is_some() || confirmation.is_some() {
        "←→/Tab switch · Enter choose · Esc cancel"
    } else if handoff.is_some() {
        "←→/Tab select · Enter run · c copy command · Esc done"
    } else if flow.options().expanded {
        "↑↓/Tab field · Space toggle pair back · Enter set up · Esc collapse options"
    } else if flow.host_reading().guidance_command().is_some() {
        "c copy command · r refresh · Esc close"
    } else {
        "↑↓ distro · ←→/Tab action · Enter run · o options · c copy · r refresh · Esc close"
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
        SelectionSurface::Wsl,
        &[(body, &[]), (foot, &[])],
    );
}

fn render_main_body(frame: &mut Frame<'_>, state: &TuiState, area: Rect, theme: &Theme) {
    let flow = state.model.wsl();
    let width = area.width;
    let host = flow.host_reading();

    match host {
        WslHostReading::Loading => {
            let spinner = spinner::frame(state.spinner_frame);
            let lines = vec![Line::styled(
                format!("{spinner} Checking WSL2 distributions…"),
                theme.text.subdued,
            )];
            frame.render_widget(Paragraph::new(lines), area);
            return;
        }
        WslHostReading::Unsupported => {
            let lines = wrapped_lines(
                "WSL2 management is only available on Windows.",
                width,
                theme.text.subdued,
            );
            frame.render_widget(Paragraph::new(lines), area);
            return;
        }
        WslHostReading::NotInstalled {
            detail,
            summary,
            command,
        }
        | WslHostReading::LegacyInboxWsl {
            detail,
            summary,
            command,
        } => {
            let mut lines = wrapped_lines(summary, width, theme.text.primary);
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("Run: ", theme.text.subdued),
                Span::styled(
                    command.to_owned(),
                    theme.text.primary.add_modifier(Modifier::BOLD),
                ),
            ]));
            let command_row = lines.len().saturating_sub(1);
            if !detail.is_empty() {
                lines.push(Line::default());
                lines.extend(wrapped_lines(&detail, width, theme.text.subdued));
            }
            append_notice(&mut lines, state, width, theme);
            frame.render_widget(Paragraph::new(lines), area);
            record_body_row(
                state,
                area,
                command_row,
                WslPointerTarget::CopyGuidanceCommand,
            );
            return;
        }
        WslHostReading::NoDistros {
            summary, command, ..
        } => {
            let mut lines = wrapped_lines(summary, width, theme.text.primary);
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("Run: ", theme.text.subdued),
                Span::styled(
                    command.to_owned(),
                    theme.text.primary.add_modifier(Modifier::BOLD),
                ),
            ]));
            let command_row = lines.len().saturating_sub(1);
            append_notice(&mut lines, state, width, theme);
            frame.render_widget(Paragraph::new(lines), area);
            record_body_row(
                state,
                area,
                command_row,
                WslPointerTarget::CopyGuidanceCommand,
            );
            return;
        }
        WslHostReading::Ready { .. } => {}
    }

    let distros = flow.distros();
    if distros.is_empty() {
        let lines = wrapped_lines(
            "No WSL distributions were found. Press r to refresh.",
            width,
            theme.text.subdued,
        );
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    let selected_name = flow.selected_distro_name();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let max_list_rows = usize::from(area.height / 2).clamp(3, 8);
    let selected_index = selected_name
        .and_then(|name| distros.iter().position(|d| d.name == name))
        .unwrap_or(0);
    let scroll_start = if selected_index >= max_list_rows {
        selected_index + 1 - max_list_rows
    } else {
        0
    };
    let visible = &distros[scroll_start..(scroll_start + max_list_rows).min(distros.len())];

    for distro in visible {
        let row_index = lines.len();
        let selected = Some(distro.name.as_str()) == selected_name;
        lines.push(distro_row_line(
            distro,
            selected,
            state.spinner_frame,
            usize::from(width),
            theme,
        ));
        record_body_row(
            state,
            area,
            row_index,
            WslPointerTarget::Distro(distro.name.clone()),
        );
    }

    if let Some(selected) = flow.selected_distro_reading() {
        lines.push(Line::default());
        render_selected_distro_details(&mut lines, area, state, &selected, width, theme);
    }

    append_notice(&mut lines, state, width, theme);
    frame.render_widget(Paragraph::new(lines), area);
}

fn distro_row_line(
    distro: &WslDistroReading,
    selected: bool,
    spinner_frame: usize,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let marker = if selected { "› " } else { "  " };
    let default_tag = if distro.is_default { " *" } else { "" };
    let busy_prefix = if distro.busy {
        format!("{} ", spinner::frame(spinner_frame))
    } else {
        String::new()
    };
    let badge = distro
        .update_badge
        .as_deref()
        .map(|b| format!("  [{b}]"))
        .unwrap_or_default();
    let remote_part = distro
        .remote_name
        .as_deref()
        .filter(|name| *name != distro.name)
        .map(|name| format!(" ({name})"))
        .unwrap_or_default();
    let text = format!(
        "{marker}{}{default_tag}{remote_part} · WSL{} · {busy_prefix}{}{badge}",
        distro.name, distro.wsl_version, distro.status_label
    );
    let style = if selected {
        theme.selection.focused
    } else if distro.disabled {
        theme.text.subdued
    } else {
        status_style(distro.status_tone, theme)
    };
    Line::styled(truncate_to_width(&text, width), style)
}

fn render_selected_distro_details(
    lines: &mut Vec<Line<'static>>,
    area: Rect,
    state: &TuiState,
    distro: &WslDistroReading,
    width: u16,
    theme: &Theme,
) {
    let flow = state.model.wsl();
    let heading = match distro.remote_name.as_deref() {
        Some(remote) => format!("{}  (remote: {remote})", distro.name),
        None => distro.name.clone(),
    };
    lines.push(Line::styled(
        truncate_to_width(&heading, usize::from(width)),
        theme.text.primary.add_modifier(Modifier::BOLD),
    ));

    if let Some(detail) = distro.detail.as_deref() {
        let style = if distro.disabled {
            theme.feedback.warning
        } else {
            theme.text.subdued
        };
        lines.extend(wrapped_lines(detail, width, style));
    }

    // Inline secondary setup options when toggled on a ReadyToSetup distro.
    if flow.options().expanded && distro.actions.contains(&WslDistroAction::ToggleOptions) {
        let opts = flow.options();
        lines.push(Line::default());
        let remote_focused = opts.focused == WslSetupOptionField::RemoteName;
        let remote_val = if opts.remote_name.is_empty() {
            format!("{} (default)", distro.name)
        } else {
            opts.remote_name.clone()
        };
        let remote_row = lines.len();
        lines.push(Line::styled(
            format!(
                "{}Remote name: {remote_val}",
                if remote_focused { "› " } else { "  " }
            ),
            if remote_focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ));
        record_body_row(
            state,
            area,
            remote_row,
            WslPointerTarget::OptionField(WslSetupOptionField::RemoteName),
        );

        let pb_focused = opts.focused == WslSetupOptionField::PairBack;
        let tick = if opts.pair_back { "[x]" } else { "[ ]" };
        let pb_row = lines.len();
        lines.push(Line::styled(
            format!(
                "{}{tick} Pair back to Windows",
                if pb_focused { "› " } else { "  " }
            ),
            if pb_focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ));
        record_body_row(
            state,
            area,
            pb_row,
            WslPointerTarget::OptionField(WslSetupOptionField::PairBack),
        );

        if opts.pair_back {
            let win_focused = opts.focused == WslSetupOptionField::WindowsRemoteName;
            let win_val = if opts.windows_remote_name.is_empty() {
                format!("{DEFAULT_WINDOWS_REMOTE_NAME} (default)")
            } else {
                opts.windows_remote_name.clone()
            };
            let win_row = lines.len();
            lines.push(Line::styled(
                format!(
                    "{}Windows remote name: {win_val}",
                    if win_focused { "› " } else { "  " }
                ),
                if win_focused {
                    theme.selection.focused
                } else {
                    theme.text.primary
                },
            ));
            record_body_row(
                state,
                area,
                win_row,
                WslPointerTarget::OptionField(WslSetupOptionField::WindowsRemoteName),
            );
        }
    }

    if !distro.actions.is_empty() {
        lines.push(Line::default());
        let action_row = lines.len();
        let focused = state.wsl.focused_action(&distro.name, &distro.actions);
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut col = area.x;
        for (index, &action) in distro.actions.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("  "));
                col = col.saturating_add(2);
            }
            let label = format!("[{}]", action.label());
            let label_width = u16::try_from(label.width()).unwrap_or(0);
            let style = if index == focused && !flow.options().expanded {
                theme.selection.focused.add_modifier(Modifier::BOLD)
            } else if index == 0 {
                theme.text.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            };
            if let Some(y) = area
                .y
                .checked_add(u16::try_from(action_row).unwrap_or(u16::MAX))
                && y < area.bottom()
            {
                state.wsl.targets.record(
                    Rect::new(col, y, label_width.min(area.right().saturating_sub(col)), 1),
                    WslPointerTarget::Action(action),
                );
            }
            spans.push(Span::styled(label, style));
            col = col.saturating_add(label_width);
        }
        lines.push(Line::from(spans));
    }
}

fn render_identity_consent(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    view: &WslIdentityConsentView,
    theme: &Theme,
) {
    let width = area.width;
    let mut lines = vec![Line::styled(
        truncate_to_width(&view.heading, usize::from(width)),
        theme.text.primary.add_modifier(Modifier::BOLD),
    )];
    lines.extend(wrapped_lines(&view.scope_note, width, theme.text.subdued));
    lines.push(Line::default());
    lines.extend(wrapped_lines(&view.cause, width, theme.text.primary));
    if let Some(remediation) = view.remediation.as_deref() {
        lines.push(Line::default());
        lines.extend(wrapped_lines(remediation, width, theme.text.primary));
    }
    lines.push(Line::default());
    lines.extend(wrapped_lines(view.risk, width, theme.feedback.warning));
    lines.push(Line::default());

    if view.submitting {
        let spinner = spinner::frame(state.spinner_frame);
        lines.push(Line::styled(
            format!("{spinner} Applying decision…"),
            theme.text.subdued,
        ));
    } else {
        let button_row = lines.len();
        let cancel_label = format!("[{}]", view.cancel_label);
        let allow_label = format!("[{}]", view.allow_label);
        let cancel_style = if !view.focus_allow {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };
        let allow_style = if view.focus_allow {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };
        if let Some(y) = area
            .y
            .checked_add(u16::try_from(button_row).unwrap_or(u16::MAX))
            && y < area.bottom()
        {
            let cancel_w = u16::try_from(cancel_label.width()).unwrap_or(0);
            let allow_w = u16::try_from(allow_label.width()).unwrap_or(0);
            state.wsl.targets.record(
                Rect::new(area.x, y, cancel_w, 1),
                WslPointerTarget::ConsentCancel,
            );
            state.wsl.targets.record(
                Rect::new(area.x.saturating_add(cancel_w + 2), y, allow_w, 1),
                WslPointerTarget::ConsentAllow,
            );
        }
        lines.push(Line::from(vec![
            Span::styled(cancel_label, cancel_style),
            Span::raw("  "),
            Span::styled(allow_label, allow_style),
        ]));
    }

    append_notice(&mut lines, state, width, theme);
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_confirmation(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    view: &WslConfirmationView,
    theme: &Theme,
) {
    let width = area.width;
    let mut lines = vec![Line::styled(
        truncate_to_width(&view.heading, usize::from(width)),
        theme.text.primary.add_modifier(Modifier::BOLD),
    )];
    lines.push(Line::default());
    lines.extend(wrapped_lines(&view.body, width, theme.text.primary));
    lines.push(Line::default());

    let button_row = lines.len();
    let cancel_label = format!("[{}]", view.cancel_label);
    let confirm_label = format!("[{}]", view.confirm_label);
    let cancel_style = if !view.focus_confirm {
        theme.selection.focused.add_modifier(Modifier::BOLD)
    } else {
        theme.text.primary
    };
    let confirm_style = if view.focus_confirm {
        theme.selection.focused.add_modifier(Modifier::BOLD)
    } else {
        theme.text.primary
    };
    if let Some(y) = area
        .y
        .checked_add(u16::try_from(button_row).unwrap_or(u16::MAX))
        && y < area.bottom()
    {
        let cancel_w = u16::try_from(cancel_label.width()).unwrap_or(0);
        let confirm_w = u16::try_from(confirm_label.width()).unwrap_or(0);
        state.wsl.targets.record(
            Rect::new(area.x, y, cancel_w, 1),
            WslPointerTarget::ConfirmationCancel,
        );
        state.wsl.targets.record(
            Rect::new(area.x.saturating_add(cancel_w + 2), y, confirm_w, 1),
            WslPointerTarget::ConfirmationConfirm,
        );
    }
    lines.push(Line::from(vec![
        Span::styled(cancel_label, cancel_style),
        Span::raw("  "),
        Span::styled(confirm_label, confirm_style),
    ]));

    append_notice(&mut lines, state, width, theme);
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_handoff(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    view: &WslHandoffReading,
    theme: &Theme,
) {
    let width = area.width;
    let heading_style = if view.ready {
        theme.feedback.success.add_modifier(Modifier::BOLD)
    } else {
        theme.text.primary.add_modifier(Modifier::BOLD)
    };
    let mut lines = vec![Line::styled(
        truncate_to_width(&view.heading, usize::from(width)),
        heading_style,
    )];
    lines.push(Line::default());
    lines.extend(wrapped_lines(&view.summary, width, theme.text.primary));

    if view.show_command {
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("Run in Windows terminal: ", theme.text.subdued),
            Span::styled(
                view.wsl_command.clone(),
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
        ]));
    }
    if let Some(path_hint) = view.path_hint.as_deref() {
        lines.push(Line::default());
        lines.extend(wrapped_lines(path_hint, width, theme.text.subdued));
    }
    if let Some(warning) = view.pair_back_warning.as_deref() {
        lines.push(Line::default());
        lines.extend(wrapped_lines(warning, width, theme.feedback.warning));
    }

    lines.push(Line::default());
    let button_row = lines.len();
    let focused = state.wsl.focused_handoff_action(view.actions.len());
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut col = area.x;
    for (index, &action) in view.actions.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
            col = col.saturating_add(2);
        }
        let label = match action {
            WslHandoffAction::SwitchOutlook => format!("[{}]", view.switch_outlook_label),
            WslHandoffAction::CopyCommand => "[Copy command]".to_owned(),
            WslHandoffAction::Done => "[Done]".to_owned(),
        };
        let label_w = u16::try_from(label.width()).unwrap_or(0);
        let style = if index == focused {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };
        if let Some(y) = area
            .y
            .checked_add(u16::try_from(button_row).unwrap_or(u16::MAX))
            && y < area.bottom()
        {
            state.wsl.targets.record(
                Rect::new(col, y, label_w.min(area.right().saturating_sub(col)), 1),
                WslPointerTarget::HandoffAction(action),
            );
        }
        spans.push(Span::styled(label, style));
        col = col.saturating_add(label_w);
    }
    lines.push(Line::from(spans));
    append_notice(&mut lines, state, width, theme);
    frame.render_widget(Paragraph::new(lines), area);
}

fn append_notice(lines: &mut Vec<Line<'static>>, state: &TuiState, width: u16, theme: &Theme) {
    let Some(notice) = state.model.wsl().notice() else {
        return;
    };
    lines.push(Line::default());
    let style = match notice.tone {
        WslNoticeTone::Info => theme.text.subdued,
        WslNoticeTone::Success => theme.feedback.success,
        WslNoticeTone::Warning => theme.feedback.warning,
        WslNoticeTone::Error => theme.feedback.error,
    };
    lines.extend(wrapped_lines(&notice.message, width, style));
}

fn record_body_row(state: &TuiState, area: Rect, row_offset: usize, target: WslPointerTarget) {
    if let Ok(offset) = u16::try_from(row_offset)
        && let Some(y) = area.y.checked_add(offset)
        && y < area.bottom()
    {
        state.wsl.targets.record_row(area, y, target);
    }
}

fn status_style(tone: Option<StatusRole>, theme: &Theme) -> Style {
    match tone {
        Some(StatusRole::Success) => theme.feedback.success,
        Some(StatusRole::Warning) => theme.feedback.warning,
        Some(StatusRole::Error) => theme.feedback.error,
        Some(StatusRole::Info) => theme.feedback.info,
        None => theme.text.primary,
    }
}
