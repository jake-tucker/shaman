//! Variant B — Full-Frame Workbench (Shaman `/metrics` + `gh dash` ergonomics).
//!
//! - Replaces the full frame so 100% of terminal columns go to issue triage even at 80–110 cols.
//! - Top header bar (`← Sessions (Esc)` · `Origin` · `r refresh` · `n new`) + Saved Views tab strip
//!   (`[All open] [Assigned to me] [Created by me] │ [My triage] [Studio GHES] [+ Save]`) cyclable
//!   with `[` / `]`.
//! - Inline filter bar (`/` live search + clickable/keyed State / Involvement / Sort / Filters
//!   chips + optional `W` wide-split toggle on terminals ≥ 120 cols).
//! - Full-width multi-column Inbox table; `Enter` drills into Full-Screen Issue Reader + slim
//!   Metadata Rail (`i` toggle, auto-collapses to top summary strip below 96 cols).

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

use super::{
    shared::{
        render_degraded_banner, render_issue_inspector, render_issue_reader, render_not_configured,
        state_glyph, state_style, truncate,
    },
    state::{ActiveView, BuiltInPreset, ClickAction, DegradedScenario, FocusPane, ProtoState},
};

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    frame.render_widget(Block::default().style(theme.surface.base), area);

    let has_banner = matches!(
        state.scenario,
        DegradedScenario::RateLimitedSwr | DegradedScenario::UnauthRemote
    );

    let [
        head_area,
        tab_area,
        filter_area,
        banner_area,
        content_area,
        action_bar,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(if has_banner { 1 } else { 0 }),
        Constraint::Min(6),
        Constraint::Length(1),
    ])
    .areas(area);

    render_header(frame, state, head_area, theme);
    render_saved_view_tabs(frame, state, tab_area, theme);
    render_inline_filter_bar(frame, state, filter_area, theme);

    if has_banner {
        render_degraded_banner(frame, state, banner_area, theme);
    }

    if state.scenario == DegradedScenario::NotConfigured {
        render_not_configured(frame, content_area, theme);
    } else if state.workbench_wide_split && content_area.width >= 120 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(46), Constraint::Percentage(54)])
                .areas(content_area);
        render_inbox_table(frame, state, left, theme, true);
        let reader_block = Block::default()
            .borders(Borders::LEFT)
            .border_style(theme.border.subdued);
        let reader_inner = reader_block.inner(right);
        frame.render_widget(reader_block, right);
        render_issue_reader(
            frame,
            state,
            Rect::new(
                reader_inner.x.saturating_add(1),
                reader_inner.y,
                reader_inner.width.saturating_sub(2),
                reader_inner.height,
            ),
            theme,
            state.focus == FocusPane::Reader,
            true,
            true,
        );
    } else if state.workbench_in_detail {
        render_detail_screen(frame, state, content_area, theme);
    } else {
        render_inbox_table(frame, state, content_area, theme, false);
    }

    let bottom_help = if state.workbench_in_detail && !state.workbench_wide_split {
        " Esc inbox · j/k scroll · S start session · K link · s state · l labels · a assignees · e edit · c comment · m react · t timeline · i rail · o GitHub"
    } else {
        " Enter open issue · j/k move · / search · [/] views · O origin · f filters · W wide split · n new · L load more · r refresh · Esc sessions"
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate(bottom_help, usize::from(action_bar.width)),
            theme.text.subdued,
        ))
        .style(theme.surface.elevated),
        action_bar,
    );
}

fn render_header(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    let left_crumb = if state.workbench_in_detail && !state.workbench_wide_split {
        " ← Inbox (Esc) "
    } else {
        " ← Sessions (Esc) "
    };
    let origin_pill = format!(" Origin: {} [O] ", state.origin_filter.label());
    let right_controls = "[r] refresh  [n] new issue ";

    let used = left_crumb.width() + 10 + origin_pill.width() + right_controls.width();
    let gap = usize::from(area.width).saturating_sub(used).max(1);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                left_crumb,
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  Issues  ",
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                origin_pill.clone(),
                theme.surface.elevated.fg(theme.ansi.bright.cyan),
            ),
            Span::raw(" ".repeat(gap)),
            Span::styled("[r] refresh  ", theme.text.subdued),
            Span::styled(
                "[n] new issue ",
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(theme.surface.elevated),
        area,
    );

    state.record_hit(
        Rect::new(area.x, area.y, left_crumb.width() as u16, 1),
        if state.workbench_in_detail && !state.workbench_wide_split {
            ClickAction::ToggleWorkbenchDrill(false)
        } else {
            ClickAction::BackToSessions
        },
    );
    let origin_x = area.x + left_crumb.width() as u16 + 10;
    state.record_hit(
        Rect::new(origin_x, area.y, origin_pill.width() as u16, 1),
        ClickAction::CycleOrigin,
    );
    if area.width >= 26 {
        state.record_hit(
            Rect::new(area.right().saturating_sub(26), area.y, 12, 1),
            ClickAction::RefreshIssues,
        );
        state.record_hit(
            Rect::new(area.right().saturating_sub(14), area.y, 14, 1),
            ClickAction::OpenCreateIssue,
        );
    }
}

fn render_saved_view_tabs(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut x = area.x + 1;

    for preset in BuiltInPreset::ALL {
        let active = state.active_view == ActiveView::BuiltIn(preset);
        let label = format!(" {} ", preset.label());
        let w = label.width() as u16;
        if x < area.right() {
            state.record_hit(
                Rect::new(x, area.y, w.min(area.right().saturating_sub(x)), 1),
                ClickAction::ApplyBuiltIn(preset),
            );
            spans.push(Span::styled(
                label,
                if active {
                    Style::default()
                        .bg(theme.ansi.normal.blue)
                        .fg(ratatui::style::Color::Black)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme.text.subdued
                },
            ));
            spans.push(Span::raw(" "));
            x = x.saturating_add(w + 1);
        }
    }

    spans.push(Span::styled("│ ", theme.border.subdued));
    x = x.saturating_add(2);

    let saved: Vec<_> = state
        .saved_views
        .iter()
        .map(|v| (v.id.clone(), v.name.clone()))
        .collect();
    for (id, name) in saved {
        let active = state.active_view == ActiveView::Saved(id.clone());
        let label = format!(" ★ {name} ");
        let w = label.width() as u16;
        if x < area.right() {
            state.record_hit(
                Rect::new(x, area.y, w.min(area.right().saturating_sub(x)), 1),
                ClickAction::ApplySavedView(id),
            );
            spans.push(Span::styled(
                label,
                if active {
                    Style::default()
                        .bg(theme.ansi.normal.blue)
                        .fg(ratatui::style::Color::Black)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme.text.primary
                },
            ));
            spans.push(Span::raw(" "));
            x = x.saturating_add(w + 1);
        }
    }

    let manage_lbl = " [+ Save / Manage (v)] ";
    if x < area.right() {
        let w = manage_lbl.width() as u16;
        state.record_hit(
            Rect::new(x, area.y, w.min(area.right().saturating_sub(x)), 1),
            ClickAction::OpenSavedViewsOverlay,
        );
        spans.push(Span::styled(manage_lbl, theme.accent.primary));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_inline_filter_bar(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let search_txt = if state.search_focused {
        format!(" / {}▏ ", state.search_query)
    } else if state.search_query.is_empty() {
        " / Search issues… ".to_owned()
    } else {
        format!(" / {} ", state.search_query)
    };
    let state_chip = format!(" State:{} ", state.state_filter.label());
    let inv_chip = format!(" Who:{} ", state.involvement_filter.label());
    let sort_chip = format!(" Sort:{} ", state.sort_order.label());
    let fcount = state.active_filter_count();
    let more_chip = if fcount > 0 {
        format!(" Filters({fcount}) [f] ")
    } else {
        " Filters [f] ".to_owned()
    };
    let search_focused = state.search_focused;
    let wide_split = state.workbench_wide_split;
    let split_chip = if wide_split {
        " [W] Split:ON "
    } else {
        " [W] Split "
    };

    let mut x = area.x;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut push = |txt: String, st: Style, act: ClickAction| {
        let w = txt.width() as u16;
        if x < area.right() {
            state.record_hit(
                Rect::new(x, area.y, w.min(area.right().saturating_sub(x)), 1),
                act,
            );
            spans.push(Span::styled(txt, st));
            spans.push(Span::raw(" "));
            x = x.saturating_add(w + 1);
        }
    };

    push(
        search_txt,
        if search_focused {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        },
        ClickAction::FocusSearch,
    );
    push(state_chip, theme.text.subdued, ClickAction::CycleState);
    push(inv_chip, theme.text.subdued, ClickAction::CycleInvolvement);
    push(sort_chip, theme.text.subdued, ClickAction::ToggleSort);
    push(
        more_chip,
        if fcount > 0 {
            theme.feedback.warning
        } else {
            theme.accent.primary
        },
        ClickAction::OpenFilterOverlay,
    );
    if area.width >= 110 {
        push(
            split_chip.to_owned(),
            if wide_split {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.subdued
            },
            ClickAction::ToggleWorkbenchWideSplit,
        );
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.surface.elevated),
        area,
    );
}

fn render_inbox_table(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    compact_split: bool,
) {
    let issues: Vec<_> = state.filtered_issues().into_iter().cloned().collect();
    let selected_id = state.selected_issue_id.clone();

    let [hdr_row, rows_area] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(3)]).areas(area);

    let wide = area.width >= 96 && !compact_split;
    let hdr_text = if wide {
        format!(
            "  {:<3} {:<6} {:<20} {:<42} {:<16} {:<6} {}",
            "ST", "KEY", "SCOPE / ORIGIN", "TITLE", "LABELS", "PRS", "UPDATED"
        )
    } else {
        format!("  {:<3} {:<6} {:<14} {}", "ST", "KEY", "WORKSPACE", "TITLE")
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(
                truncate(&hdr_text, usize::from(hdr_row.width)),
                theme.text.subdued.add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                " ".to_owned() + &"─".repeat(usize::from(hdr_row.width.saturating_sub(2))),
                theme.border.subdued,
            ),
        ]),
        hdr_row,
    );

    if issues.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "  No issues match the current view/filters. Press f to edit filters or [ / ] to switch views.",
                theme.text.subdued,
            )),
            rows_area,
        );
        return;
    }

    let mut y = rows_area.y;
    for iss in &issues {
        if y >= rows_area.bottom() {
            break;
        }
        let is_sel = iss.id == selected_id;
        let bg = if is_sel {
            theme.surface.elevated
        } else {
            theme.surface.base
        };
        let row_style = if is_sel {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };

        let marker = if is_sel { "▸" } else { " " };
        let scope_col = if iss.origin != "This machine" {
            format!("{} [{}]", iss.workspace_name, iss.origin)
        } else if !iss.writable {
            format!("{} 🔒", iss.workspace_name)
        } else {
            iss.workspace_name.clone()
        };

        let line = if wide {
            let lbls = iss.labels.join(",");
            let prs = if iss.linked_prs.is_empty() {
                "—".to_owned()
            } else {
                format!("#{}", iss.linked_prs[0].number)
            };
            Line::from(vec![
                Span::styled(format!("{marker} "), row_style),
                Span::styled(
                    format!("{:<3} ", state_glyph(iss.state_category)),
                    state_style(iss.state_category, theme),
                ),
                Span::styled(format!("{:<6} ", iss.display_key), row_style),
                Span::styled(
                    format!("{:<20} ", truncate(&scope_col, 20)),
                    theme.text.subdued,
                ),
                Span::styled(format!("{:<42} ", truncate(&iss.title, 42)), row_style),
                Span::styled(format!("{:<16} ", truncate(&lbls, 16)), theme.text.subdued),
                Span::styled(format!("{:<6} ", prs), theme.accent.primary),
                Span::styled(iss.updated_label.clone(), theme.text.subdued),
            ])
        } else {
            let title_w = usize::from(rows_area.width.saturating_sub(28));
            Line::from(vec![
                Span::styled(format!("{marker} "), row_style),
                Span::styled(
                    format!("{:<3} ", state_glyph(iss.state_category)),
                    state_style(iss.state_category, theme),
                ),
                Span::styled(format!("{:<6} ", iss.display_key), row_style),
                Span::styled(
                    format!("{:<14} ", truncate(&scope_col, 14)),
                    theme.text.subdued,
                ),
                Span::styled(truncate(&iss.title, title_w), row_style),
            ])
        };

        let rect = Rect::new(rows_area.x, y, rows_area.width, 1);
        state.record_hit(rect, ClickAction::SelectIssue(iss.id.clone()));
        frame.render_widget(Paragraph::new(line).style(bg), rect);
        y = y.saturating_add(1);
    }

    if !state.loaded_extra_page && y + 1 < rows_area.bottom() {
        let more_rect = Rect::new(rows_area.x, y + 1, rows_area.width, 1);
        state.record_hit(more_rect, ClickAction::LoadMoreIssues);
        frame.render_widget(
            Paragraph::new(Line::styled(
                "  ▸ [L] Load more issues (cursor page 2)…",
                theme.accent.primary,
            )),
            more_rect,
        );
    }
}

fn render_detail_screen(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    let show_rail = state.workbench_show_meta_rail && area.width >= 96;
    if show_rail {
        let [reader_area, rail_area] =
            Layout::horizontal([Constraint::Min(54), Constraint::Length(30)]).areas(area);

        render_issue_reader(
            frame,
            state,
            Rect::new(
                reader_area.x.saturating_add(2),
                reader_area.y.saturating_add(1),
                reader_area.width.saturating_sub(3),
                reader_area.height.saturating_sub(1),
            ),
            theme,
            true,
            false,
            true,
        );

        let rail_block = Block::default()
            .borders(Borders::LEFT)
            .border_style(theme.border.subdued);
        let rail_inner = rail_block.inner(rail_area);
        frame.render_widget(rail_block, rail_area);
        render_issue_inspector(
            frame,
            state,
            Rect::new(
                rail_inner.x.saturating_add(1),
                rail_inner.y.saturating_add(1),
                rail_inner.width.saturating_sub(2),
                rail_inner.height.saturating_sub(1),
            ),
            theme,
        );
    } else {
        render_issue_reader(
            frame,
            state,
            Rect::new(
                area.x.saturating_add(2),
                area.y.saturating_add(1),
                area.width.saturating_sub(4),
                area.height.saturating_sub(1),
            ),
            theme,
            true,
            true,
            true,
        );
    }
}
