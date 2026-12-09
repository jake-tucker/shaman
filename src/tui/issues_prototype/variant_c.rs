//! Variant C — Anchored SplitBox Overlay Sheet (Shaman `/settings` & `/update` style).
//!
//! - Keeps the active Session visibly framed (dimmed) behind a large centered SplitBox modal.
//! - Wide layout (≥ 100 cols): 2-pane SplitBox — Left compact Inbox (search + rows + Load more)
//!   and Right 3-tab Detail pane (`[1] Thread`, `[2] Details & links`, `[3] Timeline`), eliminating
//!   the need for a 3rd column.
//! - Narrow layout (< 100 cols): auto-collapses inside the sheet to single-pane Inbox ↔ Detail.
//! - Filter & Saved Views live in clean sub-modals (`f` and `v`), keeping the sheet chrome calm.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

use super::{
    shared::{
        border_style, centered_rect, render_degraded_banner, render_host_session,
        render_issue_inspector, render_issue_reader, render_not_configured, state_glyph,
        state_style, truncate,
    },
    state::{ClickAction, DegradedScenario, FocusPane, ProtoState, VariantCTab},
};

pub(super) fn render(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    // 1. Dimmed active Session backdrop so Issues feels like a quick Session-anchored excursion.
    render_host_session(frame, state, area, theme, true);

    // 2. Centered SplitBox modal sheet (~94% × 92%).
    let sheet_w = (area.width * 94 / 100).max(74.min(area.width));
    let sheet_h = (area.height * 92 / 100).max(16.min(area.height));
    let sheet = centered_rect(area, sheet_w, sheet_h);
    frame.render_widget(Clear, sheet);

    let fcount = state.active_filter_count();
    let title = format!(
        " ◉ Issues · {} · {} · Filters({}) ",
        state.active_view_label(),
        state.origin_filter.label(),
        fcount
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            truncate(&title, usize::from(sheet.width.saturating_sub(14))),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Line::styled(
            " [1/2/3] tab · [v] views · [f] filters · [O] origin · [n] new · [S] start session · [Esc ✕] ",
            theme.text.subdued,
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(sheet);
    frame.render_widget(block, sheet);

    let has_banner = matches!(
        state.scenario,
        DegradedScenario::RateLimitedSwr | DegradedScenario::UnauthRemote
    );
    let [top_bar, banner_area, body_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(if has_banner { 1 } else { 0 }),
        Constraint::Min(6),
    ])
    .areas(inner);

    render_sheet_toolbar(frame, state, top_bar, theme);
    if has_banner {
        render_degraded_banner(frame, state, banner_area, theme);
    }

    if state.scenario == DegradedScenario::NotConfigured {
        render_not_configured(frame, body_area, theme);
        return;
    }

    let narrow = body_area.width < 92;
    if narrow {
        if state.narrow_in_detail {
            render_tabbed_detail(frame, state, body_area, theme, true);
        } else {
            render_sheet_inbox(frame, state, body_area, theme, false);
        }
    } else {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(37), Constraint::Percentage(63)])
                .areas(body_area);
        render_sheet_inbox(frame, state, left, theme, true);
        render_tabbed_detail(frame, state, right, theme, false);
    }
}

fn render_sheet_toolbar(frame: &mut Frame<'_>, state: &mut ProtoState, area: Rect, theme: &Theme) {
    let search_txt = if state.search_focused {
        format!(" / {}▏ ", state.search_query)
    } else if state.search_query.is_empty() {
        " / Search… ".to_owned()
    } else {
        format!(" / {} ", state.search_query)
    };
    let views_btn = format!(" [v] {} ▾ ", state.active_view_label());
    let origin_btn = format!(" [O] {} ", state.origin_filter.label());
    let fcount = state.active_filter_count();
    let filter_btn = if fcount > 0 {
        format!(" [f] Filters({fcount}) ")
    } else {
        " [f] Filters ".to_owned()
    };
    let new_btn = " [n] + New ";
    let close_btn = " [Esc ✕] ";

    let search_focused = state.search_focused;
    let mut x = area.x;
    let mut spans = Vec::new();
    let mut push = |txt: String, st: Style, act: ClickAction| {
        let w = txt.width() as u16;
        if x < area.right() {
            state.record_hit(
                Rect::new(x, area.y, w.min(area.right().saturating_sub(x)), 1),
                act,
            );
            spans.push(Span::styled(txt, st));
            x = x.saturating_add(w);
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
    push(
        views_btn,
        theme.accent.primary,
        ClickAction::OpenSavedViewsOverlay,
    );
    push(origin_btn, theme.text.subdued, ClickAction::CycleOrigin);
    push(
        filter_btn,
        if fcount > 0 {
            theme.feedback.warning
        } else {
            theme.text.subdued
        },
        ClickAction::OpenFilterOverlay,
    );
    push(
        new_btn.to_owned(),
        theme.accent.primary.add_modifier(Modifier::BOLD),
        ClickAction::OpenCreateIssue,
    );
    push(
        close_btn.to_owned(),
        theme.text.subdued,
        ClickAction::BackToSessions,
    );

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(theme.surface.elevated),
        area,
    );
}

fn render_sheet_inbox(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    with_right_border: bool,
) {
    let focused = state.focus == FocusPane::Inbox;
    let mut block = Block::default().style(theme.surface.overlay);
    if with_right_border {
        block = block
            .borders(Borders::RIGHT)
            .border_style(border_style(focused, theme));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    state.record_hit(area, ClickAction::Focus(FocusPane::Inbox));

    let issues: Vec<_> = state.filtered_issues().into_iter().cloned().collect();
    let selected_id = state.selected_issue_id.clone();

    if issues.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " No matching issues (press f or v).",
                theme.text.subdued,
            )),
            inner,
        );
        return;
    }

    let mut y = inner.y;
    for iss in &issues {
        if y + 1 >= inner.bottom() {
            break;
        }
        let is_sel = iss.id == selected_id;
        let bg = if is_sel {
            theme.surface.elevated
        } else {
            theme.surface.overlay
        };
        let st = if is_sel {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };

        let mut head_spans = vec![
            Span::styled(
                format!(" {} ", state_glyph(iss.state_category)),
                state_style(iss.state_category, theme),
            ),
            Span::styled(format!("{} ", iss.display_key), st),
            Span::styled(truncate(&iss.workspace_name, 12), theme.text.subdued),
        ];
        if iss.origin != "This machine" {
            head_spans.push(Span::styled(
                format!(" [{}]", iss.origin),
                theme.accent.primary,
            ));
        }
        if !iss.writable {
            head_spans.push(Span::styled(" 🔒", theme.feedback.warning));
        }
        head_spans.push(Span::styled(
            format!(" · {}", iss.updated_label),
            theme.text.subdued,
        ));

        let rect = Rect::new(inner.x, y, inner.width, 2);
        state.record_hit(rect, ClickAction::SelectIssue(iss.id.clone()));
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(head_spans),
                Line::styled(
                    format!(
                        "   {}",
                        truncate(&iss.title, usize::from(inner.width.saturating_sub(4)))
                    ),
                    st,
                ),
            ])
            .style(bg),
            rect,
        );
        y = y.saturating_add(2);
    }

    if !state.loaded_extra_page && y < inner.bottom() {
        let more_rect = Rect::new(inner.x, y, inner.width, 1);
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

fn render_tabbed_detail(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    narrow: bool,
) {
    let focused = state.focus != FocusPane::Inbox;
    state.record_hit(area, ClickAction::Focus(FocusPane::Reader));

    let [tab_row, body_area] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(4)]).areas(area);

    // Tab strip: [1 Thread] [2 Details & links] [3 Timeline] + primary Start CTA
    let mut x = tab_row.x + 1;
    let mut spans = vec![Span::raw(" ")];

    if narrow {
        let back = "← Inbox ";
        state.record_hit(
            Rect::new(x, tab_row.y, back.width() as u16, 1),
            ClickAction::ToggleWorkbenchDrill(false),
        );
        spans.push(Span::styled(
            back,
            theme.accent.primary.add_modifier(Modifier::BOLD),
        ));
        x = x.saturating_add(back.width() as u16);
    }

    for tab in [
        VariantCTab::Thread,
        VariantCTab::Details,
        VariantCTab::Timeline,
    ] {
        let active = state.variant_c_tab == tab;
        let lbl = format!(" {} ", tab.label());
        let w = lbl.width() as u16;
        if x < tab_row.right() {
            state.record_hit(
                Rect::new(x, tab_row.y, w.min(tab_row.right().saturating_sub(x)), 1),
                ClickAction::SelectVariantCTab(tab),
            );
            spans.push(Span::styled(
                lbl,
                if active {
                    Style::default()
                        .bg(theme.ansi.normal.blue)
                        .fg(Color::Black)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme.text.subdued
                },
            ));
            spans.push(Span::raw(" "));
            x = x.saturating_add(w + 1);
        }
    }

    let start_cta = " ▶ [S] Start ";
    if x + (start_cta.width() as u16) <= tab_row.right() {
        state.record_hit(
            Rect::new(x, tab_row.y, start_cta.width() as u16, 1),
            ClickAction::StartSessionForSelected,
        );
        spans.push(Span::styled(
            start_cta,
            theme.accent.primary.add_modifier(Modifier::BOLD),
        ));
    }

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(spans),
            Line::styled(
                " ".to_owned() + &"─".repeat(usize::from(tab_row.width.saturating_sub(2))),
                theme.border.subdued,
            ),
        ]),
        tab_row,
    );

    let pad = Rect::new(
        body_area.x.saturating_add(1),
        body_area.y,
        body_area.width.saturating_sub(2),
        body_area.height,
    );

    match state.variant_c_tab {
        VariantCTab::Thread => {
            // In Variant C, Timeline gets its own tab [3] and Metadata gets tab [2], keeping Thread ultra-clean!
            render_issue_reader(frame, state, pad, theme, focused, false, false);
        }
        VariantCTab::Details => {
            render_issue_inspector(frame, state, pad, theme);
        }
        VariantCTab::Timeline => {
            render_timeline_tab(frame, state, pad, theme);
        }
    }
}

fn render_timeline_tab(frame: &mut Frame<'_>, state: &ProtoState, area: Rect, theme: &Theme) {
    let Some(issue) = state.selected_issue() else {
        return;
    };
    let mut lines = vec![
        Line::styled(
            format!(
                "Timeline events for {} {} ({} events)",
                issue.scope,
                issue.display_key,
                issue.timeline.len()
            ),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            "Normalized 9-kind event stream (closed, reopened, labeled, unlabeled, assigned, unassigned, renamed, referenced, state_changed)",
            theme.text.subdued,
        ),
        Line::raw(""),
    ];

    if issue.timeline.is_empty() {
        lines.push(Line::styled(
            " No timeline events recorded on this issue.",
            theme.text.subdued,
        ));
    } else {
        for ev in &issue.timeline {
            lines.push(Line::from(vec![
                Span::styled(" • ", theme.accent.primary),
                Span::styled(format!("[{:<13}] ", ev.kind.tag()), theme.text.subdued),
                Span::styled(
                    format!("{} ", ev.actor),
                    theme.text.primary.add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{} ", ev.summary), theme.text.primary),
                Span::styled(format!("· {}", ev.age), theme.text.subdued),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}
