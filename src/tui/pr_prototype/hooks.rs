//! Throwaway rendering hooks called from Shaman's **real** `src/tui/render.rs` when
//! `TuiState::pr_proto` is active (`shaman prototype-pr`).
//!
//! Keeps production rendering completely untouched when `pr_proto` is `None`, while letting
//! every prototype variant butt directly against Shaman's actual Sidebar, Standing Rails,
//! Session Header, Transcript, Composer, Prompt Footer, Aside, and Landing.

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{protocol::SessionId, theme::Theme};

use super::{
    shared::{
        ci_style, pr_state_style, render_git_actions_body, render_links_content, truncate,
        watch_style,
    },
    state::{
        CiState, ClickAction, DockDrawer, FocusPane, GitRunState, PrState, ProtoState,
        SidebarDensity, SidebarSession, Variant,
    },
};

/// Formats the crisp, clutter-free PR badge for one real Sidebar row according to `density`.
///
/// Deliberately omits watch emojis (`👁`) and verbose CI/watch strings (`⠸ 👁 checks`) from
/// Sidebar rows: Shaman's real Standing Rail (`▎`) and Line 1 `Monitoring 2m` slot already carry
/// active watch state, so the PR badge stays minimal and width-safe.
fn pr_badge_spans(
    sess: &SidebarSession,
    density: SidebarDensity,
    highlight: Option<Style>,
    _tick: usize,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let focused_override = highlight.is_some();

    if let Some(num) = sess.pr_number {
        let st = sess.pr_state.unwrap_or(PrState::Open);
        let pr_st = if focused_override {
            highlight.unwrap()
        } else {
            pr_state_style(st, theme)
        };

        match density {
            SidebarDensity::Detailed => {
                out.push(Span::styled(format!("{} #{num}", st.glyph()), pr_st));
            }
            SidebarDensity::Balanced | SidebarDensity::Compact => {
                out.push(Span::styled(format!("#{num}"), pr_st));
            }
        }
    } else if sess.unpushed_commits > 0 {
        let st = highlight.unwrap_or(theme.text.subdued);
        out.push(Span::styled(format!("↑{}", sess.unpushed_commits), st));
    }
    out
}

/// Adapts Shaman's real 3-line active Sidebar row to the prototype's selected `SidebarDensity`
/// (`Detailed` 3-line, `Balanced` 2-line, `Compact` 1-line) and adds the compact PR status badge.
pub(in crate::tui) fn decorate_sidebar_active_row(
    proto: &ProtoState,
    session_id: SessionId,
    default_lines: [Line<'static>; 3],
    title_plain: &str,
    checkout_plain: &str,
    slot: &str,
    width: usize,
    highlight: Option<Style>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let Some(sess) = proto.session_by_id(session_id) else {
        return default_lines.to_vec();
    };

    let density = proto.density;
    let badge = pr_badge_spans(sess, density, highlight, proto.tick, theme);
    let badge_w: usize = badge.iter().map(|s| s.content.width()).sum();
    let base_sub = highlight.unwrap_or(theme.text.subdued);
    let base_pri = highlight.unwrap_or(theme.text.primary);

    match density {
        SidebarDensity::Detailed => {
            // Keep Shaman's real Line 1 (workspace + standing/age) and Line 2 (icon + title),
            // and place the compact PR pill on Line 3 right beside real Checkout State!
            let [l1, l2, _l3] = default_lines;
            let checkout_budget = if badge_w > 0 {
                width.saturating_sub(badge_w + 1)
            } else {
                width
            };
            let checkout_cut = truncate(checkout_plain, checkout_budget);
            let gap = width.saturating_sub(checkout_cut.width() + badge_w);
            let mut l3_spans = vec![
                Span::styled(checkout_cut, base_sub),
                Span::styled(" ".repeat(gap), base_sub),
            ];
            l3_spans.extend(badge);
            vec![l1, l2, Line::from(l3_spans)]
        }
        SidebarDensity::Balanced => {
            // 2-line Balanced: Line 1 = Title + age/slot; Line 2 = Checkout State + inline #N chip
            let slot_w = slot.width();
            let title_budget = width.saturating_sub(slot_w + 1);
            let title_cut = truncate(title_plain, title_budget);
            let gap1 = width.saturating_sub(title_cut.width() + slot_w);
            let l1 = Line::from(vec![
                Span::styled(title_cut, base_pri),
                Span::styled(" ".repeat(gap1), base_sub),
                Span::styled(slot.to_owned(), base_sub),
            ]);

            let checkout_budget = if badge_w > 0 {
                width.saturating_sub(badge_w + 1)
            } else {
                width
            };
            let checkout_cut = truncate(checkout_plain, checkout_budget);
            let gap2 = width.saturating_sub(checkout_cut.width() + badge_w);
            let mut l2_spans = vec![
                Span::styled(checkout_cut, base_sub),
                Span::styled(" ".repeat(gap2), base_sub),
            ];
            l2_spans.extend(badge);
            vec![l1, Line::from(l2_spans)]
        }
        SidebarDensity::Compact => {
            // 1-line Compact: Title + minimal #N + check (+ holding) + age/slot
            let slot_w = slot.width();
            let right_w = badge_w + if badge_w > 0 { 1 } else { 0 } + slot_w;
            let title_budget = width.saturating_sub(right_w + 1);
            let title_cut = truncate(title_plain, title_budget);
            let gap = width.saturating_sub(title_cut.width() + right_w);
            let mut spans = vec![
                Span::styled(title_cut, base_pri),
                Span::styled(" ".repeat(gap), base_sub),
            ];
            if badge_w > 0 {
                spans.extend(badge);
                spans.push(Span::styled(" ", base_sub));
            }
            spans.push(Span::styled(slot.to_owned(), base_sub));
            vec![Line::from(spans)]
        }
    }
}

/// Adds a subtle state-toned `#N` PR badge right before the settled age on Shaman's real Settled row.
pub(in crate::tui) fn decorate_sidebar_settled_row(
    proto: &ProtoState,
    session_id: SessionId,
    title_plain: &str,
    slot: &str,
    width: usize,
    highlight: Option<Style>,
    theme: &Theme,
) -> Option<Line<'static>> {
    let sess = proto.session_by_id(session_id)?;
    let num = sess.pr_number?;
    let st = sess.pr_state.unwrap_or(PrState::Merged);
    let base_sub = highlight.unwrap_or(theme.text.subdued);
    let pr_st = highlight.unwrap_or_else(|| pr_state_style(st, theme));
    let badge = format!("#{num}");
    let right_w = badge.width() + 1 + slot.width();
    let title_budget = width.saturating_sub(right_w + 1);
    let title_cut = truncate(title_plain, title_budget);
    let gap = width.saturating_sub(title_cut.width() + right_w);
    Some(Line::from(vec![
        Span::styled(title_cut, base_sub),
        Span::styled(" ".repeat(gap), base_sub),
        Span::styled(badge, pr_st),
        Span::styled(format!(" {slot}"), base_sub),
    ]))
}

/// Renders the Compact-mode PR detail card pinned at the bottom of the real Sidebar column
/// (TUI equivalent of Desktop's Compact hover card).
pub(in crate::tui) fn render_compact_sidebar_card(
    frame: &mut Frame<'_>,
    proto: &ProtoState,
    sidebar_content: Rect,
    theme: &Theme,
) {
    if proto.density != SidebarDensity::Compact || sidebar_content.height < 14 {
        return;
    }
    let sess = proto.active_session();
    let Some(num) = sess.pr_number else {
        return;
    };
    let card_h: u16 = 5;
    let card_area = Rect::new(
        sidebar_content.x,
        sidebar_content.bottom().saturating_sub(card_h),
        sidebar_content.width,
        card_h,
    );
    frame.render_widget(Clear, card_area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border.subdued)
        .title(Span::styled(" Pull request ", theme.text.subdued))
        .style(theme.surface.elevated);
    let inner = block.inner(card_area);
    frame.render_widget(block, card_area);
    if inner.height < 2 {
        return;
    }

    let st = sess.pr_state.unwrap_or(PrState::Open);
    let pr_title = sess.pr_title.as_deref().unwrap_or("");
    let w = usize::from(inner.width);
    let l1 = Line::from(vec![
        Span::styled(format!("{} #{num} ", st.glyph()), pr_state_style(st, theme)),
        Span::styled(truncate(pr_title, w.saturating_sub(8)), theme.text.primary),
    ]);
    let l2 = Line::styled(
        format!(
            "{} checks {}",
            sess.pr_ci.glyph(proto.tick),
            sess.pr_ci.summary_word()
        ),
        ci_style(sess.pr_ci, theme),
    );
    let l3 = if sess.watch_active {
        if sess.watch_holding {
            Line::styled(
                format!("Watching · holding (until: {})", sess.watch_until.label()),
                theme.feedback.info,
            )
        } else {
            Line::styled(
                format!("Watching · quiet (until: {})", sess.watch_until.label()),
                theme.text.subdued,
            )
        }
    } else {
        Line::styled("Not watched", theme.text.subdued)
    };
    frame.render_widget(Paragraph::new(vec![l1, l2, l3]), inner);
}

/// Builds the trailing header cluster spans (PR/Watch pill + smart Git chip) to draw right beside
/// Shaman's real `Checkout State` inside `render_session_header`.
///
/// Returns `(spans_with_click_actions, total_width)` — empty for Variant C and for Variant B when
/// the real Aside is visible!
pub(in crate::tui) fn header_cluster_parts(
    proto: &ProtoState,
    header_width: usize,
    aside_on_screen: bool,
    theme: &Theme,
) -> (Vec<(String, Style, Option<ClickAction>)>, usize) {
    let mut parts: Vec<(String, Style, Option<ClickAction>)> = Vec::new();
    let tick = proto.tick;

    match proto.variant {
        Variant::C => return (parts, 0),
        Variant::B => {
            if aside_on_screen {
                return (parts, 0);
            }
            // Aside hidden / narrow collapse (<118 cols): promote compact fallback PR pill!
            push_links_pill(proto, header_width, theme, &mut parts);
            if proto.git_state.run_state == GitRunState::Running {
                parts.push(("  ".to_owned(), theme.text.subdued, None));
                parts.push((
                    format!("[{} git…]", CiState::Running.glyph(tick)),
                    theme.feedback.info.add_modifier(Modifier::BOLD),
                    Some(ClickAction::OpenGitActions),
                ));
            }
        }
        Variant::A => {
            // Desktop Variant C parity: conditional Links/Watch pill + smart Git action chip.
            let added_links = push_links_pill(proto, header_width, theme, &mut parts);
            if added_links {
                parts.push(("  ".to_owned(), theme.text.subdued, None));
            }
            let git_label = if proto.git_state.run_state == GitRunState::Running {
                let phase = proto
                    .git_state
                    .phases
                    .get(proto.git_state.active_phase_idx)
                    .map(|p| p.name.label())
                    .unwrap_or("Git");
                format!("[{} {}…]", CiState::Running.glyph(tick), phase)
            } else if header_width >= 84 {
                format!("[{} ▾]", proto.smart_git_action().label())
            } else {
                "[git ▾]".to_owned()
            };
            let git_style = if proto.git_state.run_state == GitRunState::Running {
                theme.feedback.info.add_modifier(Modifier::BOLD)
            } else {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            };
            parts.push((git_label, git_style, Some(ClickAction::OpenGitActions)));
        }
    }

    let total_w: usize = parts.iter().map(|(s, _, _)| s.width()).sum();
    (parts, total_w)
}

fn push_links_pill(
    proto: &ProtoState,
    header_width: usize,
    theme: &Theme,
    parts: &mut Vec<(String, Style, Option<ClickAction>)>,
) -> bool {
    let total = proto.total_links_count();
    let tick = proto.tick;
    if let Some(pr) = proto.primary_pr() {
        let extra = total.saturating_sub(1);
        parts.push((
            format!("{} #{}", pr.state.glyph(), pr.number),
            pr_state_style(pr.state, theme).add_modifier(Modifier::BOLD),
            Some(ClickAction::OpenLinks),
        ));
        if pr.ci != CiState::None {
            parts.push((
                format!(" {}", pr.ci.glyph(tick)),
                ci_style(pr.ci, theme),
                Some(ClickAction::OpenLinks),
            ));
        }
        if pr.watch.active && header_width >= 96 {
            parts.push((
                format!(" · {}", pr.watch.until.label()),
                watch_style(pr.watch.holding, theme),
                Some(ClickAction::OpenLinks),
            ));
        }
        if extra > 0 {
            parts.push((
                format!(" +{extra}"),
                theme.text.subdued,
                Some(ClickAction::OpenLinks),
            ));
        }
        parts.push((" ▾".to_owned(), theme.text.subdued, Some(ClickAction::OpenLinks)));
        true
    } else if let Some(iss) = proto.linked_issues.first() {
        let extra = total.saturating_sub(1);
        let suffix = if extra > 0 {
            format!(" +{extra} ▾")
        } else {
            " ▾".to_owned()
        };
        parts.push((
            format!("⊙ {}{}", iss.key, suffix),
            theme.feedback.success,
            Some(ClickAction::OpenLinks),
        ));
        true
    } else {
        false
    }
}

/// For **Variant B ONLY**: draws the keyboard-navigable `Links` section + `[c] Commit & PR` row
/// directly inside Shaman's REAL Aside column beneath the real `Subagents` tree!
pub(in crate::tui) fn render_variant_b_aside_links(
    frame: &mut Frame<'_>,
    proto: &mut ProtoState,
    aside_area: Rect,
    aside_focused: bool,
    theme: &Theme,
) {
    if proto.variant != Variant::B || aside_area.height < 14 || aside_area.width < 18 {
        return;
    }

    // Real Aside draws Subagents at the top (~7-8 rows for 1 top-level + 2 subagents).
    // Start our Links section cleanly below Subagents inside the same `surface.elevated` column.
    let start_y = aside_area.y + 8;
    if start_y + 5 >= aside_area.bottom() {
        return;
    }

    let x = aside_area.x + 2; // past left rule + 1 col padding (matching Aside's `horizontally_inset`)
    let w = aside_area.width.saturating_sub(3);
    let wu = usize::from(w);
    let mut y = start_y;
    let tick = proto.tick;

    // Blank out lower portion of Aside in elevated surface so our section sits seamlessly.
    let lower_rect = Rect::new(x, y, w, aside_area.bottom().saturating_sub(y));
    frame.render_widget(Block::default().style(theme.surface.elevated), lower_rect);

    // Section header: "Links  N" + "[a] +Link"
    let total_links = proto.total_links_count();
    let add_lbl = "[a] +Link";
    let hdr_left = format!("Links  {total_links}");
    let gap = wu.saturating_sub(hdr_left.width() + add_lbl.width());
    let add_x = x + (hdr_left.width() + gap) as u16;
    proto.record_hit(
        Rect::new(add_x, y, add_lbl.width() as u16, 1),
        ClickAction::OpenLinkInput,
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("Links", theme.text.primary.add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {total_links}"), theme.text.subdued),
            Span::raw(" ".repeat(gap)),
            Span::styled(add_lbl, theme.accent.primary),
        ]))
        .style(theme.surface.elevated),
        Rect::new(x, y, w, 1),
    );
    y += 1;

    let prs = proto.linked_prs.clone();
    let issues = proto.linked_issues.clone();
    let cursor = proto.aside_cursor;

    if prs.is_empty() && issues.is_empty() && y < aside_area.bottom().saturating_sub(3) {
        frame.render_widget(
            Paragraph::new(Line::styled("No linked PRs or issues", theme.text.subdued))
                .style(theme.surface.elevated),
            Rect::new(x, y, w, 1),
        );
        y += 1;
    }

    let mut row_idx = 0usize;
    for (pr_idx, pr) in prs.iter().enumerate() {
        if y + 2 >= aside_area.bottom().saturating_sub(3) {
            break;
        }
        let is_cur = aside_focused && cursor == row_idx;
        let bg = if is_cur {
            theme.selection.focused
        } else {
            theme.surface.elevated
        };
        let row_rect = Rect::new(x, y, w, 1);
        proto.record_hit(row_rect, ClickAction::FocusAsideRow(row_idx));

        let p_st = if is_cur {
            theme.selection.focused.add_modifier(Modifier::BOLD)
        } else {
            pr_state_style(pr.state, theme).add_modifier(Modifier::BOLD)
        };
        let t_st = if is_cur {
            theme.selection.focused
        } else {
            theme.text.primary
        };
        let prefix = format!("{} #{} ", pr.state.glyph(), pr.number);
        let ci_txt = format!(" {}", pr.ci.glyph(tick));
        let title_w = wu.saturating_sub(prefix.width() + ci_txt.width());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(prefix, p_st),
                Span::styled(truncate(&pr.title, title_w), t_st),
                Span::styled(
                    ci_txt,
                    if is_cur { t_st } else { ci_style(pr.ci, theme) },
                ),
            ]))
            .style(bg),
            row_rect,
        );
        y += 1;

        // Inline watch status & toggle line
        let watch_rect = Rect::new(x, y, w, 1);
        proto.record_hit(
            Rect::new(x, y, (w / 2).max(1), 1),
            ClickAction::ToggleWatch(pr_idx),
        );
        proto.record_hit(
            Rect::new(x + w / 2, y, w.saturating_sub(w / 2), 1),
            ClickAction::ToggleWatchUntil(pr_idx),
        );
        let w_line = if pr.watch.active {
            let mode = if pr.watch.holding {
                format!("  Holding {} ", pr.watch.age_label)
            } else {
                format!("  Quiet {} ", pr.watch.last_checked)
            };
            Line::from(vec![
                Span::styled(mode, watch_style(pr.watch.holding, theme)),
                Span::styled(
                    format!("[u:{}] [w:off]", pr.watch.until.label()),
                    theme.text.subdued,
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled("  Not watched ", theme.text.subdued),
                Span::styled("[w:watch]", theme.accent.primary),
            ])
        };
        frame.render_widget(
            Paragraph::new(w_line).style(theme.surface.elevated),
            watch_rect,
        );
        y += 1;

        if pr.checks_expanded {
            for chk in &pr.checks {
                if y >= aside_area.bottom().saturating_sub(4) {
                    break;
                }
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::raw("   "),
                        Span::styled(
                            format!("{} ", chk.state.glyph(tick)),
                            ci_style(chk.state, theme),
                        ),
                        Span::styled(truncate(&chk.name, wu.saturating_sub(5)), theme.text.subdued),
                    ]))
                    .style(theme.surface.elevated),
                    Rect::new(x, y, w, 1),
                );
                y += 1;
            }
        }
        row_idx += 1;
    }

    for iss in &issues {
        if y >= aside_area.bottom().saturating_sub(4) {
            break;
        }
        let is_cur = aside_focused && cursor == row_idx;
        let bg = if is_cur {
            theme.selection.focused
        } else {
            theme.surface.elevated
        };
        let row_rect = Rect::new(x, y, w, 1);
        proto.record_hit(row_rect, ClickAction::FocusAsideRow(row_idx));
        let prefix = format!("⊙ {} ", iss.key);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    prefix.clone(),
                    if is_cur {
                        theme.selection.focused
                    } else {
                        theme.feedback.success
                    },
                ),
                Span::styled(
                    truncate(&iss.title, wu.saturating_sub(prefix.width())),
                    if is_cur {
                        theme.selection.focused
                    } else {
                        theme.text.primary
                    },
                ),
            ]))
            .style(bg),
            row_rect,
        );
        y += 1;
        row_idx += 1;
    }

    // Bottom git trigger + compact key hint inside Aside
    let git_y = aside_area.bottom().saturating_sub(3);
    if git_y > y {
        let git_lbl = if proto.git_state.run_state == GitRunState::Running {
            format!("[{} Running git…]", CiState::Running.glyph(tick))
        } else {
            format!("[c] {}", proto.smart_git_action().label())
        };
        let git_rect = Rect::new(x, git_y, w, 1);
        proto.record_hit(git_rect, ClickAction::OpenGitActions);
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate(&git_lbl, wu),
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ))
            .style(theme.surface.elevated),
            git_rect,
        );
    }

    let hint_y = aside_area.bottom().saturating_sub(1);
    let hint = if aside_focused {
        "j/k · w:watch · u:until · e:ci · x:unlink"
    } else {
        "Ctrl+X A: focus · Ctrl+X K: links"
    };
    frame.render_widget(
        Paragraph::new(Line::styled(truncate(hint, wu), theme.text.subdued))
            .style(theme.surface.elevated),
        Rect::new(x, hint_y, w, 1),
    );
}

/// Height reserved directly above Shaman's real Composer for Variant C's Git & PR Dock + inline drawer.
pub(in crate::tui) fn variant_c_dock_height(proto: &ProtoState, available_height: u16) -> u16 {
    if proto.variant != Variant::C {
        return 0;
    }
    let drawer = match proto.dock_drawer {
        DockDrawer::Collapsed => 0,
        DockDrawer::Links => 10.min(available_height / 2),
        DockDrawer::GitActions => 12.min(available_height / 2),
    };
    1 + drawer
}

/// For **Variant C ONLY**: draws the 1-line Git & PR Dock + optional expanded inline drawer directly
/// above Shaman's real Composer, aligned flush with Shaman's real `content_column`.
pub(in crate::tui) fn render_variant_c_dock(
    frame: &mut Frame<'_>,
    proto: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    if proto.variant != Variant::C || area.height == 0 || area.width < 20 {
        return;
    }
    let drawer_h = area.height.saturating_sub(1);
    if drawer_h >= 4 {
        let drawer_area = Rect::new(area.x, area.y, area.width, drawer_h);
        let focused = proto.focus == FocusPane::Dock;
        let title = match proto.dock_drawer {
            DockDrawer::Links => " Links & watches (inline drawer · Esc collapses) ",
            DockDrawer::GitActions => {
                " Stacked git actions (inline drawer · z: full modal · Esc: collapse) "
            }
            DockDrawer::Collapsed => "",
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(if focused {
                theme.accent.primary
            } else {
                theme.border.subdued
            })
            .title(Span::styled(
                title,
                theme.border.title.add_modifier(Modifier::BOLD),
            ))
            .style(theme.surface.overlay);
        let inner = block.inner(drawer_area);
        frame.render_widget(Clear, drawer_area);
        frame.render_widget(block, drawer_area);
        match proto.dock_drawer {
            DockDrawer::Links => render_links_content(frame, proto, inner, theme),
            DockDrawer::GitActions => render_git_actions_body(frame, proto, inner, theme, true),
            DockDrawer::Collapsed => {}
        }
    }

    // 1-line dock strip sitting flush above the real Composer box
    let strip = Rect::new(area.x, area.bottom().saturating_sub(1), area.width, 1);
    let w = usize::from(strip.width);
    let tick = proto.tick;

    let mut left_spans: Vec<Span<'static>> = Vec::new();
    let mut left_w = 0usize;
    let total_links = proto.total_links_count();

    if let Some(pr) = proto.primary_pr().cloned() {
        let s1 = format!(" {} #{}", pr.state.glyph(), pr.number);
        left_w += s1.width();
        left_spans.push(Span::styled(
            s1,
            pr_state_style(pr.state, theme).add_modifier(Modifier::BOLD),
        ));
        if pr.ci != CiState::None {
            let s2 = format!(" {} {}", pr.ci.glyph(tick), pr.ci.summary_word());
            left_w += s2.width();
            left_spans.push(Span::styled(s2, ci_style(pr.ci, theme)));
        }
        if pr.watch.active {
            let s3 = if pr.watch.holding {
                format!(" · Holding {} ({})", pr.watch.age_label, pr.watch.until.label())
            } else {
                format!(" · Quiet ({})", pr.watch.until.label())
            };
            left_w += s3.width();
            left_spans.push(Span::styled(s3, watch_style(pr.watch.holding, theme)));
        }
        let extra = total_links.saturating_sub(1);
        if extra > 0 {
            let s4 = format!(" · +{extra}");
            left_w += s4.width();
            left_spans.push(Span::styled(s4, theme.text.subdued));
        }
    } else {
        let mut parts = Vec::new();
        if let Some(iss) = proto.linked_issues.first() {
            parts.push(format!(" ⊙ {}", iss.key));
        } else {
            parts.push(" No linked PR".to_owned());
        }
        if proto.dirty_count() > 0 {
            parts.push(format!("±{} files", proto.dirty_count()));
        }
        if proto.unpushed_commits > 0 {
            parts.push(format!("↑{} local", proto.unpushed_commits));
        }
        let joined = parts.join(" · ");
        left_w = joined.width();
        left_spans.push(Span::styled(joined, theme.text.subdued));
    }

    let links_btn = if proto.dock_drawer == DockDrawer::Links {
        " [▾ Links] "
    } else {
        " [Ctrl+X K: Links] "
    };
    let git_btn = if proto.git_state.run_state == GitRunState::Running {
        format!(" [{} Running…] ", CiState::Running.glyph(tick))
    } else if proto.dock_drawer == DockDrawer::GitActions {
        format!(" [▾ {}] ", proto.smart_git_action().short_label())
    } else if w >= 70 {
        format!(" [Ctrl+X C: {}] ", proto.smart_git_action().short_label())
    } else {
        " [Git] ".to_owned()
    };

    let right_w = links_btn.width() + git_btn.width();
    let max_left = w.saturating_sub(right_w + 1);
    if left_w > max_left {
        let flat: String = left_spans.iter().map(|s| s.content.as_ref()).collect();
        left_spans = vec![Span::styled(truncate(&flat, max_left), theme.text.primary)];
        left_w = left_spans[0].content.width();
    }
    let gap = w.saturating_sub(left_w + right_w);

    let links_x = strip.x + (left_w + gap) as u16;
    proto.record_hit(
        Rect::new(links_x, strip.y, links_btn.width() as u16, 1),
        ClickAction::ToggleDockLinks,
    );
    let git_x = links_x.saturating_add(links_btn.width() as u16);
    proto.record_hit(
        Rect::new(git_x, strip.y, git_btn.width() as u16, 1),
        ClickAction::ToggleDockGit,
    );

    let links_st = if proto.dock_drawer == DockDrawer::Links {
        theme.selection.focused.add_modifier(Modifier::BOLD)
    } else {
        theme.text.primary
    };
    let git_st = if proto.dock_drawer == DockDrawer::GitActions {
        theme.selection.focused.add_modifier(Modifier::BOLD)
    } else {
        theme.accent.primary.add_modifier(Modifier::BOLD)
    };

    left_spans.push(Span::raw(" ".repeat(gap)));
    left_spans.push(Span::styled(links_btn, links_st));
    left_spans.push(Span::styled(git_btn, git_st));

    frame.render_widget(
        Paragraph::new(Line::from(left_spans)).style(theme.surface.elevated),
        strip,
    );
}

/// Renders the clean detachable pending PR link pill directly above Shaman's REAL Landing composer
/// after PR checkout (matching #1060/#1061/#1062 — zero invisible context-preamble explainer box).
pub(in crate::tui) fn render_landing_pr_pill(
    frame: &mut Frame<'_>,
    proto: &mut ProtoState,
    composer_area: Rect,
    theme: &Theme,
) {
    let Some(landing) = proto.landing.clone() else {
        return;
    };
    if composer_area.y < 2 {
        return;
    }
    let pill_y = composer_area.y.saturating_sub(1);
    let pill_area = Rect::new(composer_area.x, pill_y, composer_area.width, 1);

    let mut spans = Vec::new();
    if let Some(num) = landing.pending_pr_number {
        proto.record_hit(pill_area, ClickAction::DetachLandingPr);
        spans.push(Span::styled(
            format!("● #{num} · checkout "),
            theme.feedback.success.add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            truncate(
                &landing.pending_pr_title,
                usize::from(composer_area.width).saturating_sub(36),
            ),
            theme.text.primary,
        ));
        spans.push(Span::styled("  [Ctrl+D detach]", theme.text.subdued));
    } else {
        spans.push(Span::styled(
            format!("⎇ {} (worktree ready)", landing.branch),
            theme.text.subdued,
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), pill_area);

    if let Some(ref fork_note) = landing.fork_note
        && pill_y >= 2
    {
        frame.render_widget(
            Paragraph::new(Line::styled(
                truncate(fork_note, usize::from(composer_area.width)),
                theme.feedback.warning,
            )),
            Rect::new(composer_area.x, pill_y.saturating_sub(1), composer_area.width, 1),
        );
    }
}
