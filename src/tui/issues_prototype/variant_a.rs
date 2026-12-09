//! Variant A — 3-Column Sidebar Mode (Desktop #1060 parity in Shaman's `SideColumn` chrome).
//!
//! - Left Sidebar transforms into the compact Issue Inbox (`← Sessions` top-left, `+` & `r`
//!   right, inline search, compact View/Origin/Filters row, scannable rows, `Load more`, and
//!   Shaman's Sidebar footer strip with `◉ Issues` highlighted).
//! - Main pane is the full-width distraction-free Issue Reader.
//! - Right Aside is the Live Issue Inspector (`Start a session`, `Link to session…`, State,
//!   Labels, Assignees, Linked PRs, Linked Sessions, Scope).
//! - Narrow fallback matches `side_column.rs`: Aside drops first (< 118 cols, promoting
//!   `Start a session` + compact metadata into Main), then Sidebar collapses (< 88 cols) into
//!   single-pane Inbox ↔ Reader drill-in with `← Sessions` promoted to Main's header.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::theme::Theme;

use super::{
    shared::{
        border_style, render_degraded_banner, render_issue_inspector, render_issue_reader,
        render_not_configured, state_glyph, state_style, truncate,
    },
    state::{ClickAction, DegradedScenario, FocusPane, ProtoState},
};

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    frame.render_widget(Block::default().style(theme.surface.base), area);

    let [body_area, footer_area] =
        Layout::vertical([Constraint::Min(8), Constraint::Length(1)]).areas(area);

    let narrow_single_pane = body_area.width < 88;
    let show_sidebar = !narrow_single_pane && state.issues_sidebar_open;
    let show_aside = !narrow_single_pane && state.issues_aside_open && body_area.width >= 118;

    if narrow_single_pane {
        if state.narrow_in_detail {
            render_main_pane(frame, state, body_area, theme, true, true);
        } else {
            render_inbox_sidebar(frame, state, body_area, theme, false);
        }
    } else {
        match (show_sidebar, show_aside) {
            (true, true) => {
                let [s, m, a] = Layout::horizontal([
                    Constraint::Length(34),
                    Constraint::Min(50),
                    Constraint::Length(30),
                ])
                .areas(body_area);
                render_inbox_sidebar(frame, state, s, theme, true);
                render_main_pane(frame, state, m, theme, false, false);
                render_aside_inspector(frame, state, a, theme);
            }
            (true, false) => {
                let [s, m] = Layout::horizontal([Constraint::Length(34), Constraint::Min(50)])
                    .areas(body_area);
                render_inbox_sidebar(frame, state, s, theme, true);
                render_main_pane(frame, state, m, theme, false, true);
            }
            (false, true) => {
                let [m, a] = Layout::horizontal([Constraint::Min(50), Constraint::Length(30)])
                    .areas(body_area);
                render_main_pane(frame, state, m, theme, true, false);
                render_aside_inspector(frame, state, a, theme);
            }
            (false, false) => {
                render_main_pane(frame, state, body_area, theme, true, true);
            }
        }
    }

    let focus_hint = if narrow_single_pane {
        if state.narrow_in_detail {
            " Esc inbox · j/k scroll · S start session · K link · s/l/a/e/c mutate · Ctrl+X I sessions"
        } else {
            " Enter open issue · / search · v views · f filters · O origin · n new · Esc sessions"
        }
    } else {
        " Tab focus (Inbox/Reader/Inspector) · Ctrl+X B sidebar · Ctrl+X A aside · / search · v views · f filters · n new · S start · Esc sessions"
    };
    let leader_hint = if state.leader_pending {
        " Ctrl+X … i: sessions · b: toggle sidebar · a: toggle aside"
    } else {
        focus_hint
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate(leader_hint, usize::from(footer_area.width)),
            theme.text.subdued,
        ))
        .style(theme.surface.elevated),
        footer_area,
    );
}

fn render_inbox_sidebar(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    with_right_border: bool,
) {
    let focused = state.focus == FocusPane::Inbox;
    let mut block = Block::default().style(theme.surface.base);
    if with_right_border {
        block = block
            .borders(Borders::RIGHT)
            .border_style(border_style(focused, theme));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    state.record_hit(area, ClickAction::Focus(FocusPane::Inbox));

    let [head, search_row, ctrl_row, list_area, foot_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(inner);

    // Top-left `← Sessions` + right `r` refresh & `+` new issue (matching Desktop #1060)
    let left_btn = " ← Sessions";
    let right_btns = "[r] [+] ";
    let gap = usize::from(head.width)
        .saturating_sub(left_btn.len() + right_btns.len())
        .max(1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(left_btn, theme.accent.primary.add_modifier(Modifier::BOLD)),
            Span::raw(" ".repeat(gap)),
            Span::styled("[r] ", theme.text.subdued),
            Span::styled("[+] ", theme.accent.primary.add_modifier(Modifier::BOLD)),
        ])),
        head,
    );
    state.record_hit(
        Rect::new(head.x, head.y, 12.min(head.width), 1),
        ClickAction::BackToSessions,
    );
    if head.width >= 9 {
        state.record_hit(
            Rect::new(head.right().saturating_sub(8), head.y, 4, 1),
            ClickAction::RefreshIssues,
        );
        state.record_hit(
            Rect::new(head.right().saturating_sub(4), head.y, 4, 1),
            ClickAction::OpenCreateIssue,
        );
    }

    // Search row
    let search_line = if state.search_focused {
        Line::from(vec![
            Span::styled(" / ", theme.accent.primary.add_modifier(Modifier::BOLD)),
            Span::styled(format!("{}▏", state.search_query), theme.text.primary),
        ])
    } else if state.search_query.is_empty() {
        Line::styled(" / Search issues…", theme.text.subdued)
    } else {
        Line::from(vec![
            Span::styled(" / ", theme.accent.primary),
            Span::styled(state.search_query.clone(), theme.text.primary),
        ])
    };
    state.record_hit(search_row, ClickAction::FocusSearch);
    frame.render_widget(
        Paragraph::new(search_line).style(theme.surface.elevated),
        search_row,
    );

    // Compact View / Origin / Filters control row (mirrors Desktop Sidebar inbox head)
    let view_lbl = state.active_view_label();
    let origin_lbl = state.origin_filter.label();
    let fcount = state.active_filter_count();
    let filter_lbl = if fcount > 0 {
        format!("Filters({fcount})")
    } else {
        "Filters".to_owned()
    };
    let ctrl_lines = vec![
        Line::from(vec![
            Span::styled(" ", theme.text.subdued),
            Span::styled(format!("{view_lbl} ▾"), theme.accent.primary),
            Span::styled(" · ", theme.text.subdued),
            Span::styled(origin_lbl, theme.text.primary),
            Span::styled(" · ", theme.text.subdued),
            Span::styled(
                filter_lbl,
                if fcount > 0 {
                    theme.feedback.warning
                } else {
                    theme.text.subdued
                },
            ),
        ]),
        Line::styled(
            " ".to_owned() + &"─".repeat(usize::from(ctrl_row.width.saturating_sub(2))),
            theme.border.subdued,
        ),
    ];
    state.record_hit(
        Rect::new(ctrl_row.x, ctrl_row.y, (ctrl_row.width / 3).max(10), 1),
        ClickAction::OpenSavedViewsOverlay,
    );
    state.record_hit(
        Rect::new(
            ctrl_row.x + ctrl_row.width / 3,
            ctrl_row.y,
            (ctrl_row.width / 3).max(8),
            1,
        ),
        ClickAction::CycleOrigin,
    );
    state.record_hit(
        Rect::new(
            ctrl_row.x + (ctrl_row.width * 2) / 3,
            ctrl_row.y,
            ctrl_row.width.saturating_sub((ctrl_row.width * 2) / 3),
            1,
        ),
        ClickAction::OpenFilterOverlay,
    );
    frame.render_widget(Paragraph::new(ctrl_lines), ctrl_row);

    // Compact scannable rows + Load more
    let issues: Vec<_> = state.filtered_issues().into_iter().cloned().collect();
    let selected_id = state.selected_issue_id.clone();
    let mut y = list_area.y;
    if issues.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(" No matching issues", theme.text.subdued)),
            list_area,
        );
    } else {
        for iss in &issues {
            if y + 1 >= list_area.bottom() {
                break;
            }
            let is_sel = iss.id == selected_id;
            let row_bg = if is_sel {
                theme.surface.elevated
            } else {
                theme.surface.base
            };
            let title_style = if is_sel {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            };

            let mut top_spans = vec![
                Span::styled(
                    format!(" {} ", state_glyph(iss.state_category)),
                    state_style(iss.state_category, theme),
                ),
                Span::styled(format!("{} ", iss.display_key), title_style),
                Span::styled(truncate(&iss.workspace_name, 10), theme.text.subdued),
            ];
            if iss.origin != "This machine" {
                top_spans.push(Span::styled(
                    format!(" [{}]", iss.origin),
                    theme.accent.primary,
                ));
            }
            if !iss.writable {
                top_spans.push(Span::styled(" 🔒", theme.feedback.warning));
            }
            top_spans.push(Span::styled(
                format!(" · {}", iss.updated_label),
                theme.text.subdued,
            ));

            let row_rect = Rect::new(list_area.x, y, list_area.width, 2);
            state.record_hit(row_rect, ClickAction::SelectIssue(iss.id.clone()));

            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(top_spans),
                    Line::styled(
                        format!(
                            "   {}",
                            truncate(&iss.title, usize::from(list_area.width.saturating_sub(4)))
                        ),
                        title_style,
                    ),
                ])
                .style(row_bg),
                row_rect,
            );
            y = y.saturating_add(2);
        }
        if !state.loaded_extra_page && y < list_area.bottom() {
            let more_rect = Rect::new(list_area.x, y, list_area.width, 1);
            state.record_hit(more_rect, ClickAction::LoadMoreIssues);
            frame.render_widget(
                Paragraph::new(Line::styled(
                    "   ▸ [L] Load more issues…",
                    theme.accent.primary,
                )),
                more_rect,
            );
        }
    }

    // Real Sidebar footer strip pinned at bottom (highlighted `◉ Issues` toggles straight back!)
    let foot = Line::from(vec![
        Span::styled(" ⚙ Settings ", theme.text.subdued),
        Span::styled("◫ Metrics ", theme.text.subdued),
        Span::styled(
            "◉ Issues",
            Style::default()
                .fg(theme.ansi.bright.cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        ),
    ]);
    state.record_hit(foot_row, ClickAction::BackToSessions);
    frame.render_widget(Paragraph::new(foot), foot_row);
}

fn render_main_pane(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    show_back_crumb: bool,
    aside_collapsed: bool,
) {
    let focused = state.focus == FocusPane::Reader;
    let inner = Rect::new(
        area.x.saturating_add(1),
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    state.record_hit(area, ClickAction::Focus(FocusPane::Reader));

    if state.scenario == DegradedScenario::NotConfigured {
        render_not_configured(frame, inner, theme);
        return;
    }

    let has_banner = matches!(
        state.scenario,
        DegradedScenario::RateLimitedSwr | DegradedScenario::UnauthRemote
    );
    let top_bar_h = if show_back_crumb { 1 } else { 0 };
    let banner_h = if has_banner { 1 } else { 0 };

    let [crumb_rect, banner_rect, reader_rect] = Layout::vertical([
        Constraint::Length(top_bar_h),
        Constraint::Length(banner_h),
        Constraint::Min(4),
    ])
    .areas(inner);

    if show_back_crumb {
        let back_txt = if area.width < 88 {
            "← Inbox (Esc)"
        } else {
            "← Sessions (Esc)"
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(back_txt, theme.accent.primary.add_modifier(Modifier::BOLD)),
                Span::styled(
                    "   [n] New issue   [v] Views   [f] Filters",
                    theme.text.subdued,
                ),
            ])),
            crumb_rect,
        );
        state.record_hit(
            Rect::new(crumb_rect.x, crumb_rect.y, 16.min(crumb_rect.width), 1),
            if area.width < 88 {
                ClickAction::ToggleWorkbenchDrill(false)
            } else {
                ClickAction::BackToSessions
            },
        );
    }

    if has_banner {
        render_degraded_banner(frame, state, banner_rect, theme);
    }

    render_issue_reader(
        frame,
        state,
        reader_rect,
        theme,
        focused,
        aside_collapsed,
        true,
    );
}

fn render_aside_inspector(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let focused = state.focus == FocusPane::Inspector;
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(border_style(focused, theme))
        .style(theme.surface.base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    state.record_hit(area, ClickAction::Focus(FocusPane::Inspector));

    let pad = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    render_issue_inspector(frame, state, pad, theme);
}
