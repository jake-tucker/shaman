//! Shared rendering primitives, issue detail view, interactive pickers, creation/session modals,
//! private media `ImageZoom` lightbox, and floating variant switcher for the #1060 prototype.

use rune::{Color, Cursor, El, ScrollSpec, TextStyle, col, el, icon, row, text, text_input};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Markdown, Switch,
};

use crate::theme::Styles;
use crate::window::Window;

use super::{
    DegradedScenario, DetailPopover, EDIT_ICON, EXTERNAL_ICON, IMAGE_ICON, ISSUES_ICON,
    IssuesVariant, LINK_ICON, LOCK_ICON, MockEventKind, MockInlineMedia, MockIssue, MockPrState,
    MockReaction, PLAY_ICON, PR_ICON, StateCategory, TAG_ICON, TemplateKind,
};

/// Color for an issue state category using only `kit.c` semantic roles.
pub(crate) fn state_color(category: StateCategory, kit: &Kit) -> Color {
    match category {
        StateCategory::Open => kit.c.success.icon,
        StateCategory::InProgress => kit.c.info.icon,
        StateCategory::Closed => kit.c.text_muted,
    }
}

/// Compact pill showing an issue's state (`Open`, `In progress`, `Ready`, `Completed`, etc.).
pub(crate) fn state_pill(name: &str, category: StateCategory, kit: &Kit) -> El {
    let (bg, fg, border) = match category {
        StateCategory::Open => (kit.c.success.bg, kit.c.success.fg, kit.c.success.border),
        StateCategory::InProgress => (kit.c.info.bg, kit.c.info.fg, kit.c.info.border),
        StateCategory::Closed => (kit.c.layer_02, kit.c.text_muted, kit.c.border_base),
    };
    row()
        .px(7.0)
        .py(2.0)
        .gap(5.0)
        .center_y()
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .child(
            el().size(6.0, 6.0)
                .radius(999.0)
                .fill(state_color(category, kit)),
        )
        .child(text(name.to_owned()).font(kit.ty.small_medium).color(fg))
}

/// Compact pill for a GitHub label using `styles.charts.series_color`.
pub(crate) fn label_chip(name: &str, color_idx: usize, styles: &Styles) -> El {
    let kit = &styles.kit;
    let dot = styles.charts.series_color(color_idx);
    row()
        .px(6.0)
        .py(1.5)
        .gap(4.0)
        .center_y()
        .radius(999.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .child(el().size(6.0, 6.0).radius(999.0).fill(dot))
        .child(
            text(name.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

/// Compact badge showing the Remote origin when an issue comes from a paired Remote (`studio`).
pub(crate) fn origin_badge(origin: &str, kit: &Kit) -> Option<El> {
    if origin == "This machine" {
        return None;
    }
    Some(
        row()
            .px(5.0)
            .py(1.0)
            .radius(4.0)
            .fill(kit.c.layer_02)
            .border(1.0, kit.c.border_base)
            .child(
                text(origin.to_owned())
                    .font(kit.ty.small)
                    .color(kit.c.text_muted),
            ),
    )
}

/// Quiet `"Read-only · outside local workspaces"` badge (per #1052).
pub(crate) fn read_only_badge(kit: &Kit) -> El {
    row()
        .key("proto-readonly-badge")
        .px(7.0)
        .py(2.0)
        .gap(4.0)
        .center_y()
        .radius(999.0)
        .fill(kit.c.layer_02)
        .border(1.0, kit.c.border_base)
        .child(icon(&LOCK_ICON, 11.0).color(kit.c.text_muted))
        .child(
            text("Read-only · outside local workspaces")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

/// Non-blocking degraded/rate-limit/unauth-remote banner (per #1052 centralized guidance).
pub(crate) fn degraded_banner(window: &Window, kit: &Kit) -> Option<El> {
    match window.issues_proto.scenario {
        DegradedScenario::Normal => None,
        DegradedScenario::RateLimitedSwr => Some(
            row()
                .key("proto-rate-limit-banner")
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .radius(6.0)
                .fill(kit.c.warning.bg)
                .border(1.0, kit.c.warning.border)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            text("GitHub rate limit reached — resuming in 4m")
                                .font(kit.ty.small_medium)
                                .color(kit.c.warning.fg)
                                .truncate(),
                        )
                        .child(
                            row()
                                .px(6.0)
                                .py(1.0)
                                .radius(999.0)
                                .fill(kit.c.layer_01)
                                .border(1.0, kit.c.warning.border)
                                .child(
                                    text("Showing cached data")
                                        .font(kit.ty.small)
                                        .color(kit.c.warning.fg),
                                ),
                        ),
                )
                .child(
                    Button::new("Dismiss")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.scenario = DegradedScenario::Normal;
                        })
                        .build(kit),
                ),
        ),
        DegradedScenario::UnauthRemote => Some(
            row()
                .key("proto-unauth-remote-banner")
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .radius(6.0)
                .fill(kit.c.info.bg)
                .border(1.0, kit.c.info.border)
                .child(
                    text("GitHub isn't signed in on studio — sign in with gh or add a token in studio's settings")
                        .font(kit.ty.small)
                        .color(kit.c.info.fg)
                        .min_w(0.0)
                        .grow(1.0),
                )
                .child(
                    Button::new("Retry")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.scenario = DegradedScenario::Normal;
                        })
                        .build(kit),
                ),
        ),
    }
}

/// Interactive Issue Detail panel shared across variants.
///
/// - When `inline_metadata == true` (Variants A & D), renders State/Labels/Assignees/Linked PRs/
///   Linked Sessions controls inline above the body so the detail panel is self-contained.
/// - When `inline_metadata == false` (Variants B & C), keeps the reading column calm and wide
///   because Shaman's native right `Aside` pane hosts the live inspector.
pub(crate) fn issue_detail_view(
    window: &Window,
    styles: &Styles,
    inline_metadata: bool,
    back_label: Option<&'static str>,
    on_back: Option<fn(&mut Window)>,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let Some(issue) = window.issues_proto.selected_issue() else {
        return col()
            .w_full()
            .h_full()
            .center()
            .gap(6.0)
            .child(icon(&ISSUES_ICON, 24.0).color(c.icon_muted))
            .child(
                text("Select an issue to inspect")
                    .font(kit.ty.ui_medium)
                    .color(c.text_muted),
            );
    };

    let issue_id = issue.id.clone();
    let writable = issue.writable;

    // Top action bar (back crumb if present + key/scope + primary actions)
    let mut header_left = row().gap(8.0).center_y().min_w(0.0).grow(1.0);
    if let (Some(lbl), Some(cb)) = (back_label, on_back) {
        header_left = header_left.child(
            Button::new(lbl)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(cb)
                .build(kit)
                .key("proto-detail-back"),
        );
    }
    header_left = header_left
        .child(
            text(format!("{} · {}", issue.scope, issue.display_key))
                .font(kit.ty.small_medium)
                .color(c.text_muted)
                .truncate(),
        )
        .child(state_pill(&issue.state_name, issue.state_category, kit));
    if let Some(badge) = origin_badge(&issue.origin, kit) {
        header_left = header_left.child(badge);
    }
    if !writable {
        header_left = header_left.child(read_only_badge(kit));
    }

    let start_id = issue_id.clone();
    let mut header_actions = row().gap(6.0).center_y();
    let show_start_in_header = inline_metadata || !window.panes.aside.is_open();
    if show_start_in_header {
        if inline_metadata && window.issues_proto.variant == IssuesVariant::OverlaySheet {
            let link_active = issue.linked_sessions.iter().any(|s| s.id == "sess-1");
            header_actions = header_actions.child(
                Button::new(if link_active {
                    "Linked to session"
                } else {
                    "Link to current session"
                })
                .variant(if link_active {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::Outline
                })
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.issues_proto.toggle_link_session("sess-1");
                })
                .build(kit)
                .key("proto-link-current-session"),
            );
        }
        header_actions = header_actions.child(
            Button::new("Start a session")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .label_with(|font, ink| {
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(icon(&PLAY_ICON, 11.0).color(ink))
                        .child(text("Start a session").font(font).color(ink))
                })
                .on_press(move |w: &mut Window| {
                    w.issues_proto.open_start_session(&start_id);
                })
                .build(kit)
                .key("proto-detail-start-session"),
        );
    }
    if writable && !window.issues_proto.editing {
        header_actions = header_actions.child(
            IconButton::new(&EDIT_ICON)
                .variant(IconButtonVariant::GhostMuted)
                .label("Edit issue")
                .on_press(|w: &mut Window| {
                    w.issues_proto.begin_edit();
                })
                .build(kit)
                .key("proto-detail-edit")
                .help("Edit title & body"),
        );
    }
    header_actions = header_actions.child(
        IconButton::new(&EXTERNAL_ICON)
            .variant(IconButtonVariant::GhostMuted)
            .label("Open on GitHub")
            .on_press(|w: &mut Window| {
                w.issues_proto.status_toast = Some("Opened issue URL in system browser".into());
            })
            .build(kit)
            .key("proto-detail-external")
            .help("Open on GitHub"),
    );

    let top_bar = row()
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .justify_between()
        .wrap()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(header_left)
        .child(header_actions);

    let mut content = col().w_full().px(20.0).py(16.0).gap(14.0);

    if let Some(toast) = &window.issues_proto.status_toast {
        content = content.child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .radius(6.0)
                .fill(c.info.bg)
                .border(1.0, c.info.border)
                .justify_between()
                .center_y()
                .child(text(toast.clone()).font(kit.ty.small).color(c.info.fg))
                .child(
                    Button::new("×")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Mini)
                        .on_press(|w: &mut Window| {
                            w.issues_proto.status_toast = None;
                        })
                        .build(kit),
                ),
        );
    }

    // Title + author meta OR inline Edit form
    if window.issues_proto.editing {
        content = content.child(
            col()
                .key("proto-edit-form")
                .w_full()
                .gap(8.0)
                .padding(12.0)
                .radius(8.0)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text("Editing issue")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    text_input(&window.issues_proto.edit_title, kit.ty.ui_medium)
                        .key("proto-edit-title")
                        .w_full()
                        .px(10.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(c.bg_base)
                        .border(1.0, c.border_base)
                        .on_edit(|w: &mut Window| &mut w.issues_proto.edit_title),
                )
                .child(
                    text_input(&window.issues_proto.edit_body, kit.ty.body)
                        .key("proto-edit-body")
                        .color(c.text_base)
                        .caret(c.text_base, kit.selection())
                        .w_full()
                        .min_h(110.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(6.0)
                        .fill(c.bg_base)
                        .border(1.0, c.border_base)
                        .on_edit(|w: &mut Window| &mut w.issues_proto.edit_body),
                )
                .child(
                    row()
                        .gap(8.0)
                        .justify_end()
                        .child(
                            Button::new("Cancel")
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .on_press(|w: &mut Window| {
                                    w.issues_proto.editing = false;
                                })
                                .build(kit),
                        )
                        .child(
                            Button::new("Save changes")
                                .variant(ButtonVariant::Contrast)
                                .control_size(ControlSize::Small)
                                .on_press(|w: &mut Window| {
                                    w.issues_proto.save_edit();
                                })
                                .build(kit),
                        ),
                ),
        );
    } else {
        let title_font = TextStyle {
            size: 16.0,
            line_height: 22.0,
            ..kit.ty.ui_medium
        };
        content = content.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(issue.title.clone())
                        .key("proto-detail-title")
                        .font(title_font)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "Opened by @{} · updated {} · {} comments · {}",
                        issue.author,
                        issue.updated_label,
                        issue.comments.len() + issue.older_comments.len(),
                        issue.tracker_host,
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                ),
        );
    }

    // Inline metadata bar (for Variants A and D)
    if inline_metadata {
        content = content.child(inline_metadata_panel(window, issue, styles));
    }

    // Issue Markdown body
    let body_md = Markdown::new(&issue.body)
        .style(styles.markdown.clone())
        .selectable(true)
        .build(kit);

    let mut body_card = col()
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(8.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(body_md);

    // Inline private GitHub screenshot card (click opens ImageZoom lightbox)
    if let Some(media) = &issue.inline_media {
        body_card = body_card.child(inline_media_card(media, &issue.display_key, styles));
    }

    // Reactions row on issue body
    body_card = body_card.child(reactions_bar(&issue.reactions, writable, None, kit));

    content = content.child(body_card);

    // Activity section (comments + load-older + 9-kind timeline toggle)
    let mut activity_head = row().w_full().center_y().justify_between().child(
        text(format!(
            "Activity · {} comments, {} events",
            issue.comments.len() + issue.older_comments.len(),
            issue.timeline.len()
        ))
        .font(kit.ty.small_medium)
        .color(c.text_muted),
    );
    activity_head = activity_head.child(
        Button::new(if window.issues_proto.show_timeline {
            "Hide timeline events"
        } else {
            "Show timeline events"
        })
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Mini)
        .on_press(|w: &mut Window| {
            w.issues_proto.show_timeline = !w.issues_proto.show_timeline;
        })
        .build(kit),
    );
    content = content.child(activity_head);

    if !issue.older_comments.is_empty() {
        let count = issue.older_comments.len();
        content = content.child(
            Button::new(format!("Load {count} older comments"))
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.issues_proto.load_older_comments();
                })
                .build(kit)
                .key("proto-load-older-comments"),
        );
    }

    if window.issues_proto.show_timeline && !issue.timeline.is_empty() {
        let mut tl = col().w_full().gap(4.0).pl(6.0);
        for ev in &issue.timeline {
            let dot_color = match ev.kind {
                MockEventKind::Closed => c.danger.icon,
                MockEventKind::Reopened => c.success.icon,
                MockEventKind::StateChanged => c.info.icon,
                MockEventKind::Referenced => styles.charts.series_color(4),
                _ => c.text_faint,
            };
            tl = tl.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .py(2.0)
                    .child(el().size(6.0, 6.0).radius(999.0).fill(dot_color))
                    .child(
                        row()
                            .px(5.0)
                            .py(0.5)
                            .radius(4.0)
                            .fill(c.layer_02)
                            .child(text(ev.kind.tag()).font(kit.ty.small).color(c.text_faint)),
                    )
                    .child(
                        text(format!("@{} {}", ev.actor, ev.summary))
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .min_w(0.0)
                            .grow(1.0),
                    )
                    .child(text(ev.when.clone()).font(kit.ty.small).color(c.text_faint)),
            );
        }
        content = content.child(tl);
    }

    for comment in &issue.comments {
        let cid = comment.id.clone();
        content = content.child(
            col()
                .w_full()
                .gap(8.0)
                .padding(12.0)
                .radius(8.0)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text(format!("@{}", comment.author))
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                        )
                        .child(
                            text(comment.created_at.clone())
                                .font(kit.ty.small)
                                .color(c.text_faint),
                        ),
                )
                .child(
                    Markdown::new(&comment.body)
                        .style(styles.markdown.clone())
                        .selectable(true)
                        .build(kit),
                )
                .child(reactions_bar(&comment.reactions, writable, Some(cid), kit)),
        );
    }

    // Comment composer (or read-only explanation)
    if writable {
        content = content.child(
            col()
                .w_full()
                .gap(8.0)
                .padding(10.0)
                .radius(8.0)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text_input(&window.issues_proto.comment_draft, kit.ty.body)
                        .key("proto-comment-input")
                        .label("Add a comment")
                        .color(c.text_base)
                        .caret(c.text_base, kit.selection())
                        .placeholder("Add a comment (Markdown supported)…", c.text_faint)
                        .w_full()
                        .min_h(56.0)
                        .px(8.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(c.bg_base)
                        .border(1.0, c.border_muted)
                        .on_edit(|w: &mut Window| &mut w.issues_proto.comment_draft),
                )
                .child(
                    row().w_full().justify_end().child(
                        Button::new("Comment")
                            .variant(ButtonVariant::Contrast)
                            .control_size(ControlSize::Small)
                            .disabled(window.issues_proto.comment_draft.text.trim().is_empty())
                            .on_press(|w: &mut Window| {
                                w.issues_proto.submit_comment();
                            })
                            .build(kit)
                            .key("proto-comment-submit"),
                    ),
                ),
        );
    } else {
        content = content.child(
            row()
                .w_full()
                .px(12.0)
                .py(10.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .child(icon(&LOCK_ICON, 13.0).color(c.text_muted))
                .child(
                    text("Read-only issue outside local workspaces — commenting, state changes, labels, assignees, and reactions are disabled.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .min_w(0.0)
                        .grow(1.0),
                ),
        );
    }

    // Bottom breathing room so floating switcher never obscures the comment button
    content = content.pb(56.0);

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .child(top_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(content),
        )
}

/// Inline metadata + pickers + linked PRs + linked Sessions for Variants A and D.
fn inline_metadata_panel(window: &Window, issue: &MockIssue, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;

    let mut panel = col()
        .w_full()
        .gap(8.0)
        .padding(12.0)
        .radius(8.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted);

    // Interactive picker trigger row
    let mut controls = row().w_full().gap(6.0).wrap().center_y();
    if issue.writable {
        controls = controls
            .child(popover_trigger(
                "State",
                &issue.state_name,
                DetailPopover::State,
                window.issues_proto.open_popover == Some(DetailPopover::State),
                kit,
            ))
            .child(popover_trigger(
                "Labels",
                &format!("{}", issue.labels.len()),
                DetailPopover::Labels,
                window.issues_proto.open_popover == Some(DetailPopover::Labels),
                kit,
            ))
            .child(popover_trigger(
                "Assignees",
                &if issue.assignees.is_empty() {
                    "None".to_owned()
                } else {
                    issue.assignees.join(", ")
                },
                DetailPopover::Assignees,
                window.issues_proto.open_popover == Some(DetailPopover::Assignees),
                kit,
            ));
    }
    controls = controls.child(popover_trigger(
        "Sessions",
        &format!("{}", issue.linked_sessions.len()),
        DetailPopover::LinkSession,
        window.issues_proto.open_popover == Some(DetailPopover::LinkSession),
        kit,
    ));
    panel = panel.child(controls);

    if let Some(pop) = window.issues_proto.open_popover {
        panel = panel.child(active_popover_body(window, issue, pop, styles));
    }

    // Labels strip
    if !issue.labels.is_empty() {
        let mut lbls = row().gap(4.0).wrap().center_y();
        for l in &issue.labels {
            lbls = lbls.child(label_chip(
                l,
                window.issues_proto.label_color_index(l),
                styles,
            ));
        }
        panel = panel.child(lbls);
    }

    // Linked PRs & Linked Sessions compact rows
    if !issue.linked_prs.is_empty() {
        let mut prs = row().gap(6.0).wrap().center_y();
        prs = prs.child(text("Linked PRs:").font(kit.ty.small).color(c.text_faint));
        for pr in &issue.linked_prs {
            let pr_color = match pr.state {
                MockPrState::Open => c.success.icon,
                MockPrState::Merged => styles.charts.series_color(4),
                MockPrState::Draft => c.text_muted,
            };
            prs = prs.child(
                row()
                    .px(7.0)
                    .py(2.0)
                    .gap(4.0)
                    .center_y()
                    .radius(5.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .child(icon(&PR_ICON, 11.0).color(pr_color))
                    .child(
                        text(format!(
                            "#{} · {}{}",
                            pr.number,
                            if pr.closes_issue { "closes" } else { "refs" },
                            if pr.checks_summary.is_empty() {
                                String::new()
                            } else {
                                format!(" · {}", pr.checks_summary)
                            }
                        ))
                        .font(kit.ty.small)
                        .color(c.text_base),
                    ),
            );
        }
        panel = panel.child(prs);
    }

    if !issue.linked_sessions.is_empty() {
        let mut sess = row().gap(6.0).wrap().center_y();
        sess = sess.child(text("Sessions:").font(kit.ty.small).color(c.text_faint));
        for s in &issue.linked_sessions {
            let sid = s.id.clone();
            sess = sess.child(
                row()
                    .px(7.0)
                    .py(2.0)
                    .gap(5.0)
                    .center_y()
                    .radius(5.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .child(icon(&LINK_ICON, 11.0).color(c.info.icon))
                    .child(
                        text(format!("{} ({})", s.title, s.source))
                            .font(kit.ty.small)
                            .color(c.text_base),
                    )
                    .child(
                        row()
                            .cursor(Cursor::Pointer)
                            .on_press(move |w: &mut Window| {
                                w.issues_proto.toggle_link_session(&sid);
                            })
                            .child(text("×").font(kit.ty.small).color(c.text_muted)),
                    ),
            );
        }
        panel = panel.child(sess);
    }

    panel
}

fn popover_trigger(
    prefix: &'static str,
    value: &str,
    which: DetailPopover,
    open: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    row()
        .px(8.0)
        .py(4.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .fill(if open { c.layer_02 } else { c.bg_base })
        .border(1.0, if open { c.border_strong } else { c.border_base })
        .cursor(Cursor::Pointer)
        .on_press(move |w: &mut Window| {
            w.issues_proto.open_popover = if w.issues_proto.open_popover == Some(which) {
                None
            } else {
                Some(which)
            };
        })
        .child(text(prefix).font(kit.ty.small).color(c.text_faint))
        .child(
            text(value.to_owned())
                .font(kit.ty.small_medium)
                .color(c.text_base),
        )
        .child(text("▾").font(kit.ty.small).color(c.text_faint))
}

/// Interactive dropdown/picker body reused by both inline metadata (A/D) and Aside inspector (B/C).
pub(crate) fn active_popover_body(
    window: &Window,
    issue: &MockIssue,
    which: DetailPopover,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let mut box_el = col()
        .w_full()
        .gap(4.0)
        .padding(8.0)
        .radius(6.0)
        .fill(c.bg_base)
        .border(1.0, c.border_strong);

    match which {
        DetailPopover::State => {
            box_el = box_el.child(
                text(if issue.supports_planning_statuses {
                    "Workflow status (planningStatuses + standard)"
                } else {
                    "Standard GitHub states (GHES fallback)"
                })
                .font(kit.ty.small)
                .color(c.text_faint),
            );
            for opt in super::IssuesPrototype::state_options_for(issue) {
                let active = opt.name == issue.state_name;
                let name = opt.name.clone();
                let cat = opt.category;
                box_el = box_el.child(
                    row()
                        .w_full()
                        .px(8.0)
                        .py(5.0)
                        .gap(6.0)
                        .center_y()
                        .justify_between()
                        .radius(5.0)
                        .fill(if active { c.layer_02 } else { c.bg_base })
                        .cursor(Cursor::Pointer)
                        .on_press(move |w: &mut Window| {
                            w.issues_proto.set_selected_state(name.clone(), cat);
                        })
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(
                                    el().size(7.0, 7.0)
                                        .radius(999.0)
                                        .fill(state_color(cat, kit)),
                                )
                                .child(
                                    text(opt.name.clone())
                                        .font(kit.ty.small_medium)
                                        .color(c.text_base),
                                )
                                .child(
                                    text(if opt.is_planning_status {
                                        "planning"
                                    } else {
                                        ""
                                    })
                                    .font(kit.ty.small)
                                    .color(c.text_faint),
                                ),
                        )
                        .child(
                            text(if active { "✓" } else { "" })
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                        ),
                );
            }
        }
        DetailPopover::Labels => {
            for candidate in &window.issues_proto.available_labels {
                let applied = issue.labels.iter().any(|l| l == &candidate.name);
                let name = candidate.name.clone();
                let dot = styles.charts.series_color(candidate.color_index);
                box_el = box_el.child(
                    row()
                        .w_full()
                        .px(8.0)
                        .py(5.0)
                        .gap(6.0)
                        .center_y()
                        .justify_between()
                        .radius(5.0)
                        .fill(if applied { c.layer_02 } else { c.bg_base })
                        .cursor(Cursor::Pointer)
                        .on_press(move |w: &mut Window| {
                            w.issues_proto.toggle_selected_label(name.clone());
                        })
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .min_w(0.0)
                                .grow(1.0)
                                .child(el().size(7.0, 7.0).radius(999.0).fill(dot))
                                .child(
                                    text(candidate.name.clone())
                                        .font(kit.ty.small_medium)
                                        .color(c.text_base),
                                )
                                .child(
                                    text(candidate.description.clone())
                                        .font(kit.ty.small)
                                        .color(c.text_faint)
                                        .truncate(),
                                ),
                        )
                        .child(
                            text(if applied { "✓" } else { "" })
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                        ),
                );
            }
        }
        DetailPopover::Assignees => {
            for user in &window.issues_proto.available_assignees {
                let applied = issue.assignees.iter().any(|a| a == user);
                let u = user.clone();
                box_el = box_el.child(
                    row()
                        .w_full()
                        .px(8.0)
                        .py(5.0)
                        .center_y()
                        .justify_between()
                        .radius(5.0)
                        .fill(if applied { c.layer_02 } else { c.bg_base })
                        .cursor(Cursor::Pointer)
                        .on_press(move |w: &mut Window| {
                            w.issues_proto.toggle_selected_assignee(u.clone());
                        })
                        .child(
                            text(format!("@{user}"))
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                        )
                        .child(
                            text(if applied { "✓" } else { "" })
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                        ),
                );
            }
        }
        DetailPopover::LinkSession => {
            box_el = box_el.child(
                text("Link or unlink an existing top-level session")
                    .font(kit.ty.small)
                    .color(c.text_faint),
            );
            for s in &window.issues_proto.available_sessions {
                let linked = issue.linked_sessions.iter().any(|x| x.id == s.id);
                let sid = s.id.clone();
                box_el = box_el.child(
                    row()
                        .w_full()
                        .px(8.0)
                        .py(5.0)
                        .gap(6.0)
                        .center_y()
                        .justify_between()
                        .radius(5.0)
                        .fill(if linked { c.layer_02 } else { c.bg_base })
                        .cursor(Cursor::Pointer)
                        .on_press(move |w: &mut Window| {
                            w.issues_proto.toggle_link_session(&sid);
                        })
                        .child(
                            col()
                                .min_w(0.0)
                                .grow(1.0)
                                .child(
                                    text(s.title.clone())
                                        .font(kit.ty.small_medium)
                                        .color(c.text_base)
                                        .truncate(),
                                )
                                .child(
                                    text(format!("{} · {}", s.origin, s.standing))
                                        .font(kit.ty.small)
                                        .color(c.text_faint),
                                ),
                        )
                        .child(
                            text(if linked { "Linked ✓" } else { "Link" })
                                .font(kit.ty.small_medium)
                                .color(if linked { c.info.fg } else { c.text_muted }),
                        ),
                );
            }
        }
    }

    box_el
}

/// Inline private GitHub screenshot preview card (clicking opens `ImageZoom` lightbox).
fn inline_media_card(media: &MockInlineMedia, issue_key: &str, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let media_clone = media.clone();
    let key_clone = issue_key.to_owned();

    // Synthesized crisp visual chart/trace preview inside the card (zero async decode lag).
    let bar_heights: [f32; 8] = [44.0, 42.0, 40.0, 39.0, 39.0, 38.0, 38.0, 37.0];
    let mut bars = row().gap(3.0).items_end().h(50.0);
    for (idx, h) in bar_heights.iter().enumerate() {
        bars = bars.child(
            el().w(10.0)
                .h(*h)
                .radius(2.0)
                .fill(styles.charts.series_color(if idx < 3 { 1 } else { 3 })),
        );
    }

    col()
        .key("proto-inline-media")
        .w_full()
        .gap(8.0)
        .padding(10.0)
        .radius(8.0)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .cursor(Cursor::Pointer)
        .on_press(move |w: &mut Window| {
            w.issues_proto.zoom_scale_pct = 100;
            w.issues_proto.zoomed_media = Some((key_clone.clone(), media_clone.clone()));
        })
        .child(
            row()
                .w_full()
                .h(80.0)
                .px(12.0)
                .gap(10.0)
                .radius(6.0)
                .fill(c.layer_02)
                .border(1.0, c.border_muted)
                .center_y()
                .justify_between()
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(3.0)
                        .child(
                            text("GraphQL quota remaining (304 ETag sweep)")
                                .font(kit.ty.small_medium)
                                .color(c.text_base)
                                .truncate(),
                        )
                        .child(
                            text("4,820 / 5,000 · 10% reserve intact")
                                .font(kit.ty.mono)
                                .color(c.text_muted)
                                .truncate(),
                        ),
                )
                .child(bars),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .gap(8.0)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(icon(&IMAGE_ICON, 12.0).color(c.icon_muted))
                        .child(
                            text(format!("{} · {}", media.filename, media.host_note))
                                .font(kit.ty.small)
                                .color(c.text_muted),
                        ),
                )
                .child(
                    text("Click to zoom")
                        .font(kit.ty.small_medium)
                        .color(c.info.fg),
                ),
        )
}

fn reactions_bar(
    reactions: &[MockReaction],
    writable: bool,
    comment_id: Option<String>,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut strip = row().gap(5.0).wrap().center_y();
    for r in reactions {
        let emoji = r.emoji;
        let cid = comment_id.clone();
        let active = r.viewer_reacted;
        let mut pill = row()
            .px(7.0)
            .py(2.0)
            .gap(4.0)
            .center_y()
            .radius(999.0)
            .fill(if active { c.info.bg } else { c.bg_base })
            .border(1.0, if active { c.info.border } else { c.border_base })
            .child(text(emoji).font(kit.ty.small))
            .child(
                text(r.count.to_string())
                    .font(kit.ty.small_medium)
                    .color(if active { c.info.fg } else { c.text_muted }),
            );
        if writable {
            pill = pill
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| {
                    if let Some(id) = &cid {
                        w.issues_proto.toggle_comment_reaction(id, emoji);
                    } else {
                        w.issues_proto.toggle_issue_reaction(emoji);
                    }
                });
        }
        strip = strip.child(pill);
    }
    if writable {
        let cid = comment_id;
        strip = strip.child(
            row()
                .px(6.0)
                .py(2.0)
                .radius(999.0)
                .fill(c.bg_base)
                .border(1.0, c.border_muted)
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| {
                    if let Some(id) = &cid {
                        w.issues_proto.toggle_comment_reaction(id, "👍");
                    } else {
                        w.issues_proto.toggle_issue_reaction("❤️");
                    }
                })
                .child(text("+").font(kit.ty.small).color(c.text_muted)),
        );
    }
    strip
}

/// `.github/ISSUE_TEMPLATE` picker & Create Issue modal overlay.
pub(crate) fn view_create_modal(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    let Some(draft) = &window.issues_proto.create_draft else {
        return;
    };
    let kit = &styles.kit;
    let c = &kit.c;

    let sheet_w = (window.layout_width - 48.0).clamp(320.0, 660.0);
    let sheet_h = (window.viewport[1] - 64.0).clamp(320.0, 620.0);

    let header = row()
        .w_full()
        .h(48.0)
        .px(18.0)
        .center_y()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    text(if draft.step_template_picker {
                        "New issue · Choose template"
                    } else {
                        "New issue"
                    })
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
                )
                .child(
                    text(if draft.step_template_picker {
                        ".github/ISSUE_TEMPLATE"
                    } else {
                        &draft.chosen_template_name
                    })
                    .font(kit.ty.small)
                    .color(c.text_muted),
                ),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .label("Close")
                .on_press(|w: &mut Window| {
                    w.issues_proto.create_draft = None;
                })
                .build(kit),
        );

    let body = if draft.step_template_picker {
        let mut list = col().w_full().padding(16.0).gap(10.0);

        // Workspace/scope picker (shows disabled-issues fork clearly per #1048)
        let mut scope_row = row().w_full().gap(6.0).wrap().center_y();
        scope_row = scope_row.child(text("Workspace:").font(kit.ty.small).color(c.text_muted));
        for scope in &window.issues_proto.scopes {
            let selected = scope.id == draft.workspace_id;
            let sid = scope.id.clone();
            let enabled = scope.has_issues_enabled;
            let mut chip = row()
                .px(8.0)
                .py(4.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .fill(if selected { c.layer_02 } else { c.bg_base })
                .border(
                    1.0,
                    if selected {
                        c.border_strong
                    } else {
                        c.border_base
                    },
                )
                .child(
                    text(if enabled {
                        scope.name.clone()
                    } else {
                        format!("{} (issues off)", scope.name)
                    })
                    .font(kit.ty.small_medium)
                    .color(if enabled { c.text_base } else { c.text_faint }),
                );
            if enabled {
                chip = chip
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        if let Some(d) = w.issues_proto.create_draft.as_mut() {
                            d.workspace_id = sid.clone();
                        }
                    });
            }
            scope_row = scope_row.child(chip);
        }
        list = list.child(scope_row);

        if let Some(notice) = &draft.external_notice {
            list = list.child(
                row()
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .radius(6.0)
                    .fill(c.info.bg)
                    .border(1.0, c.info.border)
                    .child(text(notice.clone()).font(kit.ty.small).color(c.info.fg)),
            );
        }

        for tpl in &window.issues_proto.templates {
            let tid = tpl.id;
            let kind_badge = match tpl.kind {
                TemplateKind::YamlForm => "YAML form → Markdown",
                TemplateKind::Markdown => "Markdown",
                TemplateKind::ExternalContactLink => "External link ↗",
                TemplateKind::Blank => "Blank fallback",
            };
            list = list.child(
                row()
                    .key(format!("proto-tpl-{tid}"))
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .gap(10.0)
                    .center_y()
                    .justify_between()
                    .radius(8.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        w.issues_proto.pick_template(tid);
                    })
                    .child(
                        col()
                            .gap(2.0)
                            .min_w(0.0)
                            .grow(1.0)
                            .child(text(tpl.name).font(kit.ty.ui_medium).color(c.text_base))
                            .child(text(tpl.description).font(kit.ty.small).color(c.text_muted)),
                    )
                    .child(
                        row()
                            .px(7.0)
                            .py(2.0)
                            .radius(999.0)
                            .fill(c.layer_02)
                            .child(text(kind_badge).font(kit.ty.small).color(c.text_muted)),
                    ),
            );
        }
        list
    } else {
        let mut labels_row = row().gap(5.0).wrap().center_y();
        labels_row = labels_row.child(icon(&TAG_ICON, 12.0).color(c.icon_muted));
        for lbl in &window.issues_proto.available_labels {
            let on = draft.labels.iter().any(|x| x == &lbl.name);
            let name = lbl.name.clone();
            labels_row = labels_row.child(
                row()
                    .px(7.0)
                    .py(2.0)
                    .radius(999.0)
                    .fill(if on { c.info.bg } else { c.bg_base })
                    .border(1.0, if on { c.info.border } else { c.border_base })
                    .cursor(Cursor::Pointer)
                    .on_press(move |w: &mut Window| {
                        if let Some(d) = w.issues_proto.create_draft.as_mut() {
                            if let Some(p) = d.labels.iter().position(|x| x == &name) {
                                d.labels.remove(p);
                            } else {
                                d.labels.push(name.clone());
                            }
                        }
                    })
                    .child(text(lbl.name.clone()).font(kit.ty.small).color(if on {
                        c.info.fg
                    } else {
                        c.text_muted
                    })),
            );
        }

        col()
            .w_full()
            .padding(16.0)
            .gap(10.0)
            .child(
                text_input(&draft.title, kit.ty.ui_medium)
                    .key("proto-create-title")
                    .placeholder("Issue title", c.text_faint)
                    .color(c.text_base)
                    .caret(c.text_base, kit.selection())
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .radius(6.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .on_edit(|w: &mut Window| {
                        &mut w.issues_proto.create_draft.as_mut().unwrap().title
                    }),
            )
            .child(
                text_input(&draft.body, kit.ty.body)
                    .key("proto-create-body")
                    .color(c.text_base)
                    .caret(c.text_base, kit.selection())
                    .placeholder("Markdown description…", c.text_faint)
                    .w_full()
                    .min_h(160.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(6.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .on_edit(|w: &mut Window| {
                        &mut w.issues_proto.create_draft.as_mut().unwrap().body
                    }),
            )
            .child(labels_row)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .child(
                        row()
                            .gap(8.0)
                            .center_y()
                            .child(
                                Switch::new(draft.link_to_active_session)
                                    .label("Link to current session")
                                    .on_toggle(|w: &mut Window| {
                                        if let Some(d) = w.issues_proto.create_draft.as_mut() {
                                            d.link_to_active_session = !d.link_to_active_session;
                                        }
                                    })
                                    .build(kit),
                            )
                            .child(
                                text("Auto-link to active session (source: created)")
                                    .font(kit.ty.small)
                                    .color(c.text_muted),
                            ),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .child(
                                Button::new("← Templates")
                                    .variant(ButtonVariant::Ghost)
                                    .control_size(ControlSize::Small)
                                    .on_press(|w: &mut Window| {
                                        if let Some(d) = w.issues_proto.create_draft.as_mut() {
                                            d.step_template_picker = true;
                                        }
                                    })
                                    .build(kit),
                            )
                            .child(
                                Button::new("Create issue")
                                    .variant(ButtonVariant::Contrast)
                                    .control_size(ControlSize::Small)
                                    .disabled(draft.title.text.trim().is_empty())
                                    .on_press(|w: &mut Window| {
                                        w.issues_proto.submit_create_issue();
                                    })
                                    .build(kit),
                            ),
                    ),
            )
    };

    let dialog = kit.elevate(
        col()
            .key("proto-create-modal")
            .role("dialog")
            .label("Create issue")
            .w(sheet_w)
            .h(480.0_f32.min(sheet_h))
            .radius(12.0)
            .clip_rounded(12.0)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(header)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(body),
            ),
        &kit.elevation.overlay,
    );

    layer.push(
        el().key("proto-create-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(|w: &mut Window| {
                w.issues_proto.create_draft = None;
            }),
    );
    layer.push(
        col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(dialog),
    );
}

/// `"Start a session from an issue"` pre-populated Landing preview modal (per #1048).
pub(crate) fn view_start_session_modal(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    let Some(preview) = &window.issues_proto.start_session else {
        return;
    };
    let Some(issue) = window
        .issues_proto
        .issues
        .iter()
        .find(|i| i.id == preview.issue_id)
    else {
        return;
    };
    let kit = &styles.kit;
    let c = &kit.c;
    let modal_w = (window.layout_width - 48.0).clamp(320.0, 620.0);

    let default_prompt = format!("Work on {}: {}", issue.display_key, issue.title);

    let mut body = col().w_full().padding(18.0).gap(12.0);
    body = body.child(
        row()
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .radius(7.0)
            .fill(c.info.bg)
            .border(1.0, c.info.border)
            .child(icon(&LINK_ICON, 13.0).color(c.info.icon))
            .child(
                text(format!(
                    "Pending issue link · {} {} (source: created)",
                    issue.display_key, issue.title
                ))
                .font(kit.ty.small_medium)
                .color(c.info.fg)
                .truncate(),
            ),
    );

    body = body.child(
        col()
            .w_full()
            .gap(8.0)
            .padding(12.0)
            .radius(8.0)
            .fill(c.bg_base)
            .border(1.0, c.border_base)
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(text("Workspace").font(kit.ty.small).color(c.text_muted))
                    .child(
                        text(format!(
                            "{} · {}{}",
                            preview.workspace_name,
                            preview.origin,
                            if preview.needs_workspace_picker {
                                " (opens Workspace picker)"
                            } else {
                                ""
                            }
                        ))
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(
                        col()
                            .child(
                                text("New managed worktree")
                                    .font(kit.ty.small_medium)
                                    .color(c.text_base),
                            )
                            .child(
                                text("Pre-selected for Git repositories; toggle off to work in current checkout")
                                    .font(kit.ty.small)
                                    .color(c.text_faint),
                            ),
                    )
                    .child(
                        Switch::new(preview.new_managed_worktree)
                            .on_toggle(|w: &mut Window| {
                                if let Some(p) = w.issues_proto.start_session.as_mut() {
                                    p.new_managed_worktree = !p.new_managed_worktree;
                                }
                            })
                            .build(kit),
                    ),
            ),
    );

    body = body.child(
        col()
            .w_full()
            .gap(4.0)
            .child(
                text("First prompt (optional — empty submits concise default)")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
            .child(
                text_input(&preview.prompt, kit.ty.body)
                    .key("proto-start-session-prompt")
                    .color(c.text_base)
                    .caret(c.text_base, kit.selection())
                    .placeholder(default_prompt.clone(), c.text_faint)
                    .w_full()
                    .min_h(72.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(6.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .on_edit(|w: &mut Window| {
                        &mut w.issues_proto.start_session.as_mut().unwrap().prompt
                    }),
            ),
    );

    body = body.child(
        col()
            .w_full()
            .gap(3.0)
            .padding(10.0)
            .radius(6.0)
            .fill(c.layer_02)
            .child(
                text("First-turn provider context preamble (invisible in transcript)")
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            )
            .child(
                text("Prepends display_key, title, URL, state, labels, assignees, body (up to 8 KiB), and a pointer to Broker read_issue.")
                    .font(kit.ty.small)
                    .color(c.text_faint),
            ),
    );

    if let Some(msg) = &preview.launched_toast {
        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .py(7.0)
                .radius(6.0)
                .fill(c.success.bg)
                .border(1.0, c.success.border)
                .child(
                    text(msg.clone())
                        .font(kit.ty.small_medium)
                        .color(c.success.fg),
                ),
        );
    }

    let issue_key = issue.display_key.clone();
    let wt_on = preview.new_managed_worktree;
    body = body.child(
        row()
            .w_full()
            .justify_end()
            .gap(8.0)
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.start_session = None;
                    })
                    .build(kit),
            )
            .child(
                Button::new("Start session")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .on_press(move |w: &mut Window| {
                        let mode = if wt_on {
                            "new managed worktree"
                        } else {
                            "current checkout"
                        };
                        if let Some(p) = w.issues_proto.start_session.as_mut() {
                            p.launched_toast = Some(format!(
                                "Simulated Landing submit for {issue_key} ({mode}) with linked_issues attached."
                            ));
                        }
                    })
                    .build(kit),
            ),
    );

    let dialog = kit.elevate(
        col()
            .key("proto-start-session-modal")
            .role("dialog")
            .label("Start a session from issue")
            .w(modal_w)
            .radius(12.0)
            .clip_rounded(12.0)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(
                row()
                    .w_full()
                    .h(46.0)
                    .px(18.0)
                    .center_y()
                    .justify_between()
                    .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                    .child(
                        text("New session · Pre-populated Landing")
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(
                        IconButton::new(kit.glyph.close)
                            .variant(IconButtonVariant::Ghost)
                            .label("Close")
                            .on_press(|w: &mut Window| {
                                w.issues_proto.start_session = None;
                            })
                            .build(kit),
                    ),
            )
            .child(body),
        &kit.elevation.overlay,
    );

    layer.push(
        el().key("proto-start-session-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(|w: &mut Window| {
                w.issues_proto.start_session = None;
            }),
    );
    layer.push(
        col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(dialog),
    );
}

/// Full-window private GitHub media `ImageZoom` lightbox overlay (per #1052).
pub(crate) fn view_image_zoom(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    let Some((issue_key, media)) = &window.issues_proto.zoomed_media else {
        return;
    };
    let kit = &styles.kit;
    let c = &kit.c;
    let pct = window.issues_proto.zoom_scale_pct;
    let preview_w = (540.0 * (pct as f32 / 100.0)).clamp(300.0, window.layout_width - 80.0);
    let preview_h = (280.0 * (pct as f32 / 100.0)).clamp(180.0, window.viewport[1] - 160.0);

    let bar_heights: [f32; 12] = [
        120.0, 118.0, 114.0, 112.0, 112.0, 111.0, 110.0, 110.0, 109.0, 109.0, 108.0, 108.0,
    ];
    let mut bars = row().gap(8.0).items_end().h(130.0);
    for (i, h) in bar_heights.iter().enumerate() {
        bars = bars.child(
            el().w(22.0)
                .h(*h)
                .radius(4.0)
                .fill(styles.charts.series_color(if i < 4 { 1 } else { 3 })),
        );
    }

    let canvas = col()
        .key("proto-image-zoom-canvas")
        .w(preview_w)
        .h(preview_h)
        .padding(24.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_strong)
        .justify_between()
        .child(
            col()
                .gap(4.0)
                .child(
                    text(format!("{issue_key} · {}", media.filename))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(media.caption.clone())
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        )
        .child(row().w_full().center().child(bars))
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text(media.host_note.clone())
                        .font(kit.ty.mono)
                        .color(c.text_faint),
                )
                .child(
                    text(media.size_label.clone())
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        );

    let controls = kit.elevate(
        row()
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(999.0)
            .fill(c.layer_02)
            .border(1.0, c.border_strong)
            .child(
                Button::new("−")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.zoom_scale_pct =
                            w.issues_proto.zoom_scale_pct.saturating_sub(25).max(50);
                    })
                    .build(kit),
            )
            .child(
                text(format!("{pct}%"))
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            )
            .child(
                Button::new("+")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.zoom_scale_pct =
                            (w.issues_proto.zoom_scale_pct + 25).min(175);
                    })
                    .build(kit),
            )
            .child(
                Button::new("Close")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.zoomed_media = None;
                    })
                    .build(kit),
            ),
        &kit.elevation.overlay,
    );

    layer.push(
        el().key("proto-zoom-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(|w: &mut Window| {
                w.issues_proto.zoomed_media = None;
            }),
    );
    layer.push(
        col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .gap(16.0)
            .center()
            .child(canvas)
            .child(controls),
    );
}

/// Floating bottom-center prototype variant switcher bar (`UI.md` spec + scenario toggle).
pub(crate) fn view_floating_switcher(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;
    let current = window.issues_proto.variant;
    let scenario = window.issues_proto.scenario;

    let mut pills = row().center_y().gap(4.0);
    for v in IssuesVariant::ALL {
        let on = v == current;
        pills = pills.child(
            row()
                .key(format!("proto-issues-switch-{}", v.code()))
                .px(8.0)
                .py(4.0)
                .radius(6.0)
                .fill(if on { c.bg_accent } else { c.layer_01 })
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| {
                    super::set_variant(w, v);
                })
                .child(text(v.code()).font(kit.ty.small_medium).color(if on {
                    c.text_contrast
                } else {
                    c.text_muted
                })),
        );
    }

    let bar = kit.elevate(
        row()
            .key("proto-issues-switcher-bar")
            .center_y()
            .gap(10.0)
            .px(12.0)
            .py(6.0)
            .radius(999.0)
            .fill(c.layer_02)
            .border(1.0, c.border_strong)
            .child(
                Button::new("←")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        let next = w.issues_proto.variant.prev();
                        super::set_variant(w, next);
                    })
                    .build(kit)
                    .key("proto-issues-switch-prev"),
            )
            .child(pills)
            .child(
                text(format!("{} · {}", current.code(), current.title()))
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            )
            .child(
                Button::new("→")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        let next = w.issues_proto.variant.next();
                        super::set_variant(w, next);
                    })
                    .build(kit)
                    .key("proto-issues-switch-next"),
            )
            .child(el().w(1.0).h(14.0).fill(c.border_base))
            .child(
                Button::new(format!("State: {}", scenario.label()))
                    .variant(if scenario == DegradedScenario::Normal {
                        ButtonVariant::Ghost
                    } else {
                        ButtonVariant::Neutral
                    })
                    .control_size(ControlSize::Mini)
                    .on_press(|w: &mut Window| {
                        w.issues_proto.scenario = w.issues_proto.scenario.next();
                    })
                    .build(kit)
                    .key("proto-issues-scenario"),
            ),
        &kit.elevation.overlay,
    );

    layer.push(
        col()
            .key("proto-issues-switcher-anchor")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .justify_end()
            .items_center()
            .pb(12.0)
            .child(bar),
    );
}
