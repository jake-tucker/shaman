use super::*;
use crate::tui::list_window::WindowEntry;
use shaman_client_model::palette::PaletteRow;

pub(super) fn render(frame: &mut Frame<'_>, state: &TuiState, theme: &Theme) {
    if let Some(session) = &state.confirm_delete {
        render_delete_confirmation(frame, state, theme, session);
        return;
    }
    let rows = state.palette_rows();
    let active = state.model.active_palette_command(&rows);
    let focus = rows
        .iter()
        .position(|row| matches!(row, PaletteRow::Command(cmd) if Some(cmd.id)==active));
    let screen = frame.area();
    // At the terminal's five-row minimum, use the top margin for the reason.
    let margin = u16::from(screen.height > MINIMUM_TERMINAL_HEIGHT);
    let width = screen.width.saturating_sub(2).min(76);
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + margin,
        width,
        (screen.height - margin).min(16),
    );
    state.palette.area.set(area);
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    let capacity = usize::from(inner.height.saturating_sub(2).max(1));
    let entries: Vec<_> = rows
        .iter()
        .map(|row| match row {
            PaletteRow::Header(_) => WindowEntry::passive(1),
            PaletteRow::Command(_) => WindowEntry::ROW,
        })
        .collect();
    let visible = state.palette.window.settle(&entries, capacity, focus);
    let query = state.model.command_palette().query();
    let at = state.palette.caret.within((), query);
    let mut start = at;
    let mut offset = 0;
    for (i, ch) in query[..at].char_indices().rev() {
        let next = offset + ch.width().unwrap_or(0);
        if next >= usize::from(inner.width) {
            break;
        }
        offset = next;
        start = i;
    }
    let caret = ratatui::layout::Position::new(inner.x + offset as u16, inner.y);
    frame.set_cursor_position(caret);
    state.caret.place(caret);
    let mut lines = vec![if query.is_empty() {
        Line::styled("Search commands", theme.text.subdued)
    } else {
        Line::styled(&query[start..], theme.text.primary)
    }];
    if rows.is_empty() {
        lines.push(Line::styled("No matching commands", theme.text.subdued));
    }
    let width = usize::from(inner.width);
    for index in visible {
        lines.push(match &rows[index] {
            PaletteRow::Header(group) => Line::styled(group.title(), theme.accent.primary),
            PaletteRow::Command(cmd) => {
                state
                    .palette
                    .targets
                    .record_row(inner, inner.y + lines.len() as u16, cmd.id);
                let selected = focus == Some(index);
                let marker = if selected { "› " } else { "  " };
                let style = if cmd.is_dimmed() {
                    theme.text.subdued
                } else if selected {
                    theme.selection.focused
                } else {
                    theme.text.primary
                };
                let hint = cmd.terminal_hint();
                let hint = if width >= hint.len() + 14 { hint } else { "" };
                let title = truncate_to_width(cmd.title, width.saturating_sub(3 + hint.len()));
                let gap = width.saturating_sub(2 + title.width() + hint.len());
                Line::styled(format!("{marker}{title}{}{hint}", " ".repeat(gap)), style)
            }
        });
    }
    if inner.height >= 3 {
        lines.resize(usize::from(inner.height) - 1, Line::default());
        let detail = focus
            .and_then(|index| match &rows[index] {
                PaletteRow::Command(cmd) => Some(cmd.reason().unwrap_or(&cmd.description)),
                _ => None,
            })
            .unwrap_or("Esc close");
        lines.push(Line::styled(
            truncate_to_width(detail, width),
            theme.text.subdued,
        ));
    }
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(" Command palette ", theme)),
        area,
    );
}

fn render_delete_confirmation(
    frame: &mut Frame<'_>,
    state: &TuiState,
    theme: &Theme,
    session: &crate::protocol::SessionReference,
) {
    let (title, _) = state.titled(session);
    let area = centered_rect(
        frame.area(),
        frame.area().width.saturating_sub(2).min(60),
        5,
    );
    state.palette.area.set(area);
    let width = usize::from(area.width.saturating_sub(2));
    let title = if title.is_empty() {
        "Current session"
    } else {
        &title
    };
    let prompt = if state.can_confirm_delete(session) {
        state.palette.targets.record_row(
            area.inner(ratatui::layout::Margin::new(1, 1)),
            area.y + 3,
            SemanticCommandId::SessionDelete,
        );
        "Enter delete"
    } else {
        "Cannot delete session"
    };
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(truncate_to_width(title, width), theme.text.primary),
            Line::styled("Esc cancel", theme.text.subdued),
            Line::styled(prompt, theme.text.primary),
        ])
        .block(titled_overlay_block(" Delete session? ", theme)),
        area,
    );
}
