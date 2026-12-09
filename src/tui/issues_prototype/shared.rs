//! Shared Shaman-styled rendering primitives, realistic Session/Landing host chrome,
//! scrollable Issue Reader (with clickable OSC-8 `[image: <alt>]` links, reactions, comments,
//! and 9-kind timeline), Live Inspector, and interactive modals for the #1062 prototype.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Theme;

use super::state::{
    ALL_ASSIGNEES, ALL_LABELS, ActiveView, BuiltInPreset, ClickAction, CreateIssueState,
    DegradedScenario, Overlay, PrState, ProtoState, StartSessionState, StateCategory, TemplateKind,
    states_for_issue,
};

const LANDING_LOGO: [&str; 5] = [
    "▄▖  ▗█▖  ▗▄",
    "█▙  ▐█▌  ▟█   ▄▀▀ █ █ ▄▀▄ █▄ ▄█ ▄▀▄ █▄ █",
    "▐█▖ ▐█▌ ▗█▌    ▀▄ █▀█ █▀█ █ ▀ █ █▀█ █ ▀█",
    " ▀█▙▟█▙▟█▀    ▀▀  ▀ ▀ ▀ ▀ ▀   ▀ ▀ ▀ ▀  ▀",
    "   ▀▜█▛▀",
];

pub(super) fn truncate(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if s.width() <= max_width {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let limit = max_width.saturating_sub(1);
    for ch in s.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w > limit {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

pub(super) fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width
        .min(area.width.saturating_sub(2))
        .max(24.min(area.width));
    let h = height
        .min(area.height.saturating_sub(2))
        .max(10.min(area.height));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub(super) fn state_glyph(category: StateCategory) -> &'static str {
    match category {
        StateCategory::Open => "●",
        StateCategory::InProgress => "◐",
        StateCategory::Closed => "✓",
    }
}

pub(super) fn state_style(category: StateCategory, theme: &Theme) -> Style {
    match category {
        StateCategory::Open => theme.feedback.success,
        StateCategory::InProgress => theme.accent.primary,
        StateCategory::Closed => theme.text.subdued,
    }
}

pub(super) fn pr_state_style(state: PrState, theme: &Theme) -> Style {
    match state {
        PrState::Open => theme.feedback.success,
        PrState::Merged => Style::default().fg(theme.ansi.normal.magenta),
        PrState::Draft => theme.text.subdued,
    }
}

pub(super) fn pr_state_label(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Merged => "merged",
        PrState::Draft => "draft",
    }
}

pub(super) fn border_style(focused: bool, theme: &Theme) -> Style {
    if focused {
        theme.accent.primary
    } else {
        theme.border.subdued
    }
}

/// Renders the realistic Shaman Session view (so users can experience `/issues` and `Ctrl+X I`
/// entry and returning from Issues, and also serves as the dimmed backdrop for Variant C).
pub(super) fn render_host_session(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    dimmed: bool,
) {
    let base_bg = theme.surface.base;
    frame.render_widget(Block::default().style(base_bg), area);

    let [body_area, footer_area] =
        Layout::vertical([Constraint::Min(6), Constraint::Length(1)]).areas(area);

    let show_sidebar = state.session_sidebar_open && body_area.width >= 96;
    let show_aside = state.session_aside_open && body_area.width >= 126;

    let (sidebar_rect, main_rect, aside_rect) = match (show_sidebar, show_aside) {
        (true, true) => {
            let [s, m, a] = Layout::horizontal([
                Constraint::Length(28),
                Constraint::Min(46),
                Constraint::Length(28),
            ])
            .areas(body_area);
            (Some(s), m, Some(a))
        }
        (true, false) => {
            let [s, m] =
                Layout::horizontal([Constraint::Length(28), Constraint::Min(46)]).areas(body_area);
            (Some(s), m, None)
        }
        (false, true) => {
            let [m, a] =
                Layout::horizontal([Constraint::Min(46), Constraint::Length(28)]).areas(body_area);
            (None, m, Some(a))
        }
        (false, false) => (None, body_area, None),
    };

    let text_primary = if dimmed {
        theme.text.subdued
    } else {
        theme.text.primary
    };
    let text_subdued = theme.text.subdued;
    let accent = if dimmed {
        theme.text.subdued
    } else {
        theme.accent.primary
    };

    // Left Sessions Sidebar (untouched — no Sessions|Issues tab bar per #1060!)
    if let Some(s_rect) = sidebar_rect {
        let block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(theme.border.subdued)
            .style(base_bg);
        let inner = block.inner(s_rect);
        frame.render_widget(block, s_rect);

        let [top, list_area, foot] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .areas(inner);

        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(" Sessions", text_primary.add_modifier(Modifier::BOLD)),
                    Span::styled("  Everywhere", text_subdued),
                ]),
                Line::styled(" ─────────────────────────", theme.border.subdued),
            ]),
            top,
        );

        let mut lines = Vec::new();
        for sess in &state.sessions {
            let active = sess.id == state.active_session_id;
            let marker = if active { "▸ " } else { "  " };
            let style = if active && !dimmed {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                text_primary
            };
            lines.push(Line::from(vec![
                Span::styled(marker, style),
                Span::styled(
                    truncate(&sess.title, usize::from(list_area.width.saturating_sub(3))),
                    style,
                ),
            ]));
            lines.push(Line::styled(
                format!(
                    "   {} · {} · {}",
                    sess.workspace, sess.origin, sess.standing
                ),
                text_subdued,
            ));
        }
        frame.render_widget(Paragraph::new(lines), list_area);

        // Sidebar footer strip with clickable Issues toggle (mirrors Desktop #1060 footer entry!)
        let foot_line = Line::from(vec![
            Span::styled(" ⚙ Settings ", text_subdued),
            Span::styled("◫ Metrics ", text_subdued),
            Span::styled("◉ Issues", accent.add_modifier(Modifier::BOLD)),
        ]);
        if !dimmed {
            state.record_hit(foot, ClickAction::OpenIssues);
        }
        frame.render_widget(Paragraph::new(foot_line), foot);
    }

    // Main Session column
    let [header_rect, transcript_rect, composer_rect] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(4),
        Constraint::Length(5),
    ])
    .areas(main_rect);

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    format!(" {}", state.active_session_title),
                    text_primary.add_modifier(Modifier::BOLD),
                ),
                Span::styled("  shaman · main", text_subdued),
            ]),
            Line::styled(
                " ".to_owned() + &"─".repeat(usize::from(header_rect.width.saturating_sub(2))),
                theme.border.subdued,
            ),
        ]),
        header_rect,
    );

    let transcript_lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(" you ", accent.add_modifier(Modifier::BOLD)),
            Span::styled(
                "Let's design the TUI GitHub Issues browser UX so it fits terminal ergonomics cleanly.",
                text_primary,
            ),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(" assistant ", theme.feedback.success),
            Span::styled(
                "Ready when you are. Press Ctrl+X I, click ◉ Issues, or type /issues below to open the Issues browser.",
                text_primary,
            ),
        ]),
        Line::raw(""),
        Line::styled(
            "  Tip: Try resizing via F5 (Width: Full / 120c / 96c / 80c) and compare Variants A, B, and C.",
            text_subdued,
        ),
    ];
    frame.render_widget(
        Paragraph::new(transcript_lines).wrap(Wrap { trim: false }),
        transcript_rect,
    );

    // Composer accepting `/issues`
    let comp_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if dimmed {
            theme.border.subdued
        } else {
            theme.accent.primary
        })
        .title(Span::styled(
            " Composer (type /issues + Enter) ",
            text_subdued,
        ))
        .style(theme.surface.elevated);
    let comp_inner = comp_block.inner(composer_rect);
    frame.render_widget(comp_block, composer_rect);

    let draft_line = if state.composer_draft.is_empty() {
        Line::from(vec![
            Span::styled("Ask anything, or run ", text_subdued),
            Span::styled("/issues", accent),
            Span::styled(" …", text_subdued),
        ])
    } else {
        Line::from(vec![
            Span::styled(&state.composer_draft, text_primary),
            Span::styled("▏", accent),
        ])
    };
    frame.render_widget(Paragraph::new(draft_line), comp_inner);

    // Right Session Aside (Context / Subagents / Changes)
    if let Some(a_rect) = aside_rect {
        let block = Block::default()
            .borders(Borders::LEFT)
            .border_style(theme.border.subdued)
            .style(base_bg);
        let inner = block.inner(a_rect);
        frame.render_widget(block, a_rect);
        let aside_lines = vec![
            Line::styled(" Context", text_primary.add_modifier(Modifier::BOLD)),
            Line::styled("  42k / 200k tokens", text_subdued),
            Line::raw(""),
            Line::styled(" Subagents", text_primary.add_modifier(Modifier::BOLD)),
            Line::styled("  none running", text_subdued),
            Line::raw(""),
            Line::styled(" Changes", text_primary.add_modifier(Modifier::BOLD)),
            Line::styled("  3 files · +142 -18", text_subdued),
        ];
        frame.render_widget(Paragraph::new(aside_lines), inner);
    }

    // Bottom status bar
    let footer_text = if state.leader_pending {
        " Ctrl+X …  i: issues · b: sidebar · a: aside"
    } else {
        " Ctrl+X I issues · Ctrl+X B sidebar · Ctrl+X A aside · /issues · /metrics · /settings"
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate(footer_text, usize::from(footer_area.width)),
            text_subdued,
        ))
        .style(theme.surface.elevated),
        footer_area,
    );
}

/// Renders Shaman's Landing surface when `state.surface == HostSurface::Landing`.
pub(super) fn render_host_landing(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    frame.render_widget(Block::default().style(theme.surface.base), area);
    let [body, footer] = Layout::vertical([Constraint::Min(8), Constraint::Length(1)]).areas(area);

    let box_rect = centered_rect(body, 66, 15);
    let mut lines: Vec<Line<'static>> = LANDING_LOGO
        .iter()
        .map(|l| Line::styled((*l).to_owned(), theme.accent.primary))
        .collect();
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        "Workspace: shaman (This machine) · Provider: Claude",
        theme.text.subdued,
    ));
    lines.push(Line::raw(""));
    let draft_preview = if state.composer_draft.is_empty() {
        "Type /issues + Enter, or press Ctrl+X I to open Issues…".to_owned()
    } else {
        format!("{}▏", state.composer_draft)
    };
    lines.push(Line::styled(draft_preview, theme.text.primary));

    frame.render_widget(Paragraph::new(lines), box_rect);
    state.record_hit(
        Rect::new(box_rect.x, box_rect.y + 8, box_rect.width, 2),
        ClickAction::OpenIssues,
    );

    frame.render_widget(
        Paragraph::new(Line::styled(
            truncate(
                " Landing · Ctrl+X I issues · /issues · Enter starts session",
                usize::from(footer.width),
            ),
            theme.text.subdued,
        ))
        .style(theme.surface.elevated),
        footer,
    );
}

/// Non-blocking degraded warning/info banner per #1052 (keeps SWR cached list/detail visible).
pub(super) fn render_degraded_banner(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    area: Rect,
    theme: &Theme,
) -> bool {
    match state.scenario {
        DegradedScenario::Normal | DegradedScenario::NotConfigured => false,
        DegradedScenario::RateLimitedSwr => {
            let line = Line::from(vec![
                Span::styled(
                    " ⚠ GitHub rate limit reached — resuming in 4m ",
                    theme.feedback.warning.add_modifier(Modifier::BOLD),
                ),
                Span::styled("· Showing cached data ", theme.text.subdued),
            ]);
            frame.render_widget(Paragraph::new(line).style(theme.surface.elevated), area);
            true
        }
        DegradedScenario::UnauthRemote => {
            let line = Line::from(vec![
                Span::styled(
                    " ℹ GitHub isn't signed in on studio — ",
                    theme.accent.primary.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    truncate(
                        "sign in with gh or add a token in studio's settings (showing local issues)",
                        usize::from(area.width.saturating_sub(38)),
                    ),
                    theme.text.subdued,
                ),
            ]);
            frame.render_widget(Paragraph::new(line).style(theme.surface.elevated), area);
            true
        }
    }
}

/// Actionable empty state when GitHub is not configured on this machine (per #1052).
pub(super) fn render_not_configured(frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
    let card = centered_rect(area, 64, 9);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.border.subdued)
        .title(Span::styled(" GitHub not configured ", theme.text.primary))
        .style(theme.surface.elevated);
    let inner = block.inner(card);
    frame.render_widget(block, card);

    let lines = vec![
        Line::styled(
            "GitHub isn't signed in on this machine.",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
        Line::styled(
            "Open Settings → Integrations (/settings) to add a token,",
            theme.text.subdued,
        ),
        Line::styled(
            "or run `gh auth login` in your terminal and press r to refresh.",
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::styled(
            "Press F4 to switch back to Normal / Rate-limited / Unauth remote.",
            theme.accent.primary,
        ),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Renders the scrollable Issue Reader (body Markdown, OSC-8 `[image: <alt>]` media links,
/// reactions, load-older comments, toggleable 9-kind timeline, comments, and read-only cues).
pub(super) fn render_issue_reader(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
    focused: bool,
    show_compact_meta_strip: bool,
    show_timeline_inline: bool,
) {
    let Some(issue) = state.selected_issue().cloned() else {
        frame.render_widget(
            Paragraph::new(Line::styled(
                " No issues match the current filters. Press f to adjust filters or Esc to clear.",
                theme.text.subdued,
            )),
            area,
        );
        return;
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    // Track interactive lines (line_index -> ClickAction) so scrolling maps clicks accurately!
    let mut row_actions: Vec<(usize, ClickAction)> = Vec::new();

    // Title
    lines.push(Line::from(vec![Span::styled(
        issue.title.clone(),
        theme.text.primary.add_modifier(Modifier::BOLD),
    )]));

    // Subheader metadata line
    let mut meta_spans = vec![
        Span::styled(
            format!(
                "{} {} ",
                state_glyph(issue.state_category),
                issue.state_name
            ),
            state_style(issue.state_category, theme).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "· {} {} · by {} · {}",
                issue.scope, issue.display_key, issue.author, issue.updated_label
            ),
            theme.text.subdued,
        ),
    ];
    if issue.origin != "This machine" {
        meta_spans.push(Span::styled(
            format!("  [{}]", issue.origin),
            theme.accent.primary,
        ));
    }
    if !issue.writable {
        meta_spans.push(Span::styled(
            "  🔒 Read-only · outside local workspaces",
            theme.feedback.warning,
        ));
    }
    lines.push(Line::from(meta_spans));

    // When Aside / Inspector is collapsed (narrow terminal), promote primary CTA + metadata inline
    if show_compact_meta_strip {
        let mut quick = vec![Span::styled(
            "[S] Start a session",
            theme.accent.primary.add_modifier(Modifier::BOLD),
        )];
        quick.push(Span::styled("  [K] Link session", theme.text.primary));
        if issue.writable {
            quick.push(Span::styled(
                "  [s] State  [l] Labels  [a] Assignees  [e] Edit",
                theme.text.subdued,
            ));
        }
        quick.push(Span::styled("  [o] Open on GitHub", theme.text.subdued));
        row_actions.push((lines.len(), ClickAction::StartSessionForSelected));
        lines.push(Line::from(quick));

        let labels_str = if issue.labels.is_empty() {
            "none".to_owned()
        } else {
            issue.labels.join(", ")
        };
        let assignees_str = if issue.assignees.is_empty() {
            "unassigned".to_owned()
        } else {
            issue.assignees.join(", ")
        };
        lines.push(Line::styled(
            format!(
                "Labels: {labels_str}  ·  Assignees: {assignees_str}  ·  PRs: {}  ·  Sessions: {}",
                issue.linked_prs.len(),
                issue.linked_sessions.len()
            ),
            theme.text.subdued,
        ));
    }

    lines.push(Line::styled(
        "─".repeat(usize::from(area.width.saturating_sub(2))),
        theme.border.subdued,
    ));

    // Markdown body rendering (lightweight headings, bullets, code blocks)
    let mut in_code_block = false;
    for raw_line in issue.body.lines() {
        if raw_line.trim_start().starts_with("```") {
            in_code_block = !in_code_block;
            lines.push(Line::styled(
                if in_code_block {
                    "┌─ code ────────────────────────────────"
                } else {
                    "└───────────────────────────────────────"
                },
                theme.border.subdued,
            ));
            continue;
        }
        if in_code_block {
            lines.push(Line::styled(
                format!("│ {raw_line}"),
                Style::default().fg(theme.ansi.normal.cyan),
            ));
        } else if let Some(h) = raw_line.strip_prefix("## ") {
            lines.push(Line::styled(
                h.to_owned(),
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ));
        } else if let Some(b) = raw_line.strip_prefix("- ") {
            lines.push(Line::from(vec![
                Span::styled("• ", theme.accent.primary),
                Span::styled(b.to_owned(), theme.text.primary),
            ]));
        } else {
            lines.push(Line::styled(raw_line.to_owned(), theme.text.primary));
        }
    }

    // OSC-8 Media links (per #1052: never Kitty/Sixel in issue threads — clickable `[image: <alt>]`)
    if !issue.media_links.is_empty() {
        lines.push(Line::raw(""));
        for media in &issue.media_links {
            row_actions.push((lines.len(), ClickAction::OpenMediaLink(media.url.clone())));
            lines.push(Line::from(vec![
                Span::styled(
                    format!("[image: {} ↗]", media.alt),
                    theme.accent.primary.add_modifier(Modifier::UNDERLINED),
                ),
                Span::styled(format!("  ({})", media.size_label), theme.text.subdued),
            ]));
        }
    }

    // Reactions row
    lines.push(Line::raw(""));
    let mut react_spans: Vec<Span<'static>> = Vec::new();
    for r in &issue.reactions {
        let style = if r.viewer_reacted {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.subdued
        };
        react_spans.push(Span::styled(format!("[{} {}] ", r.emoji, r.count), style));
    }
    if issue.writable {
        react_spans.push(Span::styled("[m: +react]", theme.text.subdued));
        row_actions.push((lines.len(), ClickAction::OpenReactionPicker));
    }
    lines.push(Line::from(react_spans));

    // Activity section header + Load older comments + Timeline toggle
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(
            format!("Activity ({} comments", issue.comments.len()),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(", {} events)", issue.timeline.len()),
            theme.text.subdued,
        ),
        Span::styled(
            if show_timeline_inline {
                if state.show_timeline {
                    "   [t: hide timeline]"
                } else {
                    "   [t: show timeline]"
                }
            } else {
                ""
            },
            theme.accent.primary,
        ),
    ]));

    if !issue.older_comments.is_empty() {
        row_actions.push((lines.len(), ClickAction::LoadOlderComments));
        lines.push(Line::styled(
            format!(
                "  ▸ [L] Load {} older comments…",
                issue.older_comments.len()
            ),
            theme.accent.primary.add_modifier(Modifier::BOLD),
        ));
    }

    // 9-kind normalized timeline events
    if show_timeline_inline && state.show_timeline && !issue.timeline.is_empty() {
        lines.push(Line::raw(""));
        for ev in &issue.timeline {
            lines.push(Line::from(vec![
                Span::styled("  · ", theme.border.subdued),
                Span::styled(format!("[{}] ", ev.kind.tag()), theme.text.subdued),
                Span::styled(format!("{} ", ev.actor), theme.text.primary),
                Span::styled(format!("{} ", ev.summary), theme.text.subdued),
                Span::styled(format!("({})", ev.age), theme.text.subdued),
            ]));
        }
    }

    // Comments
    for comment in &issue.comments {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("▎ ", theme.border.subdued),
            Span::styled(
                comment.author.clone(),
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" · {}", comment.created_at), theme.text.subdued),
        ]));
        lines.push(Line::from(vec![
            Span::styled("▎ ", theme.border.subdued),
            Span::styled(comment.body.clone(), theme.text.primary),
        ]));
        if let Some(media) = &comment.media_link {
            row_actions.push((lines.len(), ClickAction::OpenMediaLink(media.url.clone())));
            lines.push(Line::from(vec![
                Span::styled("▎ ", theme.border.subdued),
                Span::styled(
                    format!("[image: {} ↗]", media.alt),
                    theme.accent.primary.add_modifier(Modifier::UNDERLINED),
                ),
                Span::styled(format!(" ({})", media.size_label), theme.text.subdued),
            ]));
        }
        if !comment.reactions.is_empty() {
            let mut cs = vec![Span::styled("▎ ", theme.border.subdued)];
            for r in &comment.reactions {
                cs.push(Span::styled(
                    format!("[{} {}] ", r.emoji, r.count),
                    if r.viewer_reacted {
                        theme.accent.primary
                    } else {
                        theme.text.subdued
                    },
                ));
            }
            lines.push(Line::from(cs));
        }
    }

    // Bottom comment affordance or quiet read-only explanation banner
    lines.push(Line::raw(""));
    if issue.writable {
        row_actions.push((lines.len(), ClickAction::OpenCommentComposer));
        lines.push(Line::from(vec![
            Span::styled(
                " [c] Add comment ",
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ),
            Span::styled("   [e] Edit issue   [o] Open on GitHub", theme.text.subdued),
        ]));
    } else {
        lines.push(Line::styled(
            " 🔒 Read-only · outside local workspaces — clone this repository as a Workspace to comment or edit.",
            theme.feedback.warning,
        ));
    }

    let scroll = state
        .detail_scroll
        .min(lines.len().saturating_sub(3) as u16);
    state.detail_scroll = scroll;

    // Register clickable rows visible in viewport
    for (idx, act) in row_actions {
        if idx >= usize::from(scroll) {
            let rel = (idx - usize::from(scroll)) as u16;
            if rel < area.height {
                state.record_hit(Rect::new(area.x, area.y + rel, area.width, 1), act);
            }
        }
    }

    let indicator_title = if focused {
        format!(" Reader ({} · j/k scroll) ", issue.display_key)
    } else {
        format!(" {} ", issue.display_key)
    };
    let _ = indicator_title;

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
}

/// Renders the Live Issue Inspector (Aside in Variant A, slim Metadata Rail in Variant B,
/// `[2] Details & links` tab in Variant C).
pub(super) fn render_issue_inspector(
    frame: &mut Frame<'_>,
    state: &mut ProtoState,
    area: Rect,
    theme: &Theme,
) {
    let Some(issue) = state.selected_issue().cloned() else {
        return;
    };

    let mut y = area.y;
    let w = area.width;
    let mut put = |frame: &mut Frame<'_>,
                   state: &mut ProtoState,
                   line: Line<'static>,
                   action: Option<ClickAction>| {
        if y < area.bottom() {
            let rect = Rect::new(area.x, y, w, 1);
            if let Some(act) = action {
                state.record_hit(rect, act);
            }
            frame.render_widget(Paragraph::new(line), rect);
            y = y.saturating_add(1);
        }
    };

    // Primary Session CTAs
    put(
        frame,
        state,
        Line::styled(
            " ▶ [S] Start a session ",
            Style::default()
                .bg(theme.ansi.normal.blue)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        ),
        Some(ClickAction::StartSessionForSelected),
    );
    put(
        frame,
        state,
        Line::styled(" ⛓ [K] Link to session…", theme.accent.primary),
        Some(ClickAction::OpenLinkSession),
    );
    put(frame, state, Line::raw(""), None);

    // State section
    let state_hint = if issue.writable {
        if issue.supports_planning_statuses {
            " [s] (planning)"
        } else {
            " [s] (GHES)"
        }
    } else {
        " (read-only)"
    };
    put(
        frame,
        state,
        Line::from(vec![
            Span::styled("State", theme.text.primary.add_modifier(Modifier::BOLD)),
            Span::styled(state_hint, theme.text.subdued),
        ]),
        issue.writable.then_some(ClickAction::OpenStatePicker),
    );
    put(
        frame,
        state,
        Line::from(vec![Span::styled(
            format!(
                " {} {}",
                state_glyph(issue.state_category),
                issue.state_name
            ),
            state_style(issue.state_category, theme),
        )]),
        issue.writable.then_some(ClickAction::OpenStatePicker),
    );
    put(frame, state, Line::raw(""), None);

    // Labels
    put(
        frame,
        state,
        Line::from(vec![
            Span::styled("Labels", theme.text.primary.add_modifier(Modifier::BOLD)),
            Span::styled(if issue.writable { " [l]" } else { "" }, theme.text.subdued),
        ]),
        issue.writable.then_some(ClickAction::OpenLabelPicker),
    );
    let lbl_text = if issue.labels.is_empty() {
        " none".to_owned()
    } else {
        format!(" {}", issue.labels.join(" · "))
    };
    put(
        frame,
        state,
        Line::styled(truncate(&lbl_text, usize::from(w)), theme.text.subdued),
        issue.writable.then_some(ClickAction::OpenLabelPicker),
    );
    put(frame, state, Line::raw(""), None);

    // Assignees
    put(
        frame,
        state,
        Line::from(vec![
            Span::styled("Assignees", theme.text.primary.add_modifier(Modifier::BOLD)),
            Span::styled(if issue.writable { " [a]" } else { "" }, theme.text.subdued),
        ]),
        issue.writable.then_some(ClickAction::OpenAssigneePicker),
    );
    let asg_text = if issue.assignees.is_empty() {
        " unassigned".to_owned()
    } else {
        format!(" @{}", issue.assignees.join(", @"))
    };
    put(
        frame,
        state,
        Line::styled(truncate(&asg_text, usize::from(w)), theme.text.subdued),
        issue.writable.then_some(ClickAction::OpenAssigneePicker),
    );
    put(frame, state, Line::raw(""), None);

    // Linked PRs
    put(
        frame,
        state,
        Line::styled(
            format!("Linked pull requests ({})", issue.linked_prs.len()),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        None,
    );
    if issue.linked_prs.is_empty() {
        put(
            frame,
            state,
            Line::styled(" none", theme.text.subdued),
            None,
        );
    } else {
        for pr in &issue.linked_prs {
            let role = if pr.closes_issue { "closes" } else { "ref" };
            let txt = format!(
                " #{} {} · {} · {}",
                pr.number,
                pr_state_label(pr.state),
                role,
                pr.checks_summary
            );
            put(
                frame,
                state,
                Line::styled(
                    truncate(&txt, usize::from(w)),
                    pr_state_style(pr.state, theme),
                ),
                None,
            );
            put(
                frame,
                state,
                Line::styled(
                    truncate(&format!("   {}", pr.title), usize::from(w)),
                    theme.text.subdued,
                ),
                None,
            );
        }
    }
    put(frame, state, Line::raw(""), None);

    // Linked Sessions
    put(
        frame,
        state,
        Line::styled(
            format!("Linked sessions ({})", issue.linked_sessions.len()),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        None,
    );
    if issue.linked_sessions.is_empty() {
        put(
            frame,
            state,
            Line::styled(" none", theme.text.subdued),
            None,
        );
    } else {
        for sess in &issue.linked_sessions {
            let label = format!(" ↗ {} ({})", sess.title, sess.standing);
            put(
                frame,
                state,
                Line::styled(truncate(&label, usize::from(w)), theme.accent.primary),
                Some(ClickAction::JumpToSession(sess.id.clone())),
            );
            let sub = format!("   {} · {} · [× unlink]", sess.origin, sess.source);
            put(
                frame,
                state,
                Line::styled(truncate(&sub, usize::from(w)), theme.text.subdued),
                Some(ClickAction::UnlinkSession(sess.id.clone())),
            );
        }
    }
    put(frame, state, Line::raw(""), None);

    // Scope metadata
    put(
        frame,
        state,
        Line::styled("Scope", theme.text.primary.add_modifier(Modifier::BOLD)),
        None,
    );
    put(
        frame,
        state,
        Line::styled(
            truncate(&format!(" {}", issue.scope), usize::from(w)),
            theme.text.subdued,
        ),
        None,
    );
    put(
        frame,
        state,
        Line::styled(
            truncate(
                &format!(" {} · {}", issue.tracker_host, issue.origin),
                usize::from(w),
            ),
            theme.text.subdued,
        ),
        None,
    );
    put(
        frame,
        state,
        Line::styled(" [o] Open on GitHub ↗", theme.accent.primary),
        Some(ClickAction::OpenOnGitHub),
    );
}

/// Renders whichever interactive modal/overlay is currently open on top of the active variant.
pub(super) fn render_overlay(frame: &mut Frame<'_>, state: &ProtoState, area: Rect, theme: &Theme) {
    let Some(overlay) = &state.overlay else {
        return;
    };
    match overlay {
        Overlay::Filter { cursor } => render_filter_overlay(frame, state, *cursor, area, theme),
        Overlay::SavedViews { cursor, naming } => {
            render_saved_views_overlay(frame, state, *cursor, naming.as_ref(), area, theme);
        }
        Overlay::StatePicker { cursor } => {
            render_state_picker(frame, state, *cursor, area, theme);
        }
        Overlay::LabelPicker { cursor } => {
            render_label_picker(frame, state, *cursor, area, theme);
        }
        Overlay::AssigneePicker { cursor } => {
            render_assignee_picker(frame, state, *cursor, area, theme);
        }
        Overlay::LinkSession { cursor } => {
            render_link_session_picker(frame, state, *cursor, area, theme);
        }
        Overlay::ReactionPicker { cursor } => {
            render_reaction_picker(frame, state, *cursor, area, theme);
        }
        Overlay::EditIssue {
            title,
            body,
            editing_body,
        } => render_edit_issue(frame, title, body, *editing_body, area, theme),
        Overlay::CommentComposer { draft } => render_comment_composer(frame, draft, area, theme),
        Overlay::CreateIssue(create) => render_create_issue(frame, state, create, area, theme),
        Overlay::StartSession(start) => render_start_session(frame, state, start, area, theme),
        Overlay::Help => render_help_overlay(frame, state, area, theme),
    }
}

fn modal_box(
    frame: &mut Frame<'_>,
    area: Rect,
    w: u16,
    h: u16,
    title: &str,
    theme: &Theme,
) -> Rect {
    let rect = centered_rect(area, w, h);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.accent.primary)
        .title(Span::styled(
            format!(" {title} "),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ))
        .style(theme.surface.overlay);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

fn render_filter_overlay(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    area: Rect,
    theme: &Theme,
) {
    let inner = modal_box(frame, area, 62, 18, "Filters & workspaces", theme);
    let mut rows: Vec<(String, String)> = vec![
        ("State".to_owned(), state.state_filter.label().to_owned()),
        (
            "Involvement".to_owned(),
            state.involvement_filter.label().to_owned(),
        ),
        ("Origin".to_owned(), state.origin_filter.label().to_owned()),
        (
            "Label".to_owned(),
            state
                .label_filter
                .clone()
                .unwrap_or_else(|| "Any".to_owned()),
        ),
        (
            "Assignee".to_owned(),
            state
                .assignee_filter
                .clone()
                .unwrap_or_else(|| "Any".to_owned()),
        ),
        ("Sort".to_owned(), state.sort_order.label().to_owned()),
    ];
    for ws in &state.workspaces {
        let hidden = state.hide_workspaces.iter().any(|h| h == &ws.id);
        rows.push((
            format!("Workspace: {} ({})", ws.name, ws.origin),
            if hidden {
                "Hidden (excluded)".to_owned()
            } else {
                "Shown".to_owned()
            },
        ));
    }

    let mut lines = vec![Line::styled(
        "↑/↓ move · Enter/Space cycle or toggle · c clear all · Esc close",
        theme.text.subdued,
    )];
    lines.push(Line::raw(""));
    for (idx, (k, v)) in rows.into_iter().enumerate() {
        let sel = idx == cursor;
        let marker = if sel { "▸ " } else { "  " };
        let st = if sel {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{marker}{k:<30} "), st),
            Span::styled(v, if sel { st } else { theme.text.subdued }),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_saved_views_overlay(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    naming: Option<&super::state::SavedViewEditMode>,
    area: Rect,
    theme: &Theme,
) {
    let inner = modal_box(frame, area, 60, 17, "Views & Saved Views", theme);
    let mut lines = Vec::new();
    if let Some(edit) = naming {
        let heading = if edit.editing_id.is_some() {
            "Rename saved view:"
        } else {
            "Save current filters as view:"
        };
        lines.push(Line::styled(
            heading,
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("Name: ", theme.text.subdued),
            Span::styled(format!("{}▏", edit.name), theme.accent.primary),
        ]));
        lines.push(Line::raw(""));
        lines.push(Line::styled("Enter save · Esc cancel", theme.text.subdued));
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }

    lines.push(Line::styled(
        "↑/↓ move · Enter apply · n save current · r rename · d delete · Esc close",
        theme.text.subdued,
    ));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        "Built-in presets (not persisted)",
        theme.text.subdued,
    ));
    let mut idx = 0;
    for preset in BuiltInPreset::ALL {
        let sel = idx == cursor;
        let active = state.active_view == ActiveView::BuiltIn(preset);
        let mark = if sel { "▸ " } else { "  " };
        let check = if active { "● " } else { "  " };
        lines.push(Line::styled(
            format!("{mark}{check}{}", preset.label()),
            if sel {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            },
        ));
        idx += 1;
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        "Saved views (persisted in SQLite issue_saved_views)",
        theme.text.subdued,
    ));
    for sv in &state.saved_views {
        let sel = idx == cursor;
        let active = state.active_view == ActiveView::Saved(sv.id.clone());
        let mark = if sel { "▸ " } else { "  " };
        let check = if active { "● " } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(
                format!("{mark}{check}{}", sv.name),
                if sel {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                } else {
                    theme.text.primary
                },
            ),
            Span::styled(
                format!("  ({} · {})", sv.state.label(), sv.origin.label()),
                theme.text.subdued,
            ),
        ]));
        idx += 1;
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_state_picker(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    area: Rect,
    theme: &Theme,
) {
    let Some(issue) = state.selected_issue() else {
        return;
    };
    let options = states_for_issue(issue.supports_planning_statuses);
    let title = if issue.supports_planning_statuses {
        "Change state (github.com planningStatuses)"
    } else {
        "Change state (GHES standard Open/Closed)"
    };
    let inner = modal_box(frame, area, 52, (options.len() as u16) + 6, title, theme);
    let mut lines = vec![Line::styled(
        "↑/↓ select · Enter apply · Esc cancel",
        theme.text.subdued,
    )];
    lines.push(Line::raw(""));
    for (idx, opt) in options.iter().enumerate() {
        let sel = idx == cursor;
        let cur = opt.name == issue.state_name;
        let tag = if opt.is_planning_status {
            "  planning"
        } else {
            "  standard"
        };
        lines.push(Line::from(vec![
            Span::styled(
                if sel { "▸ " } else { "  " },
                if sel {
                    theme.accent.primary
                } else {
                    theme.text.subdued
                },
            ),
            Span::styled(
                format!("{} {} ", state_glyph(opt.category), opt.name),
                if sel {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                } else {
                    state_style(opt.category, theme)
                },
            ),
            Span::styled(if cur { "(current)" } else { tag }, theme.text.subdued),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_label_picker(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    area: Rect,
    theme: &Theme,
) {
    let Some(issue) = state.selected_issue() else {
        return;
    };
    let inner = modal_box(
        frame,
        area,
        46,
        (ALL_LABELS.len() as u16) + 6,
        "Labels",
        theme,
    );
    let mut lines = vec![Line::styled(
        "↑/↓ move · Space/Enter toggle · Esc done",
        theme.text.subdued,
    )];
    lines.push(Line::raw(""));
    for (idx, lbl) in ALL_LABELS.iter().enumerate() {
        let sel = idx == cursor;
        let on = issue.labels.iter().any(|l| l == lbl);
        lines.push(Line::styled(
            format!(
                "{} [{}] {}",
                if sel { "▸" } else { " " },
                if on { "x" } else { " " },
                lbl
            ),
            if sel {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_assignee_picker(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    area: Rect,
    theme: &Theme,
) {
    let Some(issue) = state.selected_issue() else {
        return;
    };
    let inner = modal_box(
        frame,
        area,
        46,
        (ALL_ASSIGNEES.len() as u16) + 6,
        "Assignees",
        theme,
    );
    let mut lines = vec![Line::styled(
        "↑/↓ move · Space/Enter toggle · Esc done",
        theme.text.subdued,
    )];
    lines.push(Line::raw(""));
    for (idx, who) in ALL_ASSIGNEES.iter().enumerate() {
        let sel = idx == cursor;
        let on = issue.assignees.iter().any(|a| a == who);
        lines.push(Line::styled(
            format!(
                "{} [{}] @{}",
                if sel { "▸" } else { " " },
                if on { "x" } else { " " },
                who
            ),
            if sel {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_link_session_picker(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    area: Rect,
    theme: &Theme,
) {
    let Some(issue) = state.selected_issue() else {
        return;
    };
    let inner = modal_box(
        frame,
        area,
        58,
        (state.sessions.len() as u16) + 7,
        "Link to existing session",
        theme,
    );
    let mut lines = vec![Line::styled(
        "Top-level sessions · Space/Enter toggle link · Esc done",
        theme.text.subdued,
    )];
    lines.push(Line::raw(""));
    for (idx, sess) in state.sessions.iter().enumerate() {
        let sel = idx == cursor;
        let linked = issue.linked_sessions.iter().any(|l| l.id == sess.id);
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "{} [{}] {} ",
                    if sel { "▸" } else { " " },
                    if linked { "x" } else { " " },
                    sess.title
                ),
                if sel {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                } else {
                    theme.text.primary
                },
            ),
            Span::styled(
                format!("({} · {})", sess.origin, sess.standing),
                theme.text.subdued,
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_reaction_picker(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    cursor: usize,
    area: Rect,
    theme: &Theme,
) {
    let choices = ["👍", "🚀", "👀", "❤️", "🎉", "🔥"];
    let inner = modal_box(frame, area, 40, 11, "Toggle reaction", theme);
    let issue = state.selected_issue();
    let mut lines = vec![Line::styled(
        "↑/↓ select · Enter toggle · Esc close",
        theme.text.subdued,
    )];
    lines.push(Line::raw(""));
    for (idx, emoji) in choices.iter().enumerate() {
        let sel = idx == cursor;
        let active = issue
            .and_then(|i| i.reactions.iter().find(|r| r.emoji == *emoji))
            .is_some_and(|r| r.viewer_reacted);
        lines.push(Line::styled(
            format!(
                "{} {}  {}",
                if sel { "▸" } else { " " },
                emoji,
                if active { "(reacted)" } else { "" }
            ),
            if sel {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_edit_issue(
    frame: &mut Frame<'_>,
    title: &str,
    body: &str,
    editing_body: bool,
    area: Rect,
    theme: &Theme,
) {
    let inner = modal_box(frame, area, 72, 18, "Edit issue", theme);
    let mut lines = vec![
        Line::styled(
            "Tab switch Title/Body · Ctrl+S save · Esc cancel",
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::styled(
            if !editing_body {
                "▸ Title"
            } else {
                "  Title"
            },
            if !editing_body {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.subdued
            },
        ),
        Line::styled(
            format!("  {}{}", title, if !editing_body { "▏" } else { "" }),
            theme.text.primary,
        ),
        Line::raw(""),
        Line::styled(
            if editing_body {
                "▸ Body (Markdown)"
            } else {
                "  Body (Markdown)"
            },
            if editing_body {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.subdued
            },
        ),
    ];
    for bl in body.lines().take(8) {
        lines.push(Line::styled(format!("  {bl}"), theme.text.primary));
    }
    if editing_body {
        lines.push(Line::styled("  ▏", theme.accent.primary));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_comment_composer(frame: &mut Frame<'_>, draft: &str, area: Rect, theme: &Theme) {
    let inner = modal_box(frame, area, 68, 12, "Add comment (Markdown)", theme);
    let lines = vec![
        Line::styled(
            "Type comment · Enter submit · Esc cancel",
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::styled(format!("{draft}▏"), theme.text.primary),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_create_issue(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    create: &CreateIssueState,
    area: Rect,
    theme: &Theme,
) {
    if create.step_picker {
        let inner = modal_box(
            frame,
            area,
            70,
            19,
            "New issue — Step 1/2: Scope & .github/ISSUE_TEMPLATE",
            theme,
        );
        let mut lines = vec![
            Line::styled(
                "Tab/w cycle target Workspace · ↑/↓ pick template · Enter continue · Esc cancel",
                theme.text.subdued,
            ),
            Line::raw(""),
            Line::styled(
                "Target workspace / scope:",
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
        ];
        for (i, ws) in state.workspaces.iter().enumerate() {
            let sel = i == create.workspace_idx;
            let suffix = if !ws.has_issues_enabled {
                "  [Issues disabled on fork]"
            } else {
                ""
            };
            let st = if !ws.has_issues_enabled {
                theme.text.subdued
            } else if sel {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            };
            lines.push(Line::styled(
                format!(
                    " {} {} ({} · {}){}",
                    if sel { "●" } else { "○" },
                    ws.name,
                    ws.scope,
                    ws.origin,
                    suffix
                ),
                st,
            ));
        }

        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "Discovered templates (.github/ISSUE_TEMPLATE):",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        for (i, tpl) in state.templates.iter().enumerate() {
            let sel = i == create.template_idx;
            let badge = match tpl.kind {
                TemplateKind::YamlForm => "[YAML form]",
                TemplateKind::Markdown => "[Markdown]",
                TemplateKind::ExternalContactLink => "[contact_links ↗]",
                TemplateKind::Blank => "[Blank]",
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{} {} ", if sel { "▸" } else { " " }, tpl.name),
                    if sel {
                        theme.accent.primary.add_modifier(Modifier::BOLD)
                    } else {
                        theme.text.primary
                    },
                ),
                Span::styled(badge, theme.text.subdued),
            ]));
            lines.push(Line::styled(
                format!("   {}", tpl.description),
                theme.text.subdued,
            ));
        }
        if let Some(notice) = &create.external_notice {
            lines.push(Line::raw(""));
            lines.push(Line::styled(notice.clone(), theme.feedback.success));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    } else {
        let ws = &state.workspaces[create.workspace_idx];
        let inner = modal_box(
            frame,
            area,
            72,
            19,
            &format!(
                "New issue — Step 2/2: {} ({})",
                ws.scope, create.chosen_template
            ),
            theme,
        );
        let mut lines = vec![
            Line::styled(
                "Tab next field · Space toggle auto-link · Ctrl+S create · Esc back",
                theme.text.subdued,
            ),
            Line::raw(""),
            Line::styled(
                format!(
                    "{} Title: {}{}",
                    if create.field_cursor == 0 { "▸" } else { " " },
                    create.title,
                    if create.field_cursor == 0 { "▏" } else { "" }
                ),
                if create.field_cursor == 0 {
                    theme.accent.primary
                } else {
                    theme.text.primary
                },
            ),
            Line::raw(""),
            Line::styled(
                format!(
                    "{} Body (Markdown):",
                    if create.field_cursor == 1 { "▸" } else { " " }
                ),
                if create.field_cursor == 1 {
                    theme.accent.primary
                } else {
                    theme.text.subdued
                },
            ),
        ];
        for bl in create.body.lines().take(6) {
            lines.push(Line::styled(format!("   {bl}"), theme.text.primary));
        }
        if create.field_cursor == 1 {
            lines.push(Line::styled("   ▏", theme.accent.primary));
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            format!(
                "  Labels: {}   ·   Assignees: @{}",
                if create.labels.is_empty() {
                    "none".to_owned()
                } else {
                    create.labels.join(", ")
                },
                create.assignees.join(", @")
            ),
            theme.text.subdued,
        ));
        lines.push(Line::styled(
            format!(
                "{} [{}] Auto-link to active session ({}) (source: created)",
                if create.field_cursor == 2 { "▸" } else { " " },
                if create.auto_link_active_session {
                    "x"
                } else {
                    " "
                },
                state.active_session_title
            ),
            if create.field_cursor == 2 {
                theme.accent.primary.add_modifier(Modifier::BOLD)
            } else {
                theme.text.primary
            },
        ));
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }
}

/// Clean pre-populated Landing handoff per #1060 & #1048 (explicitly omits any first-turn
/// context-preamble explanatory box — the server injects the 8 KiB preamble silently).
fn render_start_session(
    frame: &mut Frame<'_>,
    state: &ProtoState,
    start: &StartSessionState,
    area: Rect,
    theme: &Theme,
) {
    let inner = modal_box(
        frame,
        area,
        68,
        16,
        "Start a session (pre-populated Landing)",
        theme,
    );
    let mut lines = vec![
        Line::styled(
            "Tab move · Space toggle worktree / cycle workspace · Enter start · Esc cancel",
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::from(vec![
            Span::styled("Attached issue: ", theme.text.subdued),
            Span::styled(
                format!(
                    " {} · {} ",
                    start.issue_key,
                    truncate(&start.issue_title, 40)
                ),
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::raw(""),
    ];

    if let Some(ws) = &start.resolved_workspace {
        lines.push(Line::from(vec![
            Span::styled("  Workspace: ", theme.text.subdued),
            Span::styled(ws.clone(), theme.text.primary),
        ]));
    } else {
        let ws = &state.workspaces[start.workspace_picker_idx];
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "{} Workspace (uncloned scope — pick one): ",
                    if start.cursor == 0 { "▸" } else { " " }
                ),
                theme.feedback.warning,
            ),
            Span::styled(
                format!("{} ({})", ws.name, ws.origin),
                theme.accent.primary.add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    let wt_focused = (start.resolved_workspace.is_some() && start.cursor == 0)
        || (start.resolved_workspace.is_none() && start.cursor == 1);
    lines.push(Line::styled(
        format!(
            "{} [{}] New managed worktree",
            if wt_focused { "▸" } else { " " },
            if start.new_managed_worktree { "x" } else { " " }
        ),
        if wt_focused {
            theme.accent.primary.add_modifier(Modifier::BOLD)
        } else {
            theme.text.primary
        },
    ));

    let prompt_focused = (start.resolved_workspace.is_some() && start.cursor == 1)
        || (start.resolved_workspace.is_none() && start.cursor == 2);
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        format!(
            "{} Prompt (optional):",
            if prompt_focused { "▸" } else { " " }
        ),
        if prompt_focused {
            theme.accent.primary
        } else {
            theme.text.subdued
        },
    ));
    let prompt_display = if start.prompt.is_empty() {
        format!(
            "  Work on {}: {} (default)",
            start.issue_key,
            truncate(&start.issue_title, 36)
        )
    } else {
        format!("  {}▏", start.prompt)
    };
    lines.push(Line::styled(
        prompt_display,
        if start.prompt.is_empty() {
            theme.text.subdued
        } else {
            theme.text.primary
        },
    ));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_help_overlay(frame: &mut Frame<'_>, state: &ProtoState, area: Rect, theme: &Theme) {
    let inner = modal_box(
        frame,
        area,
        70,
        21,
        &format!("Keybindings — {}", state.variant.label()),
        theme,
    );
    let lines = vec![
        Line::styled(state.variant.short_desc(), theme.accent.primary),
        Line::raw(""),
        Line::styled(
            "Entry & navigation",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            "  Ctrl+X I / /issues  Toggle Issues browser ↔ Session",
            theme.text.subdued,
        ),
        Line::styled(
            "  Esc                 Back (Detail → Inbox → Session) or close modal",
            theme.text.subdued,
        ),
        Line::styled(
            "  Tab / h / l         Move focus between panes (Variant A/C)",
            theme.text.subdued,
        ),
        Line::styled(
            "  j / k or ↑ / ↓      Move selection or scroll Reader",
            theme.text.subdued,
        ),
        Line::styled(
            "  Enter               Drill into detail (Variant B & narrow A/C)",
            theme.text.subdued,
        ),
        Line::styled(
            "  W / i               Variant B: toggle wide split / metadata rail",
            theme.text.subdued,
        ),
        Line::styled(
            "  1 / 2 / 3           Variant C: switch Thread / Details / Timeline tab",
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::styled(
            "Search, views & filters",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            "  /                   Search issues (Enter confirm, Esc clear)",
            theme.text.subdued,
        ),
        Line::styled(
            "  [ / ]               Cycle Built-in presets & Saved Views",
            theme.text.subdued,
        ),
        Line::styled(
            "  v / f / O           Saved Views modal · Filters modal · Cycle Origin",
            theme.text.subdued,
        ),
        Line::styled(
            "  L / r               Load more pagination · Refresh",
            theme.text.subdued,
        ),
        Line::raw(""),
        Line::styled(
            "Issue actions & Session handoff",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        Line::styled(
            "  n  New issue (.github/ISSUE_TEMPLATE)   S  Start a session   K  Link session",
            theme.text.subdued,
        ),
        Line::styled(
            "  s  State   l  Labels   a  Assignees   e  Edit   c  Comment   m  React   t  Timeline   g  Open media link",
            theme.text.subdued,
        ),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}
