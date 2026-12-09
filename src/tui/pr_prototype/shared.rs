//! Shared Shaman-authentic TUI rendering helpers, Sidebar (Detailed/Balanced/Compact + Settled),
//! Transcript, Composer, Landing handoff, and interactive overlays for the Session PR prototype (#1063).

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Theme;

use super::state::{
    ASIDE_MIN_COLS, ASIDE_WIDTH, CheckoutDestination, CiState, ClickAction, FocusPane,
    GitActionKind, GitEditField, GitRunState, Overlay, PhaseStatus, PrState, ProtoState,
    SIDEBAR_MIN_COLS, SIDEBAR_WIDTH, SessionActivity, SidebarDensity, SidebarSession, WatchUntil,
    WorktreeRow,
};

pub(super) fn truncate(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if s.width() <= max_cols {
        return s.to_owned();
    }
    if max_cols == 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > max_cols {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

pub(super) fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(24.min(area.width));
    let h = height
        .min(area.height.saturating_sub(2))
        .max(10.min(area.height));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

pub(super) fn pr_state_style(state: PrState, theme: &Theme) -> Style {
    match state {
        PrState::Open => theme.feedback.success,
        PrState::Draft => theme.text.subdued,
        PrState::Merged => Style::default().fg(theme.ansi.normal.magenta),
        PrState::Closed => theme.feedback.error,
    }
}

pub(super) fn ci_style(ci: CiState, theme: &Theme) -> Style {
    match ci {
        CiState::Passing => theme.feedback.success,
        CiState::Running => theme.feedback.warning,
        CiState::Failing => theme.feedback.error,
        CiState::None => theme.text.subdued,
    }
}

pub(super) fn watch_style(holding: bool, theme: &Theme) -> Style {
    if holding {
        theme.feedback.info
    } else {
        theme.text.subdued
    }
}

/// Computes the 3-column layout following Shaman's real `side_column.rs` collapse order:
/// Aside drops first (`< 118` cols), then Sidebar drops (`< 88` cols).
pub(super) fn split_columns(
    area: Rect,
    sidebar_open: bool,
    aside_open: bool,
) -> (Option<Rect>, Rect, Option<Rect>) {
    let show_aside = aside_open && area.width >= ASIDE_MIN_COLS;
    let show_sidebar = sidebar_open && area.width >= SIDEBAR_MIN_COLS;

    let sb_w = if show_sidebar {
        SIDEBAR_WIDTH.min(area.width / 3)
    } else {
        0
    };
    let as_w = if show_aside {
        ASIDE_WIDTH.min(area.width / 3)
    } else {
        0
    };

    let sb = (sb_w > 0).then(|| Rect::new(area.x, area.y, sb_w, area.height));
    let main_x = area.x + sb_w;
    let main_w = area.width.saturating_sub(sb_w + as_w);
    let main = Rect::new(main_x, area.y, main_w, area.height);
    let aside = (as_w > 0).then(|| Rect::new(main_x + main_w, area.y, as_w, area.height));
    (sb, main, aside)
}

/// Renders the real-density Shaman Sessions Sidebar (footer-free per #1062) with compact,
/// terminal-width-safe PR status badges across Detailed, Balanced, Compact, and Settled rows.
pub(super) fn render_sidebar(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let focused = state.focus == FocusPane::Sidebar;
    let border_style = if focused {
        theme.accent.primary
    } else {
        theme.border.subdued
    };
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(border_style)
        .style(theme.surface.base);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 4 || inner.width < 12 {
        return;
    }

    // Header line: "Sessions" + scope badge + density indicator
    let header_area = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), 1);
    let title_style = if focused {
        theme.accent.primary.add_modifier(Modifier::BOLD)
    } else {
        theme.text.primary.add_modifier(Modifier::BOLD)
    };
    let right_tag = format!("{} · Ctrl+B", state.density.label().to_lowercase());
    let gap = usize::from(header_area.width)
        .saturating_sub("Sessions".len() + right_tag.len());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Sessions", title_style),
            Span::raw(" ".repeat(gap)),
            Span::styled(right_tag, theme.text.subdued),
        ])),
        header_area,
    );

    let rule_area = Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), 1);
    frame.render_widget(
        Paragraph::new(Line::styled(
            "─".repeat(usize::from(rule_area.width)),
            theme.border.subdued,
        )),
        rule_area,
    );

    // Reserve space at bottom for Compact-mode focused PR detail card (TUI equivalent of Desktop hover card).
    let show_compact_card = state.density == SidebarDensity::Compact
        && inner.height >= 14
        && state
            .sessions
            .get(state.sidebar_cursor)
            .and_then(|s| s.pr_number)
            .is_some();
    let card_height: u16 = if show_compact_card { 5 } else { 0 };
    let list_bottom = inner.bottom().saturating_sub(card_height);

    let mut y = inner.y + 2;
    let row_x = inner.x + 1;
    let row_w = inner.width.saturating_sub(2);
    let tick = state.tick;
    let density = state.density;
    let active_idx = state.active_session_idx;
    let cursor_idx = state.sidebar_cursor;
    let sessions_snapshot = state.sessions.clone();

    let mut drew_settled_divider = false;

    for (idx, sess) in sessions_snapshot.iter().enumerate() {
        let is_settled = sess.activity == SessionActivity::Settled;
        if is_settled && !drew_settled_divider {
            drew_settled_divider = true;
            if y + 1 >= list_bottom {
                break;
            }
            let div_label = "─ Settled ";
            let tail = "─".repeat(usize::from(row_w).saturating_sub(div_label.width()));
            frame.render_widget(
                Paragraph::new(Line::styled(
                    format!("{div_label}{tail}"),
                    theme.text.subdued,
                )),
                Rect::new(row_x, y, row_w, 1),
            );
            y += 1;
        }

        let row_h: u16 = if is_settled {
            1
        } else {
            match density {
                SidebarDensity::Detailed => 3,
                SidebarDensity::Balanced => 2,
                SidebarDensity::Compact => 1,
            }
        };

        if y + row_h > list_bottom {
            break;
        }

        let is_open = idx == active_idx;
        let is_focused_row = focused && idx == cursor_idx;
        let row_area = Rect::new(row_x, y, row_w, row_h);
        state.record_hit(row_area, ClickAction::SelectSidebarSession(idx));

        let row_bg = if is_focused_row {
            theme.selection.focused
        } else if is_open {
            theme.surface.elevated
        } else {
            theme.surface.base
        };

        let lines = render_sidebar_row_lines(
            sess,
            density,
            is_settled,
            is_open,
            is_focused_row,
            usize::from(row_w),
            tick,
            theme,
        );
        frame.render_widget(Paragraph::new(lines).style(row_bg), row_area);

        y += row_h;
        if !is_settled && density == SidebarDensity::Detailed && y < list_bottom {
            y += 1; // breathing room between 3-line Detailed rows
        }
    }

    if show_compact_card {
        if let Some(sess) = sessions_snapshot.get(cursor_idx) {
            let card_area = Rect::new(inner.x + 1, list_bottom, row_w, card_height);
            render_compact_pr_card(frame, sess, card_area, tick, theme);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar_row_lines(
    sess: &SidebarSession,
    density: SidebarDensity,
    is_settled: bool,
    is_open: bool,
    is_focused: bool,
    width: usize,
    tick: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let primary = if is_focused {
        theme.selection.focused.add_modifier(Modifier::BOLD)
    } else if is_open {
        theme.text.primary.add_modifier(Modifier::BOLD)
    } else {
        theme.text.primary
    };
    let subdued = if is_focused {
        theme.selection.focused
    } else {
        theme.text.subdued
    };

    let (rail, rail_style) = match sess.activity {
        SessionActivity::Working => ("● ", theme.feedback.warning),
        SessionActivity::Monitoring => ("◉ ", theme.feedback.info),
        SessionActivity::Idle => (if is_open { "▸ " } else { "  " }, theme.accent.primary),
        SessionActivity::Settled => ("· ", theme.text.subdued),
    };
    let rail_style = if is_focused {
        theme.selection.focused
    } else {
        rail_style
    };

    // Settled row: always 1 line with subtle `#N` badge in state tone beside settled age.
    if is_settled {
        let badge = sess
            .pr_number
            .map(|n| format!("#{n}"))
            .unwrap_or_default();
        let right_len = badge.width() + if badge.is_empty() { 0 } else { 1 } + sess.age.width();
        let title_budget = width.saturating_sub(rail.width() + right_len + 1);
        let title = truncate(&sess.title, title_budget);
        let gap = width.saturating_sub(rail.width() + title.width() + right_len);
        let mut spans = vec![
            Span::styled(rail, rail_style),
            Span::styled(title, subdued),
            Span::raw(" ".repeat(gap)),
        ];
        if let Some(n) = sess.pr_number {
            let st = sess.pr_state.unwrap_or(PrState::Merged);
            let style = if is_focused {
                subdued
            } else {
                pr_state_style(st, theme)
            };
            spans.push(Span::styled(format!("#{n} "), style));
        }
        spans.push(Span::styled(sess.age.clone(), subdued));
        return vec![Line::from(spans)];
    }

    let badge_spans = build_compact_pr_spans(sess, density, is_focused, tick, theme);
    let badge_width: usize = badge_spans.iter().map(|s| s.content.width()).sum();

    match density {
        SidebarDensity::Detailed => {
            // Line 1: rail + title + age
            let title_budget = width.saturating_sub(rail.width() + sess.age.width() + 1);
            let title = truncate(&sess.title, title_budget);
            let gap1 = width.saturating_sub(rail.width() + title.width() + sess.age.width());
            let line1 = Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled(title, primary),
                Span::raw(" ".repeat(gap1)),
                Span::styled(sess.age.clone(), subdued),
            ]);

            // Line 2: workspace · branch
            let meta = format!("  {} · {}", sess.workspace, sess.branch);
            let line2 = Line::from(Span::styled(truncate(&meta, width), subdued));

            // Line 3: checkout cues + compact PR pill
            let mut line3_spans = vec![Span::styled("  ", subdued)];
            let mut used = 2;
            if sess.dirty_files > 0 {
                let d = format!("±{} ", sess.dirty_files);
                used += d.width();
                line3_spans.push(Span::styled(
                    d,
                    if is_focused {
                        subdued
                    } else {
                        theme.feedback.warning
                    },
                ));
            }
            if badge_width > 0 && used + badge_width <= width {
                line3_spans.extend(badge_spans);
            } else if sess.pr_number.is_none() && sess.unpushed_commits > 0 {
                line3_spans.push(Span::styled(
                    format!("↑{} local", sess.unpushed_commits),
                    subdued,
                ));
            } else {
                line3_spans.push(Span::styled("clean", subdued));
            }
            vec![line1, line2, Line::from(line3_spans)]
        }
        SidebarDensity::Balanced => {
            // Line 1: rail + title + age
            let title_budget = width.saturating_sub(rail.width() + sess.age.width() + 1);
            let title = truncate(&sess.title, title_budget);
            let gap1 = width.saturating_sub(rail.width() + title.width() + sess.age.width());
            let line1 = Line::from(vec![
                Span::styled(rail, rail_style),
                Span::styled(title, primary),
                Span::raw(" ".repeat(gap1)),
                Span::styled(sess.age.clone(), subdued),
            ]);

            // Line 2: branch + inline PR badge (no box background, uncluttered)
            let branch_budget = width.saturating_sub(2 + badge_width + 1);
            let branch = truncate(&sess.branch, branch_budget);
            let gap2 = width.saturating_sub(2 + branch.width() + badge_width);
            let mut line2 = vec![
                Span::styled("  ", subdued),
                Span::styled(branch, subdued),
                Span::raw(" ".repeat(gap2)),
            ];
            line2.extend(badge_spans);
            vec![line1, Line::from(line2)]
        }
        SidebarDensity::Compact => {
            // Line 1: rail + title + minimal #N + check (+ holding watch) + age
            let right_w = badge_width + if badge_width > 0 { 1 } else { 0 } + sess.age.width();
            let title_budget = width.saturating_sub(rail.width() + right_w + 1);
            let title = truncate(&sess.title, title_budget);
            let gap = width.saturating_sub(rail.width() + title.width() + right_w);
            let mut spans = vec![
                Span::styled(rail, rail_style),
                Span::styled(title, primary),
                Span::raw(" ".repeat(gap)),
            ];
            if badge_width > 0 {
                spans.extend(badge_spans);
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(sess.age.clone(), subdued));
            vec![Line::from(spans)]
        }
    }
}

fn build_compact_pr_spans(
    sess: &SidebarSession,
    density: SidebarDensity,
    is_focused: bool,
    tick: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    if let Some(num) = sess.pr_number {
        let st = sess.pr_state.unwrap_or(PrState::Open);
        let pr_style = if is_focused {
            theme.selection.focused
        } else {
            pr_state_style(st, theme)
        };
        let ci_st = if is_focused {
            theme.selection.focused
        } else {
            ci_style(sess.pr_ci, theme)
        };
        let w_st = if is_focused {
            theme.selection.focused
        } else {
            watch_style(sess.watch_holding, theme)
        };

        match density {
            SidebarDensity::Detailed => {
                out.push(Span::styled(format!("{} #{num}", st.glyph()), pr_style));
                if sess.pr_ci != CiState::None {
                    out.push(Span::styled(format!(" {}", sess.pr_ci.glyph(tick)), ci_st));
                }
                if sess.watch_active {
                    let cue = if sess.watch_holding {
                        format!(" 👁 {}", sess.watch_until.label())
                    } else {
                        " 👁".to_owned()
                    };
                    out.push(Span::styled(cue, w_st));
                }
            }
            SidebarDensity::Balanced => {
                out.push(Span::styled(format!("#{num}"), pr_style));
                if sess.pr_ci != CiState::None {
                    out.push(Span::styled(format!("{}", sess.pr_ci.glyph(tick)), ci_st));
                }
                if sess.watch_active {
                    out.push(Span::styled(
                        if sess.watch_holding { " 👁" } else { " ○" },
                        w_st,
                    ));
                }
            }
            SidebarDensity::Compact => {
                out.push(Span::styled(format!("#{num}"), pr_style));
                if sess.pr_ci != CiState::None {
                    out.push(Span::styled(format!("{}", sess.pr_ci.glyph(tick)), ci_st));
                }
                if sess.watch_active && sess.watch_holding {
                    out.push(Span::styled("◉", w_st));
                }
            }
        }
    } else if sess.unpushed_commits > 0 && density != SidebarDensity::Detailed {
        let style = if is_focused {
            theme.selection.focused
        } else {
            theme.text.subdued
        };
        out.push(Span::styled(format!("↑{}", sess.unpushed_commits), style));
    }
    out
}

/// Compact-density bottom PR detail card (TUI counterpart to Desktop's Compact hover card).
fn render_compact_pr_card(
    frame: &mut Frame<'_>,
    sess: &SidebarSession,
    area: Rect,
    tick: usize,
    theme: &Theme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border.subdued)
        .title(Span::styled(" Pull request ", theme.text.subdued))
        .style(theme.surface.elevated);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 2 {
        return;
    }

    let num = sess.pr_number.unwrap_or(0);
    let st = sess.pr_state.unwrap_or(PrState::Open);
    let pr_title = sess.pr_title.as_deref().unwrap_or("");
    let w = usize::from(inner.width);

    let line1 = Line::from(vec![
        Span::styled(format!("{} #{num} ", st.glyph()), pr_state_style(st, theme)),
        Span::styled(
            truncate(pr_title, w.saturating_sub(8)),
            theme.text.primary,
        ),
    ]);
    let line2 = Line::from(vec![
        Span::styled(
            format!("{} checks {} ", sess.pr_ci.glyph(tick), sess.pr_ci.summary_word()),
            ci_style(sess.pr_ci, theme),
        ),
    ]);
    let watch_line = if sess.watch_active {
        if sess.watch_holding {
            Line::styled(
                format!("👁 Holding · until: {}", sess.watch_until.label()),
                theme.feedback.info,
            )
        } else {
            Line::styled(
                format!("👁 Quiet · until: {}", sess.watch_until.label()),
                theme.text.subdued,
            )
        }
    } else {
        Line::styled("Not watched", theme.text.subdued)
    };

    frame.render_widget(Paragraph::new(vec![line1, line2, watch_line]), inner);
}

/// Renders the realistic Shaman Main Transcript body + Monitoring banner when a PR watch is holding.
pub(super) fn render_transcript(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    area: Rect,
    theme: &Theme,
) {
    if area.height < 3 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y,
        area.width.saturating_sub(4),
        area.height,
    );
    let mut lines: Vec<Line<'static>> = Vec::new();

    lines.push(Line::styled(
        "You · 4m ago",
        theme.text.subdued.add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::styled(
        "Wire up compact PR status badges in the sidebar and watch the PR until checks settle.",
        theme.text.primary,
    ));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        "Assistant · Claude Sonnet 4.6",
        theme.accent.primary.add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::styled(
        "Updated sidebar row formatting for Detailed, Balanced, and Compact densities without",
        theme.text.primary,
    ));
    lines.push(Line::styled(
        "truncating session titles on narrow terminals, and kept settled rows to a quiet #N badge.",
        theme.text.primary,
    ));
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("  ▸ ", theme.text.subdued),
        Span::styled("3 files edited", theme.text.primary),
        Span::styled(" · +297 -21  (Ctrl+X F to expand)", theme.text.subdued),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  ▸ ", theme.text.subdued),
        Span::styled("cargo clippy --all-targets", theme.text.primary),
        Span::styled(" · passed in 14s", theme.feedback.success),
    ]));

    if let Some(pr) = state.primary_pr() {
        lines.push(Line::raw(""));
        if pr.watch.active && pr.watch.holding {
            let spin = CiState::Running.glyph(state.tick);
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {spin} Monitoring · watching pull request #{} ", pr.number),
                    theme.feedback.info.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "(until: {} · holding {} · Esc stops watches)",
                        pr.watch.until.label(),
                        pr.watch.age_label
                    ),
                    theme.text.subdued,
                ),
            ]));
        } else if pr.watch.active {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  👁 Background watch on pull request #{} ", pr.number),
                    theme.text.subdued,
                ),
                Span::styled(
                    format!(
                        "(until: {} · last checked {} · session idle)",
                        pr.watch.until.label(),
                        pr.watch.last_checked
                    ),
                    theme.text.subdued,
                ),
            ]));
        }
    }

    if let Some(ref busy) = state.busy_sibling_session {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("  ! ", theme.feedback.warning.add_modifier(Modifier::BOLD)),
            Span::styled(
                format!(
                    "Shared worktree notice: \"{busy}\" is working here — commit & feature branch paused."
                ),
                theme.feedback.warning,
            ),
        ]));
    }

    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        inner,
    );
}

/// Renders the interactive Shaman Composer box with live slash command suggestions.
pub(super) fn render_composer(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    area: Rect,
    theme: &Theme,
) {
    if area.height < 3 {
        return;
    }
    let focused = state.focus == FocusPane::Composer && state.overlay.is_none();
    let border_style = if focused {
        theme.accent.primary
    } else {
        theme.border.subdued
    };

    let slash_hint = if state.composer_input.starts_with('/') {
        " /commit · /push · /pr · /links · /watch · /checkout-pr · /aside · /sidebar "
    } else {
        " Type /commit, /push, /pr, /links, /watch, /checkout-pr or press Ctrl+X C / Ctrl+X K "
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title_bottom(Span::styled(
            truncate(slash_hint, usize::from(area.width.saturating_sub(4))),
            theme.text.subdued,
        ))
        .style(theme.surface.elevated);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let text = if state.composer_input.is_empty() {
        Line::from(vec![
            Span::styled(
                "Ask a follow-up or run a slash command (/commit, /pr, /checkout-pr)…",
                theme.form_field.placeholder,
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(state.composer_input.clone(), theme.form_field.text),
            Span::styled(if focused { "▏" } else { "" }, theme.accent.primary),
        ])
    };
    frame.render_widget(Paragraph::new(text), inner);
}

/// Renders the untouched default Shaman Aside (`Subagents` + `Changes` only) — used by Variant A and Variant C.
pub(super) fn render_untouched_aside(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let focused = state.focus == FocusPane::Aside;
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(if focused {
            theme.accent.primary
        } else {
            theme.border.subdued
        })
        .style(theme.surface.base);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 4 || inner.width < 12 {
        return;
    }

    let w = usize::from(inner.width.saturating_sub(2));
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("Subagents", theme.text.primary.add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {}", state.subagents.len()), theme.text.subdued),
    ]));
    for sa in &state.subagents {
        let marker = if sa.working {
            Span::styled(
                format!("{} ", CiState::Running.glyph(state.tick)),
                theme.feedback.warning,
            )
        } else {
            Span::styled("✓ ", theme.feedback.success)
        };
        lines.push(Line::from(vec![
            marker,
            Span::styled(truncate(&sa.name, w.saturating_sub(7)), theme.text.primary),
            Span::styled(format!(" {}", sa.elapsed), theme.text.subdued),
        ]));
        lines.push(Line::styled(
            format!("  {}", truncate(&sa.role, w.saturating_sub(2))),
            theme.text.subdued,
        ));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("Changes", theme.text.primary.add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("  {}", state.changed_files.len()),
            theme.text.subdued,
        ),
    ]));
    if state.changed_files.is_empty() {
        lines.push(Line::styled("  Working tree clean", theme.text.subdued));
    } else {
        for f in &state.changed_files {
            let stats = format!("+{} -{}", f.insertions, f.deletions);
            let path_w = w.saturating_sub(stats.len() + 4);
            lines.push(Line::from(vec![
                Span::styled(format!("{} ", f.status), theme.feedback.warning),
                Span::styled(truncate(&f.path, path_w), theme.text.primary),
                Span::raw(" "),
                Span::styled(stats, theme.text.subdued),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::styled(
        truncate("Aside untouched (Subagents & Changes)", w),
        theme.text.subdued,
    ));

    let body = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), inner.height);
    frame.render_widget(Paragraph::new(lines), body);
}

/// Renders the clean pre-populated Landing handoff after PR checkout (matching #1060/#1061/#1062:
/// pending PR link pill, prepared worktree badge, optional prompt composer with concise fallback,
/// and zero invisible context-preamble explainer box).
pub(super) fn render_landing(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let Some(landing) = state.landing.clone() else {
        return;
    };

    let (sb_area, main_area, _) = split_columns(area, state.sidebar_open, false);
    if let Some(sb) = sb_area {
        render_sidebar(frame, state, sb, theme);
    }

    frame.render_widget(Block::default().style(theme.surface.base), main_area);

    let box_w = main_area.width.saturating_sub(6).min(78);
    let box_h = 15u16.min(main_area.height.saturating_sub(2));
    let card = centered_rect(main_area, box_w, box_h);

    let mut y = card.y;
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Shaman", theme.accent.primary.add_modifier(Modifier::BOLD)),
            Span::styled("  ·  New session", theme.text.subdued),
        ])),
        Rect::new(card.x, y, card.width, 1),
    );
    y += 2;

    // Workspace & prepared managed worktree pill
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Workspace: ", theme.text.subdued),
            Span::styled(landing.workspace.clone(), theme.text.primary),
            Span::styled("   Worktree: ", theme.text.subdued),
            Span::styled(landing.branch.clone(), theme.feedback.info),
            Span::styled(
                format!(" ({})", truncate(&landing.worktree_path, 28)),
                theme.text.subdued,
            ),
        ])),
        Rect::new(card.x, y, card.width, 1),
    );
    y += 1;

    if let Some(ref fork_note) = landing.fork_note {
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate(fork_note, usize::from(card.width)),
                theme.feedback.warning,
            )),
            Rect::new(card.x, y, card.width, 1),
        );
        y += 1;
    }

    // Pending PR link pill (detachable with x)
    if let Some(num) = landing.pending_pr_number {
        let pill_area = Rect::new(card.x, y, card.width, 1);
        state.record_hit(pill_area, ClickAction::DetachLandingPr);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(" ● #{num} · checkout "),
                    theme.feedback.success.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    truncate(&landing.pending_pr_title, usize::from(card.width).saturating_sub(32)),
                    theme.text.primary,
                ),
                Span::styled("  [x detach]", theme.text.subdued),
            ])),
            pill_area,
        );
        y += 2;
    } else {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "No pending pull request link attached.",
                theme.text.subdued,
            )),
            Rect::new(card.x, y, card.width, 1),
        );
        y += 2;
    }

    // Prompt composer
    let comp_h = card.bottom().saturating_sub(y + 2).max(4);
    let comp_area = Rect::new(card.x, y, card.width, comp_h);
    let comp_block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(" Prompt (optional) ", theme.text.subdued))
        .style(theme.surface.elevated);
    let comp_inner = comp_block.inner(comp_area);
    frame.render_widget(comp_block, comp_area);

    let default_prompt = landing
        .pending_pr_number
        .map(|n| format!("Work on PR #{n}: {}", landing.pending_pr_title))
        .unwrap_or_else(|| "Describe what to work on…".to_owned());
    let prompt_line = if landing.prompt.is_empty() {
        Line::styled(
            truncate(&default_prompt, usize::from(comp_inner.width)),
            theme.form_field.placeholder,
        )
    } else {
        Line::from(vec![
            Span::styled(landing.prompt.clone(), theme.form_field.text),
            Span::styled("▏", theme.accent.primary),
        ])
    };
    frame.render_widget(Paragraph::new(prompt_line).wrap(Wrap { trim: false }), comp_inner);

    let footer_y = comp_area.bottom() + 1;
    if footer_y < main_area.bottom() {
        let submit_area = Rect::new(card.x, footer_y, 26.min(card.width), 1);
        state.record_hit(submit_area, ClickAction::SubmitLanding);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    " [Enter] Start session ",
                    theme.action.primary.add_modifier(Modifier::BOLD),
                ),
                Span::styled("   [x] Detach link   [Esc] Back to session", theme.text.subdued),
            ])),
            Rect::new(card.x, footer_y, card.width, 1),
        );
    }
}

/// Renders whichever modal overlay is active (Links & Watches, Stacked Git Actions, Worktree
/// Selector, PR Checkout, Link Input, or Keyboard Help).
pub(super) fn render_overlay(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let Some(overlay) = state.overlay.clone() else {
        return;
    };
    match overlay {
        Overlay::Links => render_links_overlay(frame, state, area, theme),
        Overlay::GitActions => render_git_actions_overlay(frame, state, area, theme),
        Overlay::WorktreeSelector(ws) => render_worktree_overlay(frame, state, &ws, area, theme),
        Overlay::CheckoutPr(cp) => render_checkout_pr_overlay(frame, state, &cp, area, theme),
        Overlay::LinkInput(li) => render_link_input_overlay(frame, &li, area, theme),
        Overlay::Help => render_help_overlay(frame, state, area, theme),
    }
}

/// Anchored/centered Links & PR Watches overlay (primary in Variant A, fallback when Aside hidden in Variant B).
fn render_links_overlay(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let rect = centered_rect(area, 78, 24);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            " Links & pull request watches ",
            theme.border.title.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            " j/k: select · w: watch/unwatch · u: checks|merged · e: checks · a: + link · x: unlink · o: open · Esc: close ",
            theme.text.subdued,
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    render_links_content(frame, state, inner, theme);
}

/// Shared Links & Watches body used by both the Links overlay (A / B-fallback) and Variant C's inline dock drawer.
pub(super) fn render_links_content(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    if area.height < 3 || area.width < 20 {
        return;
    }

    let mut y = area.y;
    let w = usize::from(area.width.saturating_sub(2));
    let x = area.x + 1;

    // Header row with `+ Link…` button
    let add_label = "[a] + Link…";
    let head_left = format!(
        "Pull requests ({}) · Issues ({})",
        state.linked_prs.len(),
        state.linked_issues.len()
    );
    let gap = w.saturating_sub(head_left.width() + add_label.width());
    let add_x = x + (head_left.width() + gap) as u16;
    state.record_hit(
        Rect::new(add_x, y, add_label.width() as u16, 1),
        ClickAction::OpenLinkInput,
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(head_left, theme.text.subdued),
            Span::raw(" ".repeat(gap)),
            Span::styled(add_label, theme.accent.primary.add_modifier(Modifier::BOLD)),
        ])),
        Rect::new(x, y, area.width.saturating_sub(2), 1),
    );
    y += 1;

    let prs = state.linked_prs.clone();
    let issues = state.linked_issues.clone();
    let cursor = state.links_cursor;
    let tick = state.tick;

    if prs.is_empty() && issues.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "No pull requests or issues linked yet. Press a to link one, or Ctrl+X C to create a PR.",
                theme.text.subdued,
            )),
            Rect::new(x, y + 1, area.width.saturating_sub(2), 2),
        );
        return;
    }

    let mut row_idx = 0usize;
    for (pr_idx, pr) in prs.iter().enumerate() {
        if y >= area.bottom() {
            break;
        }
        let selected = row_idx == cursor;
        let row_bg = if selected {
            theme.selection.focused
        } else {
            theme.surface.overlay
        };
        let p_style = if selected {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            pr_state_style(pr.state, theme).add_modifier(Modifier::BOLD)
        };
        let t_style = if selected {
            theme.selection.focused
        } else {
            theme.text.primary
        };
        let sub = if selected {
            theme.selection.focused
        } else {
            theme.text.subdued
        };

        // Line 1: state + #N + title + source
        let prefix = format!(
            "{}{} #{} ",
            if selected { "▸ " } else { "  " },
            pr.state.glyph(),
            pr.number
        );
        let tail = format!(" [{}]", pr.source);
        let title_w = w.saturating_sub(prefix.width() + tail.width());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(prefix, p_style),
                Span::styled(truncate(&pr.title, title_w), t_style),
                Span::styled(tail, sub),
            ]))
            .style(row_bg),
            Rect::new(x, y, area.width.saturating_sub(2), 1),
        );
        y += 1;
        if y >= area.bottom() {
            break;
        }

        // Line 2: branch + CI + review + mergeability
        let meta = format!(
            "    {} → {} · {} {} · {} · {}",
            pr.head,
            pr.base,
            pr.ci.glyph(tick),
            pr.ci.summary_word(),
            pr.review_summary,
            pr.mergeable_summary
        );
        frame.render_widget(
            Paragraph::new(Line::styled(truncate(&meta, w), theme.text.subdued)),
            Rect::new(x, y, area.width.saturating_sub(2), 1),
        );
        y += 1;
        if y >= area.bottom() {
            break;
        }

        // Line 3: inline PR watch control bar
        let watch_status = if pr.watch.active {
            if pr.watch.holding {
                (
                    format!("Watching · holding {} ", pr.watch.age_label),
                    theme.feedback.info.add_modifier(Modifier::BOLD),
                )
            } else {
                (
                    format!("Watching · quiet {} ", pr.watch.last_checked),
                    theme.text.subdued,
                )
            }
        } else {
            ("Not watched ".to_owned(), theme.text.subdued)
        };

        let until_checks_style = if pr.watch.until == WatchUntil::Checks {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.subdued
        };
        let until_merged_style = if pr.watch.until == WatchUntil::Merged {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.subdued
        };
        let watch_btn = if pr.watch.active {
            "[w] Stop watching"
        } else {
            "[w] Watch"
        };

        let ctrl_area = Rect::new(x, y, area.width.saturating_sub(2), 1);
        state.record_hit(
            Rect::new(x + 4, y, 22.min(ctrl_area.width), 1),
            ClickAction::ToggleWatch(pr_idx),
        );
        if ctrl_area.width > 30 {
            state.record_hit(
                Rect::new(x + 26, y, 18.min(ctrl_area.width.saturating_sub(26)), 1),
                ClickAction::ToggleWatchUntil(pr_idx),
            );
        }
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("    "),
                Span::styled(watch_status.0, watch_status.1),
                Span::styled(" until: ", theme.text.subdued),
                Span::styled("checks", until_checks_style),
                Span::styled(" | ", theme.text.subdued),
                Span::styled("merged", until_merged_style),
                Span::styled("  ", theme.text.subdued),
                Span::styled(watch_btn, theme.accent.primary),
                Span::styled(
                    if pr.checks_expanded {
                        "  [e] Hide checks"
                    } else {
                        "  [e] Checks"
                    },
                    theme.text.subdued,
                ),
            ])),
            ctrl_area,
        );
        y += 1;

        // Optional expandable CI checks rows
        if pr.checks_expanded {
            for chk in &pr.checks {
                if y >= area.bottom() {
                    break;
                }
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::raw("      "),
                        Span::styled(format!("{} ", chk.state.glyph(tick)), ci_style(chk.state, theme)),
                        Span::styled(
                            truncate(&chk.name, w.saturating_sub(22)),
                            theme.text.primary,
                        ),
                        Span::styled(format!("  {}", chk.detail), theme.text.subdued),
                    ])),
                    Rect::new(x, y, area.width.saturating_sub(2), 1),
                );
                y += 1;
            }
        }

        row_idx += 1;
    }

    if !issues.is_empty() && y < area.bottom() {
        y = (y + 1).min(area.bottom());
    }

    for (iss_idx, iss) in issues.iter().enumerate() {
        if y >= area.bottom() {
            break;
        }
        let selected = row_idx == cursor;
        let row_bg = if selected {
            theme.selection.focused
        } else {
            theme.surface.overlay
        };
        let style = if selected {
            theme.selection.focused
        } else {
            theme.text.primary
        };
        let sub = if selected {
            theme.selection.focused
        } else {
            theme.text.subdued
        };
        let prefix = format!(
            "{}⊙ {} ",
            if selected { "▸ " } else { "  " },
            iss.key
        );
        let tail = format!(" · {} [x unlink]", iss.state);
        let title_w = w.saturating_sub(prefix.width() + tail.width());
        let iss_area = Rect::new(x, y, area.width.saturating_sub(2), 1);
        state.record_hit(iss_area, ClickAction::UnlinkIssue(iss_idx));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(prefix, if selected { style } else { theme.feedback.success }),
                Span::styled(truncate(&iss.title, title_w), style),
                Span::styled(tail, sub),
            ]))
            .style(row_bg),
            iss_area,
        );
        y += 1;
        row_idx += 1;
    }
}

/// Full Stacked Git Actions overlay (`commit`, `push`, `create_pr`, `commit_push`, `commit_push_pr`,
/// `feature_branch`) with shared-checkout refusal, isolated `GIT_INDEX_FILE` file picker, editable
/// Errand copy + fallback Notice, live phase stepper, scrollable `hook_output`, cancel, and retry.
fn render_git_actions_overlay(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let rect = centered_rect(area, 92, 30);
    frame.render_widget(Clear, rect);

    let footer = match state.git_state.run_state {
        GitRunState::Running => " Running… · Esc: cancel hook (keeps succeeded phases) · j/k: scroll log ",
        GitRunState::Failed { failed_phase } => match failed_phase {
            super::state::PhaseName::Push => {
                " r: retry from Push (keeps Commit) · Esc: close · j/k: scroll log "
            }
            _ => " r: retry from failed phase · Esc: close · j/k: scroll log ",
        },
        GitRunState::Configure if state.git_state.editing != GitEditField::None => {
            " Editing text · Enter/Esc: finish editing "
        }
        _ => {
            " 1-5/←/→: action · b: branch · d: draft · B: base · f: files · e: edit copy · r: regen · Enter: run · Esc: close "
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            " Stacked git actions ",
            theme.border.title.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            truncate(footer, usize::from(rect.width.saturating_sub(4))),
            theme.text.subdued,
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    render_git_actions_body(frame, state, inner, theme, false);
}

/// Shared Stacked Git Actions body (compact=true for Variant C's inline drawer, compact=false for full overlay).
pub(super) fn render_git_actions_body(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    compact: bool,
) {
    if area.height < 6 || area.width < 30 {
        return;
    }

    let x = area.x + 1;
    let w = area.width.saturating_sub(2);
    let mut y = area.y;

    // Row 1: Action tabs (1..5)
    let mut tab_spans: Vec<Span<'static>> = Vec::new();
    let mut tx = x;
    let current_action = state.git_state.action;
    for (idx, act) in GitActionKind::ALL.iter().enumerate() {
        let label = format!(" [{}] {} ", idx + 1, act.short_label());
        let style = if *act == current_action {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            theme.text.subdued
        };
        let lw = label.width() as u16;
        if tx < x + w {
            state.record_hit(
                Rect::new(tx, y, lw.min((x + w).saturating_sub(tx)), 1),
                ClickAction::SelectGitTab(*act),
            );
        }
        tab_spans.push(Span::styled(label, style));
        tab_spans.push(Span::raw(" "));
        tx = tx.saturating_add(lw + 1);
    }
    frame.render_widget(Paragraph::new(Line::from(tab_spans)), Rect::new(x, y, w, 1));
    y += 1;

    // Row 2: Options strip (feature branch, draft, base branch, file scope)
    let fb = if state.git_state.feature_branch {
        "[x] Feature branch"
    } else {
        "[ ] Feature branch"
    };
    let draft = if state.git_state.draft_pr {
        "[x] Draft PR"
    } else {
        "[ ] Draft PR"
    };
    let base = format!("Base: {}", state.git_state.base_branch());
    let selected_count = state.changed_files.iter().filter(|f| f.selected).count();
    let total_files = state.changed_files.len();
    let files_lbl = if state.git_state.select_files_mode {
        format!("Files: Selected ({selected_count}/{total_files}) [temp index]")
    } else {
        format!("Files: All changes (git add -A, {total_files})")
    };

    let opt_line = Line::from(vec![
        Span::styled(
            format!("[b] {fb}  "),
            if state.git_state.feature_branch {
                theme.accent.primary
            } else {
                theme.text.subdued
            },
        ),
        Span::styled(
            format!("[d] {draft}  "),
            if state.git_state.draft_pr {
                theme.accent.primary
            } else {
                theme.text.subdued
            },
        ),
        Span::styled(format!("[B] {base}  "), theme.text.primary),
        Span::styled(
            format!("[f] {files_lbl}"),
            if state.git_state.select_files_mode {
                theme.feedback.info
            } else {
                theme.text.subdued
            },
        ),
    ]);
    frame.render_widget(Paragraph::new(opt_line), Rect::new(x, y, w, 1));
    y += 1;

    // Shared-checkout safety refusal banner (when another session in this worktree is Working)
    if let Some(busy_name) = state.is_commit_blocked_by_sibling() {
        if y < area.bottom() {
            let msg = format!(
                "! Refused: \"{busy_name}\" is working in this worktree — switch to Push or Create PR, or wait."
            );
            frame.render_widget(
                Paragraph::new(Line::styled(
                    truncate(&msg, usize::from(w)),
                    theme.feedback.error.add_modifier(Modifier::BOLD),
                )),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
    }

    // Quiet deterministic Errand fallback notice
    if let Some(ref notice) = state.git_state.errand_fallback_notice {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(Line::styled(
                    truncate(notice, usize::from(w)),
                    theme.feedback.warning,
                )),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
    }

    // Optional file selection checklist (when select_files_mode is toggled on)
    if state.git_state.select_files_mode && !state.changed_files.is_empty() && y + 2 < area.bottom() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "Selected files (Space toggles · uses isolated temporary GIT_INDEX_FILE):",
                theme.feedback.info,
            )),
            Rect::new(x, y, w, 1),
        );
        y += 1;
        let files_snap = state.changed_files.clone();
        let f_cur = state.git_state.file_cursor;
        for (i, f) in files_snap.iter().enumerate() {
            if y >= area.bottom().saturating_sub(4) {
                break;
            }
            let mark = if f.selected { "[x]" } else { "[ ]" };
            let row_area = Rect::new(x, y, w, 1);
            state.record_hit(row_area, ClickAction::ToggleFileSelection(i));
            let st = if i == f_cur {
                theme.selection.focused
            } else {
                theme.text.primary
            };
            frame.render_widget(
                Paragraph::new(Line::styled(
                    format!("  {mark} {} {} (+{} -{})", f.status, f.path, f.insertions, f.deletions),
                    st,
                )),
                row_area,
            );
            y += 1;
        }
    }

    // Phase stepper bar (live during run / after fail / preview during configure)
    if y < area.bottom() {
        let mut step_spans = vec![Span::styled("Phases: ", theme.text.subdued)];
        if state.git_state.phases.is_empty() {
            let planned = state.git_state.planned_phases();
            for (i, p) in planned.iter().enumerate() {
                if i > 0 {
                    step_spans.push(Span::styled(" → ", theme.text.subdued));
                }
                step_spans.push(Span::styled(format!("○ {}", p.label()), theme.text.primary));
            }
        } else {
            for (i, p) in state.git_state.phases.iter().enumerate() {
                if i > 0 {
                    step_spans.push(Span::styled(" → ", theme.text.subdued));
                }
                let (sym, st) = match p.status {
                    PhaseStatus::Pending => ("○", theme.text.subdued),
                    PhaseStatus::Running => (CiState::Running.glyph(state.tick), theme.feedback.info),
                    PhaseStatus::Succeeded => ("✓", theme.feedback.success),
                    PhaseStatus::Failed => ("✗", theme.feedback.error),
                    PhaseStatus::Cancelled => ("⊘", theme.feedback.warning),
                };
                step_spans.push(Span::styled(
                    format!("{sym} {}", p.name.label()),
                    st.add_modifier(Modifier::BOLD),
                ));
            }
        }
        frame.render_widget(Paragraph::new(Line::from(step_spans)), Rect::new(x, y, w, 1));
        y += 1;
    }

    let remaining = area.bottom().saturating_sub(y + 1);
    if remaining < 2 {
        return;
    }

    // Split remaining space between editable Errand copy (commit/PR) and live hook_output viewport
    let show_log = !state.git_state.hook_output.is_empty()
        || state.git_state.run_state != GitRunState::Configure;

    if show_log {
        let log_area = Rect::new(x, y, w, remaining);
        let log_block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme.border.subdued)
            .title(Span::styled(
                format!(
                    " Hook & phase output ({} lines · 512-line replay buffer) ",
                    state.git_state.hook_output.len()
                ),
                theme.text.subdued,
            ))
            .style(theme.surface.base);
        let log_inner = log_block.inner(log_area);
        frame.render_widget(log_block, log_area);

        let visible_h = usize::from(log_inner.height);
        let total = state.git_state.hook_output.len();
        let end = (state.git_state.hook_scroll + 1).min(total);
        let start = end.saturating_sub(visible_h);
        let log_lines: Vec<Line<'static>> = state.git_state.hook_output[start..end]
            .iter()
            .map(|l| {
                let st = if l.contains("error:") || l.contains("failed") {
                    theme.feedback.error
                } else if l.starts_with("==>") || l.starts_with("---") {
                    theme.feedback.info
                } else if l.contains("ok") || l.contains("Created PR") || l.contains("committed") {
                    theme.feedback.success
                } else {
                    theme.text.primary
                };
                Line::styled(truncate(l, usize::from(log_inner.width)), st)
            })
            .collect();
        frame.render_widget(Paragraph::new(log_lines), log_inner);
    } else {
        // Editable Errand-generated commit message & PR title/body
        let mut copy_lines: Vec<Line<'static>> = Vec::new();
        if state.git_state.action.includes_commit() {
            let subj_focus = state.git_state.editing == GitEditField::CommitSubject;
            let body_focus = state.git_state.editing == GitEditField::CommitBody;
            copy_lines.push(Line::from(vec![
                Span::styled(
                    "Commit message ",
                    theme.text.primary.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("(errand · {})  [e] edit  [r] regenerate", state.git_state.writing_style),
                    theme.text.subdued,
                ),
            ]));
            copy_lines.push(Line::from(vec![
                Span::styled("  Subject: ", theme.text.subdued),
                Span::styled(
                    format!(
                        "{}{}",
                        state.git_state.commit_subject,
                        if subj_focus { "▏" } else { "" }
                    ),
                    if subj_focus {
                        theme.accent.primary.add_modifier(Modifier::BOLD)
                    } else {
                        theme.text.primary
                    },
                ),
            ]));
            if !compact {
                for b_line in state.git_state.commit_body.lines().take(2) {
                    copy_lines.push(Line::from(vec![
                        Span::styled("           ", theme.text.subdued),
                        Span::styled(
                            format!("{b_line}{}", if body_focus { "▏" } else { "" }),
                            theme.text.subdued,
                        ),
                    ]));
                }
            }
        }
        if state.git_state.action.includes_pr() {
            if !copy_lines.is_empty() {
                copy_lines.push(Line::raw(""));
            }
            let pr_focus = state.git_state.editing == GitEditField::PrTitle;
            let tmpl_badge = if state.git_state.pr_template_detected {
                " · .github/PULL_REQUEST_TEMPLATE.md"
            } else {
                ""
            };
            copy_lines.push(Line::from(vec![
                Span::styled(
                    "Pull request draft ",
                    theme.text.primary.add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("(errand{tmpl_badge})"), theme.feedback.info),
            ]));
            copy_lines.push(Line::from(vec![
                Span::styled("  Title: ", theme.text.subdued),
                Span::styled(
                    format!(
                        "{}{}",
                        state.git_state.pr_title,
                        if pr_focus { "▏" } else { "" }
                    ),
                    if pr_focus {
                        theme.accent.primary.add_modifier(Modifier::BOLD)
                    } else {
                        theme.text.primary
                    },
                ),
            ]));
            let max_body = if compact { 2 } else { 6 };
            for l in state.git_state.pr_body.lines().take(max_body) {
                copy_lines.push(Line::styled(format!("  {l}"), theme.text.subdued));
            }
        }
        if !state.git_state.action.includes_commit() && !state.git_state.action.includes_pr() {
            copy_lines.push(Line::styled(
                format!(
                    "Push {} local commit(s) on {} to origin (pre-push hooks honored, 5m timeout).",
                    state.unpushed_commits.max(1),
                    state.active_session().branch
                ),
                theme.text.primary,
            ));
        }

        frame.render_widget(
            Paragraph::new(copy_lines).wrap(Wrap { trim: false }),
            Rect::new(x, y, w, remaining),
        );
    }

    // Bottom action bar
    let bar_y = area.bottom().saturating_sub(1);
    let mut bar_spans = Vec::new();
    match state.git_state.run_state {
        GitRunState::Configure => {
            let blocked = state.is_commit_blocked_by_sibling().is_some();
            let run_lbl = format!(" [Enter] Run {} ", state.git_state.action.label());
            let run_st = if blocked {
                theme.action.disabled
            } else {
                theme.action.primary.add_modifier(Modifier::BOLD)
            };
            if !blocked {
                state.record_hit(
                    Rect::new(x, bar_y, run_lbl.width() as u16, 1),
                    ClickAction::RunGitAction,
                );
            }
            bar_spans.push(Span::styled(run_lbl, run_st));
            bar_spans.push(Span::styled("  [r] Regenerate copy  ", theme.text.subdued));
            if compact {
                bar_spans.push(Span::styled("[z] Expand modal  ", theme.accent.primary));
            }
            bar_spans.push(Span::styled("[F] Toggle hook-fail sim", theme.text.subdued));
        }
        GitRunState::Running => {
            let cancel_lbl = " [Esc] Cancel running hook ";
            state.record_hit(
                Rect::new(x, bar_y, cancel_lbl.width() as u16, 1),
                ClickAction::CancelGitAction,
            );
            bar_spans.push(Span::styled(
                cancel_lbl,
                theme.feedback.warning.add_modifier(Modifier::BOLD),
            ));
        }
        GitRunState::Failed { failed_phase } => {
            let retry_lbl = format!(" [r] Retry from {} (keeps earlier phases) ", failed_phase.label());
            state.record_hit(
                Rect::new(x, bar_y, retry_lbl.width() as u16, 1),
                ClickAction::RetryGitAction,
            );
            bar_spans.push(Span::styled(
                retry_lbl,
                theme.action.primary.add_modifier(Modifier::BOLD),
            ));
            bar_spans.push(Span::styled("  [Esc] Close", theme.text.subdued));
        }
        GitRunState::Cancelled => {
            bar_spans.push(Span::styled(
                " [r] Retry  [Esc] Close ",
                theme.text.primary,
            ));
        }
        GitRunState::Succeeded => {
            bar_spans.push(Span::styled(
                " ✓ Completed — [Esc] Close ",
                theme.feedback.success.add_modifier(Modifier::BOLD),
            ));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(bar_spans)), Rect::new(x, bar_y, w, 1));
}

/// Worktree Selector overlay with dedicated `Checkout pull request…` row right beneath `New worktree`.
fn render_worktree_overlay(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    ws: &super::state::WorktreeSelectorState,
    area: Rect,
    theme: &Theme,
) {
    let rect = centered_rect(area, 64, 13);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            " Worktree selector ",
            theme.border.title.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            " j/k: move · Enter: select · Esc: close ",
            theme.text.subdued,
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let mut y = inner.y;
    for (idx, row) in ws.entries.iter().enumerate() {
        if y >= inner.bottom() {
            break;
        }
        let sel = idx == ws.selected;
        let bg = if sel {
            theme.selection.focused
        } else {
            theme.surface.overlay
        };
        let p = if sel {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };
        let sub = if sel {
            theme.selection.focused
        } else {
            theme.text.subdued
        };

        let line = match row {
            WorktreeRow::Current { branch, path } => Line::from(vec![
                Span::styled(" ● ", if sel { p } else { theme.feedback.success }),
                Span::styled(branch.clone(), p),
                Span::styled(format!("  {path} (current)"), sub),
            ]),
            WorktreeRow::Managed {
                branch,
                path,
                dirty,
            } => Line::from(vec![
                Span::styled(" ⎇ ", sub),
                Span::styled(branch.clone(), p),
                Span::styled(
                    format!("  {}{}", path, if *dirty { " · dirty" } else { "" }),
                    sub,
                ),
            ]),
            WorktreeRow::NewWorktree => Line::from(vec![
                Span::styled(" + ", if sel { p } else { theme.accent.primary }),
                Span::styled("New worktree", p),
                Span::styled("  create a managed worktree from main", sub),
            ]),
            WorktreeRow::CheckoutPr => {
                state.record_hit(
                    Rect::new(inner.x, y, inner.width, 1),
                    ClickAction::OpenCheckoutPr,
                );
                Line::from(vec![
                    Span::styled(" ⑂ ", if sel { p } else { theme.feedback.info }),
                    Span::styled("Checkout pull request…", p),
                    Span::styled("  resolve #N, URL, or fork PR", sub),
                ])
            }
        };
        frame.render_widget(
            Paragraph::new(line).style(bg),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
}

/// PR Checkout modal: reference input (`#159`, `#164`, `#171`, URL, `gh pr checkout`), live resolved
/// card with fork `maintainer_can_modify` vs read-only fetch-only indicator, and destination radio.
fn render_checkout_pr_overlay(
    frame: &mut Frame<'_>,
    _state: &mut ProtoState,
    cp: &super::state::CheckoutPrState,
    area: Rect,
    theme: &Theme,
) {
    let rect = centered_rect(area, 76, 19);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            " Checkout pull request into session ",
            theme.border.title.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            " Type #159 / #164 (fork push) / #171 (fork read-only) · Tab: destination · Enter: open landing · Esc: close ",
            theme.text.subdued,
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let x = inner.x + 1;
    let w = inner.width.saturating_sub(2);
    let mut y = inner.y;

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("PR reference: ", theme.text.subdued),
            Span::styled(
                if cp.input.is_empty() {
                    "#159".to_owned()
                } else {
                    cp.input.clone()
                },
                theme.form_field.text.add_modifier(Modifier::BOLD),
            ),
            Span::styled("▏", theme.accent.primary),
            Span::styled("   (try 159, 164, 171, URL, or gh pr checkout 159)", theme.text.subdued),
        ])),
        Rect::new(x, y, w, 1),
    );
    y += 2;

    if let Some(ref cand) = cp.resolved {
        let card_h = if cand.is_fork { 6 } else { 5 };
        let card_area = Rect::new(x, y, w, card_h);
        let card_block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme.border.subdued)
            .title(Span::styled(" Resolved pull request ", theme.text.subdued))
            .style(theme.surface.elevated);
        let ci = card_block.inner(card_area);
        frame.render_widget(card_block, card_area);

        let mut card_lines = vec![
            Line::from(vec![
                Span::styled(
                    format!("{} #{} ", cand.state.glyph(), cand.number),
                    pr_state_style(cand.state, theme).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    truncate(&cand.title, usize::from(ci.width).saturating_sub(10)),
                    theme.text.primary.add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(vec![
                Span::styled(format!("{} → {}  ", cand.head, cand.base), theme.feedback.info),
                Span::styled(format!("by @{}  ", cand.author), theme.text.subdued),
                Span::styled(
                    format!("{} checks {}", cand.ci.glyph(0), cand.ci.summary_word()),
                    ci_style(cand.ci, theme),
                ),
            ]),
        ];
        if cand.is_fork {
            let fork_line = if cand.maintainer_can_modify {
                Line::styled(
                    format!(
                        "⑂ Fork PR ({}) · maintainer_can_modify: push enabled via URL pushRemote",
                        cand.fork_owner.as_deref().unwrap_or("fork")
                    ),
                    theme.feedback.info,
                )
            } else {
                Line::styled(
                    format!(
                        "⑂ Fork PR ({}) · read-only fetch (refs/pull/{}/head — push disabled)",
                        cand.fork_owner.as_deref().unwrap_or("fork"),
                        cand.number
                    ),
                    theme.feedback.warning,
                )
            };
            card_lines.push(fork_line);
        }
        frame.render_widget(Paragraph::new(card_lines), ci);
        y += card_h + 1;

        frame.render_widget(
            Paragraph::new(Line::styled(
                "Destination (press Tab to cycle):",
                theme.text.subdued,
            )),
            Rect::new(x, y, w, 1),
        );
        y += 1;

        let choices = [
            (
                CheckoutDestination::ReuseManagedWorktree,
                cand.existing_worktree
                    .as_ref()
                    .map(|p| format!("Reuse existing managed worktree ({p})")),
            ),
            (
                CheckoutDestination::NewManagedWorktree,
                Some("New managed worktree (recommended)".to_owned()),
            ),
            (
                CheckoutDestination::LocalCheckout,
                Some(if cp.local_dirty {
                    "Local checkout (! working tree has uncommitted changes)".to_owned()
                } else {
                    "Local checkout (switch branch in current worktree)".to_owned()
                }),
            ),
        ];

        for (dest, label) in choices {
            let Some(lbl) = label else { continue };
            if y >= inner.bottom() {
                break;
            }
            let active = cp.destination == dest;
            let radio = if active { "(●) " } else { "( ) " };
            let st = if active {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            };
            frame.render_widget(
                Paragraph::new(Line::styled(
                    truncate(&format!("  {radio}{lbl}"), usize::from(w)),
                    st,
                )),
                Rect::new(x, y, w, 1),
            );
            y += 1;
        }
    }
}

fn render_link_input_overlay(
    frame: &mut Frame<'_>,
    li: &super::state::LinkInputState,
    area: Rect,
    theme: &Theme,
) {
    let rect = centered_rect(area, 62, 8);
    frame.render_widget(Clear, rect);
    let kind = if li.kind_is_pr {
        "Pull request"
    } else {
        "Issue"
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            format!(" Link {kind} to session "),
            theme.border.title.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(
            " Tab: toggle PR/Issue · Enter: link · Esc: cancel ",
            theme.text.subdued,
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let placeholder = if li.kind_is_pr { "#159 or PR URL" } else { "#1049 or issue URL" };
    let lines = vec![
        Line::styled(
            format!("Kind: [{}]  (press Tab to switch)", kind),
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::from(vec![
            Span::styled("Reference: ", theme.text.subdued),
            Span::styled(
                if li.input.is_empty() {
                    placeholder.to_owned()
                } else {
                    li.input.clone()
                },
                if li.input.is_empty() {
                    theme.form_field.placeholder
                } else {
                    theme.form_field.text
                },
            ),
            Span::styled("▏", theme.accent.primary),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines),
        Rect::new(inner.x + 1, inner.y + 1, inner.width.saturating_sub(2), inner.height.saturating_sub(1)),
    );
}

fn render_help_overlay(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let rect = centered_rect(area, 76, 22);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            " TUI Session PR Prototype (#1063) — Controls ",
            theme.border.title.add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Span::styled(" Esc or ? to close ", theme.text.subdued))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let lines = vec![
        Line::styled(
            format!("Active variant: {} — {}", state.variant.label(), state.variant.short_desc()),
            theme.accent.primary.add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
        Line::styled("Prototype controls (magenta bottom bar):", theme.text.primary.add_modifier(Modifier::BOLD)),
        Line::styled("  F2 / F3 or Alt+←/→   Cycle structural variant (A / B / C)", theme.text.subdued),
        Line::styled("  F4                   Cycle Sidebar row density (Detailed / Balanced / Compact)", theme.text.subdued),
        Line::styled("  F5                   Cycle narrow-width simulator (Full / 130c / 105c / 84c)", theme.text.subdued),
        Line::styled("  F6                   Cycle scenario (Holding / Quiet / No PR / Busy / Hook fail / Merged)", theme.text.subdued),
        Line::styled("  F7                   Cycle theme (Dark / Light / System)", theme.text.subdued),
        Line::raw(""),
        Line::styled("Shaman TUI keybindings & slash commands:", theme.text.primary.add_modifier(Modifier::BOLD)),
        Line::styled("  Ctrl+X C             Open Stacked Git Actions (or /commit, /push, /pr)", theme.text.subdued),
        Line::styled("  Ctrl+X K             Open Links & PR Watches (or /links, /watch, /unwatch)", theme.text.subdued),
        Line::styled("  Ctrl+X W             Open Worktree Selector (includes Checkout pull request…)", theme.text.subdued),
        Line::styled("  /checkout-pr [ref]   Open PR Checkout modal directly (try /checkout-pr 164)", theme.text.subdued),
        Line::styled("  Ctrl+X A / Ctrl+B    Focus/toggle Aside (Aside Links in B) / Sidebar", theme.text.subdued),
        Line::styled("  Tab                  Cycle focus across Composer / Sidebar / Aside / Dock", theme.text.subdued),
        Line::raw(""),
        Line::styled("Inside Links (overlay / Aside / Dock):", theme.text.primary.add_modifier(Modifier::BOLD)),
        Line::styled("  j/k: navigate · w: watch/unwatch · u: checks|merged · e: checks · a: link · x: unlink", theme.text.subdued),
    ];
    frame.render_widget(
        Paragraph::new(lines),
        Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), inner.height),
    );
}
