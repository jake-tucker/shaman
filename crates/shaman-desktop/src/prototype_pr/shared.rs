//! Shared UI components, modals, popovers, Sidebar PR badges, and floating variant switcher
//! for the #1061 Desktop Session PR workflow prototype.

use rune::{Align, Color, El, ScrollSpec, Side, TextEdit, col, el, icon, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_protocol::SidebarRowDensity;

use crate::theme::Styles;
use crate::window::Window;

use super::{
    ALERT_ICON, BRANCH_ICON, CHECK_ICON, CHEVRON_DOWN_ICON, CLOSE_CIRCLE_ICON, COMMIT_ICON,
    CheckoutDestination, EXTERNAL_ICON, EYE_ICON, EYE_OFF_ICON, FORK_ICON, ISSUE_ICON, LINK_ICON,
    LandingHandoff, LinkedIssue, LinkedPr, PR_DRAFT_ICON, PR_ICON, PR_MERGED_ICON, PUSH_ICON,
    PhaseState, PrChecksState, PrMergeability, PrReviewDecision, PrState, PrWatchUntil,
    RunLifecycle, SPARKLE_ICON, SidebarPrBadge, StackedActionKind,
};

// ---------------------------------------------------------------------------
// Semantic colours & icons (strictly from `Styles` / `Kit`, no raw colours)
// ---------------------------------------------------------------------------

pub(crate) fn pr_state_color(state: PrState, styles: &Styles) -> Color {
    match state {
        PrState::Open => styles.kit.c.success.icon,
        PrState::Draft => styles.kit.c.text_muted,
        PrState::Merged => styles.charts.series[3],
        PrState::Closed => styles.kit.c.danger.icon,
    }
}

pub(crate) fn pr_state_icon(state: PrState) -> &'static rune::Icon {
    match state {
        PrState::Open | PrState::Closed => &PR_ICON,
        PrState::Draft => &PR_DRAFT_ICON,
        PrState::Merged => &PR_MERGED_ICON,
    }
}

pub(crate) fn checks_color(checks: PrChecksState, kit: &Kit) -> Color {
    match checks {
        PrChecksState::Passing => kit.c.success.icon,
        PrChecksState::Pending => kit.c.warning.icon,
        PrChecksState::Failing => kit.c.danger.icon,
        PrChecksState::None => kit.c.text_faint,
    }
}

pub(crate) fn checks_dot(checks: PrChecksState, size: f32, kit: &Kit) -> El {
    match checks {
        PrChecksState::Pending => Spinner::new()
            .size(size.max(10.0))
            .color(kit.c.warning.icon)
            .build(kit),
        PrChecksState::Passing => el()
            .size(size, size)
            .radius(size / 2.0)
            .fill(kit.c.success.icon)
            .a11y_hidden(),
        PrChecksState::Failing => el()
            .size(size, size)
            .radius(size / 2.0)
            .fill(kit.c.danger.icon)
            .a11y_hidden(),
        PrChecksState::None => el()
            .size(size, size)
            .radius(size / 2.0)
            .fill(kit.c.text_faint.alpha(0.5))
            .a11y_hidden(),
    }
}

pub(crate) fn pr_state_pill(state: PrState, styles: &Styles) -> El {
    let color = pr_state_color(state, styles);
    let kit = &styles.kit;
    row()
        .px(6.0)
        .py(1.5)
        .gap(4.0)
        .center_y()
        .radius(999.0)
        .fill(color.alpha(0.14))
        .border(1.0, color.alpha(0.28))
        .child(icon(pr_state_icon(state), 11.0).color(color))
        .child(text(state.label()).font(kit.ty.small_medium).color(color))
}

pub(crate) fn watch_cue_icon(holding: bool, kit: &Kit) -> El {
    let color = if holding {
        kit.c.info.icon
    } else {
        kit.c.text_faint
    };
    icon(&EYE_ICON, 11.0).color(color)
}

// ---------------------------------------------------------------------------
// 1. Sidebar PR status badges across Detailed, Balanced, Compact + Hover Card
// ---------------------------------------------------------------------------

pub(crate) fn sidebar_pr_badge(
    badge: &SidebarPrBadge,
    density: SidebarRowDensity,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    if badge.number == 0 {
        // Unlinked branch with local unpushed commits cue
        if badge.ahead_commits > 0 && density != SidebarRowDensity::Compact {
            return row()
                .px(4.0)
                .py(1.0)
                .gap(2.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(kit.c.layer_02)
                .child(icon(&PUSH_ICON, 9.5).color(kit.c.text_muted))
                .child(
                    text(format!("{}", badge.ahead_commits))
                        .font(kit.ty.small)
                        .color(kit.c.text_muted),
                );
        }
        return el();
    }

    let tone = pr_state_color(badge.state, styles);
    match density {
        SidebarRowDensity::Detailed => {
            // Line 3 beside Checkout State: crisp pill `#142` + check dot/spinner + watch eye
            let mut pill = row()
                .px(5.0)
                .py(1.0)
                .gap(4.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(tone.alpha(0.11))
                .child(icon(pr_state_icon(badge.state), 10.5).color(tone))
                .child(
                    text(format!("#{}", badge.number))
                        .font(kit.ty.small_medium)
                        .color(tone),
                );
            if badge.state == PrState::Open || badge.state == PrState::Draft {
                pill = pill.child(checks_dot(badge.checks, 6.0, kit));
            }
            if badge.watch_until.is_some() {
                pill = pill.child(watch_cue_icon(badge.watch_holding, kit));
            }
            pill
        }
        SidebarRowDensity::Balanced => {
            // Line 2 inline beside Workspace/Checkout: tighter pill without background box noise
            let mut chip = row()
                .gap(3.0)
                .center_y()
                .child(icon(pr_state_icon(badge.state), 10.5).color(tone))
                .child(
                    text(format!("#{}", badge.number))
                        .font(kit.ty.small_medium)
                        .color(tone),
                );
            if badge.state == PrState::Open || badge.state == PrState::Draft {
                chip = chip.child(checks_dot(badge.checks, 5.5, kit));
            }
            if badge.watch_until.is_some() {
                chip = chip.child(watch_cue_icon(badge.watch_holding, kit));
            }
            chip
        }
        SidebarRowDensity::Compact => {
            // One-line row: minimal `#142` + check dot so the Title stays readable; full detail in hover card
            let mut chip = row().gap(3.0).center_y().child(
                text(format!("#{}", badge.number))
                    .font(kit.ty.small_medium)
                    .color(tone),
            );
            if badge.state == PrState::Open || badge.state == PrState::Draft {
                chip = chip.child(checks_dot(badge.checks, 5.5, kit));
            }
            if badge.watch_holding {
                chip = chip.child(watch_cue_icon(true, kit));
            }
            chip
        }
    }
}

pub(crate) fn sidebar_hover_card_pr(badge: &SidebarPrBadge, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    if badge.number == 0 {
        return row()
            .w_full()
            .pt(6.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
            .gap(6.0)
            .center_y()
            .child(icon(&PUSH_ICON, 12.0).color(c.text_muted))
            .child(
                text(format!(
                    "{} unpushed commits · no pull request yet",
                    badge.ahead_commits
                ))
                .font(kit.ty.small)
                .color(c.text_muted),
            );
    }

    let mut card_pr = col()
        .w_full()
        .pt(6.0)
        .gap(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(pr_state_pill(badge.state, styles))
                .child(
                    text(format!("#{}", badge.number))
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                )
                .child(el().grow(1.0))
                .child(checks_dot(badge.checks, 7.0, kit))
                .child(
                    text(badge.checks.short())
                        .font(kit.ty.small)
                        .color(checks_color(badge.checks, kit)),
                ),
        )
        .child(
            text(badge.title)
                .font(kit.ty.small)
                .color(c.text_muted)
                .truncate(),
        );
    if let Some(until) = badge.watch_until {
        let label = if badge.watch_holding {
            format!("Watching · holding monitoring until {}", until.label())
        } else {
            format!("Watching quietly in background · until {}", until.label())
        };
        card_pr = card_pr.child(
            row()
                .gap(5.0)
                .center_y()
                .child(watch_cue_icon(badge.watch_holding, kit))
                .child(
                    text(label)
                        .font(kit.ty.small)
                        .color(if badge.watch_holding {
                            c.info.fg
                        } else {
                            c.text_faint
                        }),
                ),
        );
    }
    card_pr
}

// ---------------------------------------------------------------------------
// 2. Reusable Linked PR & Issue cards (Aside & Popover)
// ---------------------------------------------------------------------------

pub(crate) fn linked_pr_card(pr: &LinkedPr, styles: &Styles, compact_mode: bool) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let tone = pr_state_color(pr.state, styles);
    let pr_num = pr.number;

    // Header line: icon + #142 + title + open external + unlink
    let head = row()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .center_y()
        .child(icon(pr_state_icon(pr.state), 13.0).color(tone))
        .child(
            text(format!("#{}", pr.number))
                .font(kit.ty.ui_medium)
                .color(tone),
        )
        .child(
            text(pr.title)
                .font(kit.ty.ui)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            IconButton::new(&EXTERNAL_ICON)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Open pull request #{pr_num} on GitHub"))
                .on_press(move |w: &mut Window| {
                    w.pr_proto.status_note =
                        Some(format!("Opened pull request #{pr_num} on GitHub."));
                })
                .build(kit)
                .help("Open on GitHub"),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Unlink pull request #{pr_num}"))
                .on_press(move |w: &mut Window| {
                    w.pr_proto.unlink_pr(pr_num);
                })
                .build(kit)
                .help("Unlink pull request"),
        );

    // Meta line: checks + review + mergeability
    let review_color = match pr.review {
        PrReviewDecision::Approved => c.success.icon,
        PrReviewDecision::ChangesRequested => c.danger.icon,
        PrReviewDecision::ReviewRequired => c.warning.icon,
        PrReviewDecision::None => c.text_faint,
    };
    let merge_color = match pr.mergeability {
        PrMergeability::Mergeable => c.text_muted,
        PrMergeability::Conflicting => c.danger.icon,
        PrMergeability::BehindBase => c.warning.icon,
        PrMergeability::Unknown => c.text_faint,
    };

    let checks_toggle = kit
        .interactive(
            row()
                .px(4.0)
                .py(1.5)
                .gap(4.0)
                .center_y()
                .radius(kit.radius.sm)
                .child(checks_dot(pr.checks, 6.5, kit))
                .child(
                    text(pr.checks.short())
                        .font(kit.ty.small)
                        .color(checks_color(pr.checks, kit)),
                ),
        )
        .role("button")
        .label("Toggle check details")
        .on_press(move |w: &mut Window| {
            if let Some(p) = w
                .pr_proto
                .linked_prs
                .iter_mut()
                .find(|p| p.number == pr_num)
            {
                p.expanded_checks = !p.expanded_checks;
            }
        });

    let meta = row()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .wrap()
        .center_y()
        .child(checks_toggle)
        .child(text("·").font(kit.ty.small).color(c.text_faint))
        .child(
            text(pr.review.label())
                .font(kit.ty.small)
                .color(review_color),
        )
        .child(text("·").font(kit.ty.small).color(c.text_faint))
        .child(
            text(pr.mergeability.label())
                .font(kit.ty.small)
                .color(merge_color),
        );

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(if compact_mode { 5.0 } else { 7.0 })
        .gap(if compact_mode { 3.0 } else { 5.0 })
        .radius(kit.radius.md)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(head)
        .child(meta);

    if pr.expanded_checks {
        let check_rows = col()
            .w_full()
            .px(6.0)
            .py(4.0)
            .gap(2.0)
            .radius(kit.radius.sm)
            .fill(c.bg_base)
            .border(1.0, c.border_muted)
            .child(check_item(
                "cargo fmt & clippy (macos)",
                PrChecksState::Passing,
                kit,
            ))
            .child(check_item(
                "pairing-wire schema",
                PrChecksState::Passing,
                kit,
            ))
            .child(check_item("nextest (linux-x86_64)", pr.checks, kit));
        card = card.child(check_rows);
    }

    // Watch bar: holding vs quiet background + `checks | merged` segmented toggle + Stop/Watch
    if pr.state == PrState::Open || pr.state == PrState::Draft {
        let watch_bar = match &pr.watch {
            Some(watch) => {
                let is_checks = watch.until == PrWatchUntil::Checks;
                let badge_bg = if watch.holding { c.info.bg } else { c.layer_02 };
                let badge_fg = if watch.holding {
                    c.info.fg
                } else {
                    c.text_muted
                };
                let status_text = if watch.holding {
                    format!("Holding · {}", watch.holding_age)
                } else {
                    format!("Quiet · {}", watch.last_checked)
                };
                row()
                    .w_full()
                    .min_w(0.0)
                    .pt(4.0)
                    .gap(5.0)
                    .center_y()
                    .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                    .child(
                        row()
                            .px(5.0)
                            .py(1.5)
                            .gap(4.0)
                            .center_y()
                            .radius(kit.radius.sm)
                            .fill(badge_bg)
                            .child(watch_cue_icon(watch.holding, kit))
                            .child(text(status_text).font(kit.ty.small_medium).color(badge_fg)),
                    )
                    .child(el().grow(1.0))
                    // `checks | merged` segmented pill
                    .child(
                        row()
                            .radius(kit.radius.sm)
                            .fill(c.layer_03)
                            .padding(1.5)
                            .gap(1.0)
                            .child(watch_until_seg(
                                pr_num,
                                PrWatchUntil::Checks,
                                is_checks,
                                kit,
                            ))
                            .child(watch_until_seg(
                                pr_num,
                                PrWatchUntil::Merged,
                                !is_checks,
                                kit,
                            )),
                    )
                    .child(
                        IconButton::new(&EYE_OFF_ICON)
                            .variant(IconButtonVariant::GhostMuted)
                            .control_size(ControlSize::Small)
                            .label(format!("Stop watching pull request #{pr_num}"))
                            .on_press(move |w: &mut Window| {
                                w.pr_proto.toggle_watch(pr_num);
                            })
                            .build(kit)
                            .help("Stop watching"),
                    )
            }
            None => row()
                .w_full()
                .pt(3.0)
                .gap(6.0)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                .child(
                    text("Not watching")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .grow(1.0),
                )
                .child(
                    Button::new("Watch")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |w: &mut Window| {
                            w.pr_proto.toggle_watch(pr_num);
                        })
                        .build(kit),
                ),
        };
        card = card.child(watch_bar);
    }

    card
}

fn watch_until_seg(pr_num: u32, until: PrWatchUntil, active: bool, kit: &Kit) -> El {
    let pill = row()
        .px(5.0)
        .py(1.0)
        .radius(kit.radius.xs)
        .fill(if active {
            kit.c.bg_base
        } else {
            kit.c.bg_base.alpha(0.0)
        })
        .child(
            text(until.label())
                .font(if active {
                    kit.ty.small_medium
                } else {
                    kit.ty.small
                })
                .color(if active {
                    kit.c.text_base
                } else {
                    kit.c.text_muted
                }),
        );
    kit.interactive(pill)
        .role("button")
        .label(format!("Watch until {}", until.label()))
        .on_press(move |w: &mut Window| {
            w.pr_proto.set_watch_until(pr_num, until);
        })
}

fn check_item(name: &str, state: PrChecksState, kit: &Kit) -> El {
    row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(checks_dot(state, 6.0, kit))
        .child(
            text(name)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate()
                .grow(1.0),
        )
        .child(
            text(match state {
                PrChecksState::Passing => "pass",
                PrChecksState::Pending => "running",
                PrChecksState::Failing => "fail",
                PrChecksState::None => "—",
            })
            .font(kit.ty.small)
            .color(checks_color(state, kit)),
        )
}

pub(crate) fn linked_issue_row(issue: &LinkedIssue, kit: &Kit) -> El {
    let c = &kit.c;
    let tone = if issue.is_open {
        c.success.icon
    } else {
        c.text_muted
    };
    let key = issue.display_key.to_owned();
    let key_open = key.clone();
    row()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(5.0)
        .gap(6.0)
        .center_y()
        .radius(kit.radius.sm)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(icon(&ISSUE_ICON, 12.5).color(tone))
        .child(
            text(issue.display_key)
                .font(kit.ty.small_medium)
                .color(tone),
        )
        .child(
            text(issue.title)
                .font(kit.ty.small)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            IconButton::new(&EXTERNAL_ICON)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Open issue {key_open}"))
                .on_press(move |w: &mut Window| {
                    w.pr_proto.status_note =
                        Some(format!("Opened issue {key_open} in Issues view."));
                })
                .build(kit)
                .help("Open issue"),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(format!("Unlink issue {key}"))
                .on_press(move |w: &mut Window| {
                    w.pr_proto.unlink_issue(&key);
                })
                .build(kit)
                .help("Unlink issue"),
        )
}

// ---------------------------------------------------------------------------
// 3. Stacked git actions body (shared by Modal in A/B/C and Inline Dock in D)
// ---------------------------------------------------------------------------

pub(crate) fn stacked_action_body(window: &Window, styles: &Styles, inline_dock: bool) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let st = &window.pr_proto.stacked;
    let busy_blocks_commit =
        st.busy_worktree_session && (st.kind.includes_commit() || st.feature_branch);

    let mut body = col()
        .w_full()
        .gap(if inline_dock { 8.0 } else { 11.0 })
        .min_w(0.0);

    // Action kind pills + feature branch toggle + demo switches
    let mut action_tabs = row().w_full().gap(4.0).wrap().center_y();
    for kind in StackedActionKind::ALL {
        let active = st.kind == kind;
        let btn = kit
            .interactive(
                row()
                    .px(8.0)
                    .py(4.0)
                    .gap(5.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .fill(if active { c.layer_03 } else { c.layer_02 })
                    .border(
                        1.0,
                        if active {
                            c.border_focus
                        } else {
                            c.border_muted
                        },
                    )
                    .child(
                        icon(
                            match kind {
                                StackedActionKind::Commit => &COMMIT_ICON,
                                StackedActionKind::Push => &PUSH_ICON,
                                StackedActionKind::CreatePr => &PR_ICON,
                                StackedActionKind::CommitPush => &PUSH_ICON,
                                StackedActionKind::CommitPushPr => &PR_ICON,
                            },
                            12.0,
                        )
                        .color(if active {
                            c.text_base
                        } else {
                            c.text_muted
                        }),
                    )
                    .child(
                        text(kind.label())
                            .font(if active {
                                kit.ty.small_medium
                            } else {
                                kit.ty.small
                            })
                            .color(if active { c.text_base } else { c.text_muted }),
                    ),
            )
            .role("button")
            .label(kind.label())
            .on_press(move |w: &mut Window| {
                w.pr_proto.stacked.kind = kind;
                if !kind.includes_commit() {
                    w.pr_proto.stacked.feature_branch = false;
                }
                w.pr_proto.stacked.reset_to_config();
            });
        action_tabs = action_tabs.child(btn);
    }
    body = body.child(action_tabs);

    // Options row: Create feature branch, Draft PR, Base branch, Busy-session demo, Errand-fallback demo
    let mut opts = row().w_full().gap(8.0).wrap().center_y();
    if st.kind.includes_commit() {
        opts = opts.child(toggle_pill(
            "Create feature branch",
            st.feature_branch,
            kit,
            |w| w.pr_proto.stacked.feature_branch = !w.pr_proto.stacked.feature_branch,
        ));
    }
    if st.kind.includes_pr() {
        opts = opts.child(toggle_pill("Draft pull request", st.draft_pr, kit, |w| {
            w.pr_proto.stacked.draft_pr = !w.pr_proto.stacked.draft_pr;
        }));
        opts = opts.child(
            kit.interactive(
                row()
                    .px(7.0)
                    .py(3.0)
                    .gap(4.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .fill(c.layer_02)
                    .border(1.0, c.border_muted)
                    .child(text("Base:").font(kit.ty.small).color(c.text_muted))
                    .child(
                        text(st.base_branch)
                            .font(kit.ty.small_medium)
                            .color(c.text_base),
                    )
                    .child(icon(&CHEVRON_DOWN_ICON, 11.0).color(c.icon_muted)),
            )
            .role("button")
            .label("Switch base branch")
            .on_press(|w: &mut Window| {
                w.pr_proto.stacked.base_branch = if w.pr_proto.stacked.base_branch == "main" {
                    "release/0.9"
                } else {
                    "main"
                };
            }),
        );
    }
    opts = opts.child(el().grow(1.0));
    opts = opts.child(toggle_pill(
        "Demo: busy session",
        st.busy_worktree_session,
        kit,
        |w| w.pr_proto.stacked.busy_worktree_session = !w.pr_proto.stacked.busy_worktree_session,
    ));
    opts = opts.child(toggle_pill(
        "Demo: fallback copy",
        st.errand_fallback_notice,
        kit,
        |w| {
            w.pr_proto.stacked.errand_fallback_notice = !w.pr_proto.stacked.errand_fallback_notice;
            if w.pr_proto.stacked.errand_fallback_notice {
                w.pr_proto.stacked.commit_subject =
                    TextEdit::new("Update 4 files on feat/github-pr-watches");
                w.pr_proto.stacked.pr_title = TextEdit::new("feat/github-pr-watches");
            } else {
                w.pr_proto.stacked.commit_subject = TextEdit::new(
                    "feat(watches): poll server-run pull request watches without pinning providers",
                );
                w.pr_proto.stacked.pr_title =
                    TextEdit::new("Server-run pull request watches and Monitoring reconciliation");
            }
        },
    ));
    body = body.child(opts);

    // Shared-checkout safety refusal banner (#1049)
    if busy_blocks_commit {
        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.warning.bg)
                .border(1.0, c.warning.icon.alpha(0.35))
                .child(icon(&ALERT_ICON, 14.0).color(c.warning.icon))
                .child(
                    text("Another session in this worktree is working (\"Audit TLS proxy routes\"). Wait for it to finish, use a managed worktree, or run Push / Create PR alone.")
                        .font(kit.ty.small)
                        .color(c.warning.fg)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }

    // Quiet Errand fallback notice (#1049)
    if st.errand_fallback_notice {
        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(7.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.info.bg)
                .border(1.0, c.info.icon.alpha(0.28))
                .child(icon(&SPARKLE_ICON, 13.0).color(c.info.icon))
                .child(
                    text("Errand timed out — filled a deterministic fallback draft. Edit freely or retry generation.")
                        .font(kit.ty.small)
                        .color(c.info.fg)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }

    // File selection + editable copy fields (shown while configuring, or condensed while running)
    if st.lifecycle == RunLifecycle::Configuring {
        if st.kind.includes_commit() {
            // File selection toggle: All changes (`git add -A`) vs Select files (isolated GIT_INDEX_FILE)
            let selected_count = st.files.iter().filter(|f| f.selected).count();
            let scope_row = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text("Files to commit")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(el().grow(1.0))
                .child(toggle_pill(
                    "All changes (git add -A)",
                    !st.select_specific_files,
                    kit,
                    |w| w.pr_proto.stacked.select_specific_files = false,
                ))
                .child(toggle_pill(
                    &format!("Selected ({selected_count}/{})", st.files.len()),
                    st.select_specific_files,
                    kit,
                    |w| w.pr_proto.stacked.select_specific_files = true,
                ));
            body = body.child(scope_row);

            if st.select_specific_files {
                let mut file_list = col()
                    .w_full()
                    .padding(6.0)
                    .gap(3.0)
                    .radius(kit.radius.md)
                    .fill(c.bg_base)
                    .border(1.0, c.border_muted)
                    .child(
                        text("Commits selected paths via an isolated temporary GIT_INDEX_FILE — existing staged index changes stay untouched.")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .px(4.0)
                            .pb(2.0),
                    );
                for (idx, file) in st.files.iter().enumerate() {
                    let checked = file.selected;
                    let row_el = kit
                        .interactive(
                            row()
                                .w_full()
                                .px(6.0)
                                .py(3.0)
                                .gap(7.0)
                                .center_y()
                                .radius(kit.radius.sm)
                                .child(
                                    row()
                                        .size(13.0, 13.0)
                                        .center()
                                        .radius(3.0)
                                        .fill(if checked { c.info.icon } else { c.layer_02 })
                                        .border(
                                            1.0,
                                            if checked { c.info.icon } else { c.border_base },
                                        )
                                        .children(
                                            checked
                                                .then(|| icon(&CHECK_ICON, 10.0).color(c.bg_base)),
                                        ),
                                )
                                .child(text(file.status).font(kit.ty.small_medium).color(
                                    if file.status == "A" {
                                        c.success.icon
                                    } else {
                                        c.warning.icon
                                    },
                                ))
                                .child(
                                    text(file.path)
                                        .font(kit.ty.small)
                                        .color(c.text_base)
                                        .truncate()
                                        .grow(1.0),
                                )
                                .child(
                                    text(format!("+{}", file.added))
                                        .font(kit.ty.small)
                                        .color(c.success.icon),
                                )
                                .child(
                                    text(format!("-{}", file.removed))
                                        .font(kit.ty.small)
                                        .color(c.danger.icon),
                                ),
                        )
                        .role("checkbox")
                        .label(file.path)
                        .on_press(move |w: &mut Window| {
                            if let Some(f) = w.pr_proto.stacked.files.get_mut(idx) {
                                f.selected = !f.selected;
                            }
                        });
                    file_list = file_list.child(row_el);
                }
                body = body.child(file_list);
            }

            // Editable Errand-generated commit message
            let commit_head = row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text("Commit message")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    text("· Conventional Commits")
                        .font(kit.ty.small)
                        .color(c.text_faint),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new("Regenerate")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.pr_proto.stacked.errand_fallback_notice = false;
                            w.pr_proto.stacked.commit_subject = TextEdit::new(
                                "feat(watches): add durable PR watch sweeper and Monitoring hold gate",
                            );
                        })
                        .build(kit),
                );
            body = body.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(commit_head)
                    .child(styled_input(
                        &st.commit_subject,
                        "Commit summary…",
                        "proto-stacked-commit-subject",
                        false,
                        kit,
                        |w: &mut Window| &mut w.pr_proto.stacked.commit_subject,
                    ))
                    .child(styled_input(
                        &st.commit_body,
                        "Optional commit body…",
                        "proto-stacked-commit-body",
                        true,
                        kit,
                        |w: &mut Window| &mut w.pr_proto.stacked.commit_body,
                    )),
            );
        }

        if st.kind.includes_pr() {
            let pr_head = row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text("Pull request draft")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    row()
                        .px(5.0)
                        .py(1.0)
                        .radius(kit.radius.sm)
                        .fill(c.layer_02)
                        .child(
                            text(".github/PULL_REQUEST_TEMPLATE.md")
                                .font(kit.ty.small)
                                .color(c.text_faint),
                        ),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new("Regenerate")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.pr_proto.stacked.errand_fallback_notice = false;
                            w.pr_proto.stacked.pr_title = TextEdit::new(
                                "Server-run pull request watches & Monitoring hold reconciliation",
                            );
                        })
                        .build(kit),
                );
            body = body.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(pr_head)
                    .child(styled_input(
                        &st.pr_title,
                        "Pull request title…",
                        "proto-stacked-pr-title",
                        false,
                        kit,
                        |w: &mut Window| &mut w.pr_proto.stacked.pr_title,
                    ))
                    .child(styled_input(
                        &st.pr_body,
                        "Pull request description…",
                        "proto-stacked-pr-body",
                        true,
                        kit,
                        |w: &mut Window| &mut w.pr_proto.stacked.pr_body,
                    )),
            );
        }
    }

    // Live Phase Progress & Hook Output Log (when running, failed, cancelled, or succeeded)
    if st.lifecycle != RunLifecycle::Configuring {
        let mut stepper = row().w_full().gap(6.0).wrap().center_y();
        for (phase_name, phase_state) in st.phase_states() {
            let (fg, bg) = match phase_state {
                PhaseState::Succeeded => (c.success.icon, c.success.bg),
                PhaseState::Running => (c.info.icon, c.info.bg),
                PhaseState::Failed => (c.danger.icon, c.danger.bg),
                PhaseState::Cancelled => (c.warning.icon, c.warning.bg),
                PhaseState::Pending | PhaseState::Skipped => (c.text_faint, c.layer_02),
            };
            let lead = match phase_state {
                PhaseState::Running => Spinner::new().size(10.0).color(fg).build(kit),
                PhaseState::Succeeded => icon(&CHECK_ICON, 11.0).color(fg),
                PhaseState::Failed => icon(&CLOSE_CIRCLE_ICON, 11.0).color(fg),
                _ => el().size(6.0, 6.0).radius(3.0).fill(fg),
            };
            stepper = stepper.child(
                row()
                    .px(7.0)
                    .py(3.0)
                    .gap(5.0)
                    .center_y()
                    .radius(999.0)
                    .fill(bg)
                    .child(lead)
                    .child(text(phase_name).font(kit.ty.small_medium).color(fg)),
            );
        }
        body = body.child(stepper);

        // Sanitized hook_output log box
        let mut log_col = col()
            .w_full()
            .padding(8.0)
            .gap(2.5)
            .radius(kit.radius.md)
            .fill(c.bg_base)
            .border(1.0, c.border_base);
        for line in &st.hook_log_lines {
            let line_color = if line.starts_with("[error]") || line.contains("FAIL") {
                c.danger.fg
            } else if line.starts_with("[cancelled]") {
                c.warning.fg
            } else if line.starts_with("[phase]") || line.starts_with("[retry]") {
                c.info.fg
            } else {
                c.text_muted
            };
            log_col = log_col.child(
                text(line.clone())
                    .font(kit.ty.mono)
                    .color(line_color)
                    .wrap(),
            );
        }
        body = body.child(log_col);

        // Partial-failure recovery callout (never roll back!)
        if st.lifecycle == RunLifecycle::FailedAtPush {
            body = body.child(
                row()
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .gap(8.0)
                    .center_y()
                    .radius(kit.radius.md)
                    .fill(c.danger.bg)
                    .border(1.0, c.danger.icon.alpha(0.35))
                    .child(icon(&ALERT_ICON, 13.0).color(c.danger.icon))
                    .child(
                        text("Commit 9a4f1c2 succeeded and was kept (no rollback). Fix the pre-push hook or retry from Push.")
                            .font(kit.ty.small)
                            .color(c.danger.fg)
                            .wrap()
                            .grow(1.0),
                    ),
            );
        } else if st.lifecycle == RunLifecycle::Succeeded {
            let done_msg = match st.created_pr_number {
                Some(n) => format!("Done — commit 9a4f1c2 pushed and pull request #{n} linked."),
                None => "Done — commit 9a4f1c2 pushed to origin.".to_owned(),
            };
            body = body.child(
                row()
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .gap(8.0)
                    .center_y()
                    .radius(kit.radius.md)
                    .fill(c.success.bg)
                    .child(icon(&CHECK_ICON, 13.0).color(c.success.icon))
                    .child(
                        text(done_msg)
                            .font(kit.ty.small_medium)
                            .color(c.success.fg)
                            .grow(1.0),
                    ),
            );
        }
    }

    // Action footer buttons
    let mut footer = row().w_full().gap(6.0).center_y();
    match st.lifecycle {
        RunLifecycle::Configuring => {
            footer = footer
                .child(
                    text("Git hooks honored (5m timeout, cancellable)")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .grow(1.0),
                )
                .child(
                    Button::new("Simulate push failure")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(busy_blocks_commit)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.fail_at_push())
                        .build(kit),
                )
                .child(
                    Button::new(st.kind.label())
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .disabled(busy_blocks_commit)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.start_running())
                        .build(kit),
                );
        }
        RunLifecycle::RunningHooks => {
            footer = footer
                .child(
                    text("Streaming hook output (512-line ring buffer)…")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .grow(1.0),
                )
                .child(
                    Button::new("Simulate failure")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.fail_at_push())
                        .build(kit),
                )
                .child(
                    Button::new("Finish")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.retry_from_push())
                        .build(kit),
                )
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Danger)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.cancel_run())
                        .build(kit),
                );
        }
        RunLifecycle::FailedAtPush | RunLifecycle::Cancelled => {
            footer = footer
                .child(
                    Button::new("Edit options")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.reset_to_config())
                        .build(kit),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new("Retry from push")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.retry_from_push())
                        .build(kit),
                );
        }
        RunLifecycle::Succeeded => {
            footer = footer
                .child(el().grow(1.0))
                .child(
                    Button::new("Run another")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.pr_proto.stacked.reset_to_config())
                        .build(kit),
                )
                .child(
                    Button::new("Done")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.pr_proto.stacked.open = false;
                            w.pr_proto.dock_expanded = false;
                            w.pr_proto.stacked.reset_to_config();
                        })
                        .build(kit),
                );
        }
    }
    body.child(footer)
}

pub(crate) fn view_stacked_modal(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.pr_proto.stacked.open {
        return;
    }
    let kit = &styles.kit;
    let c = &kit.c;

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(icon(&BRANCH_ICON, 15.0).color(c.icon_base))
        .child(
            text("Git actions")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text(format!(
                "· {} · {} changed files (+{} -{})",
                window.pr_proto.branch_name,
                window.pr_proto.changed_files,
                window.pr_proto.additions,
                window.pr_proto.deletions
            ))
            .font(kit.ty.small)
            .color(c.text_muted)
            .truncate()
            .grow(1.0),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Close git actions")
                .on_press(|w: &mut Window| w.pr_proto.stacked.open = false)
                .build(kit),
        );

    let panel = col()
        .key("proto-stacked-modal")
        .role("dialog")
        .label("Git actions")
        .w_full()
        .max_w(660.0)
        .max_h(640.0)
        .radius(12.0)
        .fill(c.layer_01)
        .child(header)
        .child(
            col()
                .w_full()
                .min_h(0.0)
                .shrink()
                .scroll(ScrollSpec::default())
                .padding(16.0)
                .child(stacked_action_body(window, styles, false)),
        );
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, |w: &mut Window, _| w.pr_proto.stacked.open = false)
        .modal_click_outside(true);

    push_modal(panel, "proto-stacked", kit, layer);
}

// ---------------------------------------------------------------------------
// 4. Worktree Selector with "Checkout pull request…" row + PR Checkout Modal
// ---------------------------------------------------------------------------

pub(crate) fn view_worktree_selector_modal(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.pr_proto.worktree_selector_open {
        return;
    }
    let kit = &styles.kit;
    let c = &kit.c;

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text("Choose worktree")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Close worktree selector")
                .on_press(|w: &mut Window| w.pr_proto.worktree_selector_open = false)
                .build(kit),
        );

    let current = row()
        .w_full()
        .px(14.0)
        .py(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text("Current: shaman · feat/github-pr-watches (managed worktree)")
                .font(kit.ty.small)
                .color(c.text_muted),
        );

    let checkout_pr_row = kit
        .interactive(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.info.bg)
                .border(1.0, c.info.icon.alpha(0.3))
                .child(icon(&PR_ICON, 14.0).color(c.info.icon))
                .child(
                    col()
                        .grow(1.0)
                        .gap(1.0)
                        .child(
                            text("Checkout pull request…")
                                .font(kit.ty.ui_medium)
                                .color(c.text_base),
                        )
                        .child(
                            text("Resolve a PR by #number or URL into a local checkout or managed worktree")
                                .font(kit.ty.small)
                                .color(c.text_muted),
                        ),
                )
                .child(
                    text("/checkout-pr")
                        .font(kit.ty.mono)
                        .color(c.text_faint),
                ),
        )
        .key("proto-wt-checkout-pr-row")
        .role("button")
        .label("Checkout pull request")
        .on_press(|w: &mut Window| w.pr_proto.open_checkout());

    let wt_row = |title: &str, detail: &str, badge: Option<&str>| {
        let mut r = row()
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .child(icon(&BRANCH_ICON, 13.0).color(c.icon_muted))
            .child(
                col()
                    .grow(1.0)
                    .gap(1.0)
                    .child(text(title).font(kit.ty.ui).color(c.text_base))
                    .child(text(detail).font(kit.ty.small).color(c.text_muted)),
            );
        if let Some(b) = badge {
            r = r.child(
                row()
                    .px(6.0)
                    .py(1.5)
                    .radius(kit.radius.sm)
                    .fill(c.layer_02)
                    .child(text(b).font(kit.ty.small).color(c.text_muted)),
            );
        }
        r
    };

    let list = col()
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .child(wt_row(
            "New worktree",
            "Create a managed worktree on submit",
            None,
        ))
        .child(checkout_pr_row)
        .child(el().w_full().h(1.0).my(4.0).fill(c.border_muted))
        .child(wt_row(
            "main",
            "~/Projects/shaman · main worktree",
            Some("4 changed"),
        ))
        .child(wt_row(
            "feat/github-pr-watches",
            ".worktrees/pr-142-github-pr-watches",
            Some("PR #142 · current"),
        ))
        .child(wt_row(
            "feat/pairing-forge-wire",
            ".worktrees/pairing-forge-wire",
            Some("PR #139"),
        ));

    let panel = col()
        .key("proto-worktree-selector")
        .role("dialog")
        .label("Choose worktree")
        .w_full()
        .max_w(580.0)
        .radius(12.0)
        .fill(c.layer_01)
        .child(header)
        .child(current)
        .child(list);
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, |w: &mut Window, _| {
            w.pr_proto.worktree_selector_open = false;
        })
        .modal_click_outside(true);

    push_modal(panel, "proto-wt-selector", kit, layer);
}

pub(crate) fn view_checkout_modal(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.pr_proto.checkout.open {
        return;
    }
    let kit = &styles.kit;
    let c = &kit.c;
    let co = &window.pr_proto.checkout;
    let selected = co.selected();

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(icon(&PR_ICON, 15.0).color(c.icon_base))
        .child(
            text("Checkout pull request")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Close checkout pull request")
                .on_press(|w: &mut Window| w.pr_proto.checkout.open = false)
                .build(kit),
        );

    // Quick sample chips so reviewer can test fork writable, fork read-only, existing worktree, merged
    let mut samples = row().w_full().gap(5.0).wrap().center_y();
    for (idx, cand) in co.candidates.iter().enumerate() {
        let active = idx == co.selected_idx;
        let tag = if cand.is_fork {
            if cand.maintainer_can_modify {
                format!("#{} Fork (writable)", cand.number)
            } else {
                format!("#{} Fork (read-only)", cand.number)
            }
        } else if cand.existing_worktree.is_some() {
            format!("#{} Existing worktree", cand.number)
        } else {
            format!("#{} {}", cand.number, cand.state.label())
        };
        samples = samples.child(toggle_pill(&tag, active, kit, move |w| {
            w.pr_proto.checkout.pick_candidate(idx);
        }));
    }

    // Resolved PR card
    let mut resolved_card = col()
        .w_full()
        .padding(11.0)
        .gap(6.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(pr_state_pill(selected.state, styles))
                .child(
                    text(format!("{} #{}", selected.repo, selected.number))
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(el().grow(1.0))
                .child(checks_dot(selected.checks, 6.5, kit))
                .child(
                    text(selected.checks.short())
                        .font(kit.ty.small)
                        .color(checks_color(selected.checks, kit)),
                ),
        )
        .child(
            text(selected.title)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .wrap()
                .center_y()
                .child(
                    text(format!(
                        "{} → {}",
                        selected.head_branch, selected.base_branch
                    ))
                    .font(kit.ty.mono)
                    .color(c.text_muted),
                )
                .child(text("·").font(kit.ty.small).color(c.text_faint))
                .child(
                    text(format!("by @{}", selected.author))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        );

    if selected.is_fork {
        let fork_bg = if selected.maintainer_can_modify {
            c.info.bg
        } else {
            c.warning.bg
        };
        let fork_fg = if selected.maintainer_can_modify {
            c.info.fg
        } else {
            c.warning.fg
        };
        let fork_note = if selected.maintainer_can_modify {
            format!(
                "Fork PR ({}) · push enabled via URL pushRemote (maintainer edits allowed)",
                selected.fork_repo.unwrap_or("fork")
            )
        } else {
            format!(
                "Fork PR ({}) · read-only fetch (maintainer edits disabled by author)",
                selected.fork_repo.unwrap_or("fork")
            )
        };
        resolved_card = resolved_card.child(
            row()
                .w_full()
                .px(8.0)
                .py(5.0)
                .gap(6.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(fork_bg)
                .child(icon(&FORK_ICON, 12.0).color(fork_fg))
                .child(text(fork_note).font(kit.ty.small).color(fork_fg).wrap()),
        );
    }

    // Destination choices
    let mut dest_col = col().w_full().gap(5.0);
    if let Some(existing) = selected.existing_worktree {
        dest_col = dest_col.child(checkout_dest_option(
            "Reuse existing managed worktree",
            &format!("{existing} · already tracks {}", selected.head_branch),
            Some("Recommended"),
            co.destination == CheckoutDestination::ReuseWorktree,
            kit,
            |w| w.pr_proto.checkout.destination = CheckoutDestination::ReuseWorktree,
        ));
    }
    dest_col = dest_col.child(checkout_dest_option(
        "New managed worktree",
        &format!(
            "{} · base branch {}",
            selected.new_worktree_path, selected.base_branch
        ),
        if selected.existing_worktree.is_none() {
            Some("Recommended")
        } else {
            None
        },
        co.destination == CheckoutDestination::NewManagedWorktree,
        kit,
        |w| w.pr_proto.checkout.destination = CheckoutDestination::NewManagedWorktree,
    ));
    let local_desc = if selected.main_dirty {
        "~/Projects/shaman · main worktree has uncommitted changes (stash or commit first)"
    } else {
        "~/Projects/shaman · checks out branch in main worktree"
    };
    dest_col = dest_col.child(checkout_dest_option(
        "Local checkout",
        local_desc,
        if selected.main_dirty {
            Some("Dirty")
        } else {
            None
        },
        co.destination == CheckoutDestination::LocalCheckout,
        kit,
        |w| w.pr_proto.checkout.destination = CheckoutDestination::LocalCheckout,
    ));

    let body = col()
        .w_full()
        .padding(16.0)
        .gap(11.0)
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("Pull request reference")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(styled_input(
                    &co.reference_input,
                    "PR URL, gh pr checkout 159, or #159",
                    "proto-checkout-ref-input",
                    false,
                    kit,
                    |w: &mut Window| &mut w.pr_proto.checkout.reference_input,
                ))
                .child(samples),
        )
        .child(resolved_card)
        .child(
            col()
                .w_full()
                .gap(5.0)
                .child(
                    text("Checkout destination")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(dest_col),
        );

    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            text("Opens pre-populated landing with PR linked")
                .font(kit.ty.small)
                .color(c.text_faint)
                .grow(1.0),
        )
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.checkout.open = false)
                .build(kit),
        )
        .child(
            Button::new("Checkout & open landing")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.confirm_checkout())
                .build(kit),
        );

    let panel = col()
        .key("proto-checkout-modal")
        .role("dialog")
        .label("Checkout pull request")
        .w_full()
        .max_w(600.0)
        .radius(12.0)
        .fill(c.layer_01)
        .child(header)
        .child(body)
        .child(footer);
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, |w: &mut Window, _| w.pr_proto.checkout.open = false)
        .modal_click_outside(true);

    push_modal(panel, "proto-checkout", kit, layer);
}

fn checkout_dest_option(
    title: &str,
    detail: &str,
    badge: Option<&str>,
    selected: bool,
    kit: &Kit,
    on_pick: fn(&mut Window),
) -> El {
    let c = &kit.c;
    let mut inner = row()
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(if selected { c.layer_03 } else { c.bg_base })
        .border(
            1.0,
            if selected {
                c.border_focus
            } else {
                c.border_muted
            },
        )
        .child(
            row()
                .size(14.0, 14.0)
                .center()
                .radius(7.0)
                .border(1.5, if selected { c.info.icon } else { c.border_base })
                .children(selected.then(|| el().size(7.0, 7.0).radius(3.5).fill(c.info.icon))),
        )
        .child(
            col()
                .grow(1.0)
                .gap(1.0)
                .child(text(title).font(kit.ty.ui_medium).color(c.text_base))
                .child(text(detail).font(kit.ty.small).color(c.text_muted).wrap()),
        );
    if let Some(b) = badge {
        let warn = b == "Dirty";
        inner = inner.child(
            row()
                .px(6.0)
                .py(1.5)
                .radius(kit.radius.sm)
                .fill(if warn { c.warning.bg } else { c.info.bg })
                .child(text(b).font(kit.ty.small_medium).color(if warn {
                    c.warning.fg
                } else {
                    c.info.fg
                })),
        );
    }
    kit.interactive(inner)
        .role("radio")
        .label(title)
        .on_press(on_pick)
}

/// Clean pre-populated Landing handoff rendered in Main after confirming PR checkout
/// (matching #1060's clean Landing rule: NO invisible context-preamble explainer box).
pub(crate) fn view_landing_handoff(handoff: &LandingHandoff, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let fallback_prompt = format!("Work on PR #{}: {}", handoff.pr_number, handoff.pr_title);

    let mut card = col().w_full().max_w(680.0).gap(12.0).child(
        row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(
                Button::new("← Back to session")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| w.pr_proto.landing_handoff = None)
                    .build(kit),
            )
            .child(el().grow(1.0))
            .child(
                text("Prepared pull request landing")
                    .font(kit.ty.small)
                    .color(c.text_faint),
            ),
    );

    // Pending PR link pill above composer (can be detached with `×`)
    if handoff.link_attached {
        let tone = pr_state_color(handoff.pr_state, styles);
        card = card.child(
            row()
                .px(9.0)
                .py(5.0)
                .gap(6.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(icon(pr_state_icon(handoff.pr_state), 13.0).color(tone))
                .child(
                    text(format!("#{}", handoff.pr_number))
                        .font(kit.ty.small_medium)
                        .color(tone),
                )
                .child(
                    text(handoff.pr_title)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .truncate()
                        .grow(1.0),
                )
                .child(
                    row()
                        .px(5.0)
                        .py(1.0)
                        .radius(kit.radius.sm)
                        .fill(c.layer_02)
                        .child(text("checkout").font(kit.ty.small).color(c.text_faint)),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label("Detach pending pull request link")
                        .on_press(|w: &mut Window| {
                            if let Some(h) = &mut w.pr_proto.landing_handoff {
                                h.link_attached = false;
                            }
                        })
                        .build(kit),
                ),
        );
    }

    // Composer box matching Shaman's real Landing aesthetic
    let composer_box = col()
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(styled_input(
            &handoff.prompt,
            &fallback_prompt,
            "proto-landing-handoff-prompt",
            true,
            kit,
            |w: &mut Window| &mut w.pr_proto.landing_handoff.as_mut().unwrap().prompt,
        ))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text("Claude · Opus 4.6")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .child(el().grow(1.0))
                .child(
                    Button::new("Start session")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            let num = w
                                .pr_proto
                                .landing_handoff
                                .as_ref()
                                .map(|h| h.pr_number)
                                .unwrap_or(159);
                            w.pr_proto.landing_handoff = None;
                            w.pr_proto.status_note = Some(format!(
                                "Started session on checked-out PR #{num} (linked with source: checkout)."
                            ));
                        })
                        .build(kit),
                ),
        );

    // Readings strip beneath the Landing composer (matching real landing.rs)
    let readings = row()
        .w_full()
        .px(4.0)
        .gap(10.0)
        .wrap()
        .center_y()
        .child(
            row()
                .gap(4.0)
                .center_y()
                .child(icon(&BRANCH_ICON, 12.0).color(c.icon_muted))
                .child(
                    text(handoff.branch_label.clone())
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                ),
        )
        .child(
            text(handoff.worktree_label.clone())
                .font(kit.ty.small)
                .color(c.text_faint),
        )
        .child(
            row()
                .px(6.0)
                .py(1.5)
                .gap(4.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(if handoff.is_fork {
                    c.info.bg
                } else {
                    c.layer_02
                })
                .children(
                    handoff
                        .is_fork
                        .then(|| icon(&FORK_ICON, 11.0).color(c.info.fg)),
                )
                .child(
                    text(handoff.push_note)
                        .font(kit.ty.small)
                        .color(if handoff.is_fork {
                            c.info.fg
                        } else {
                            c.text_muted
                        }),
                ),
        );

    col()
        .key("proto-landing-handoff")
        .w_full()
        .h_full()
        .padding(24.0)
        .center()
        .child(card.child(composer_box).child(readings))
}

// ---------------------------------------------------------------------------
// 5. Popovers (Band Links/Watch Popover, Band Action Menu, Changes Menu) & Link Modal
// ---------------------------------------------------------------------------

pub(crate) fn view_popovers(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    let kit = &styles.kit;
    let c = &kit.c;

    // Anchored Band Links & PR Watch Popover (used in Variant C, and as Aside-shut fallback in A/B)
    if window.pr_proto.band_links_popover {
        let mut pop = col()
            .key("proto-band-links-popover")
            .w(370.0)
            .padding(10.0)
            .gap(8.0)
            .radius(kit.radius.lg)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .shadow(8.0, 24.0, c.scrim)
            .anchored("proto-band-pr-trigger", Side::Bottom, Align::End, 6.0)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(6.0)
                    .child(
                        text("Linked pull requests & issues")
                            .font(kit.ty.small_medium)
                            .color(c.text_base)
                            .grow(1.0),
                    )
                    .child(
                        Button::new("+ Link…")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(|w: &mut Window| {
                                w.pr_proto.band_links_popover = false;
                                w.pr_proto.link_modal_open = true;
                            })
                            .build(kit),
                    ),
            );

        for pr in &window.pr_proto.linked_prs {
            pop = pop.child(linked_pr_card(pr, styles, false));
        }
        if !window.pr_proto.linked_issues.is_empty() {
            pop = pop.child(el().w_full().h(1.0).fill(c.border_muted));
            for issue in &window.pr_proto.linked_issues {
                pop = pop.child(linked_issue_row(issue, kit));
            }
        }
        layer.push(
            pop.modal_tx(true, |w: &mut Window, _| {
                w.pr_proto.band_links_popover = false;
            })
            .modal_click_outside(true),
        );
    }

    // Anchored Git Actions dropdown menu (Band or Changes header)
    if window.pr_proto.band_action_menu || window.pr_proto.changes_action_menu {
        let anchor_key = if window.pr_proto.changes_action_menu {
            "proto-changes-action-trigger"
        } else {
            "proto-band-action-trigger"
        };
        let menu = col()
            .key("proto-git-action-menu")
            .w(230.0)
            .padding(5.0)
            .gap(2.0)
            .radius(kit.radius.md)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .shadow(6.0, 18.0, c.scrim)
            .anchored(anchor_key, Side::Bottom, Align::End, 6.0)
            .child(action_menu_item(
                "Commit, push & PR…",
                &PR_ICON,
                kit,
                |w| w.pr_proto.open_stacked(StackedActionKind::CommitPushPr),
            ))
            .child(action_menu_item("Commit & push…", &PUSH_ICON, kit, |w| {
                w.pr_proto.open_stacked(StackedActionKind::CommitPush)
            }))
            .child(action_menu_item("Commit…", &COMMIT_ICON, kit, |w| {
                w.pr_proto.open_stacked(StackedActionKind::Commit);
            }))
            .child(action_menu_item("Push branch", &PUSH_ICON, kit, |w| {
                w.pr_proto.open_stacked(StackedActionKind::Push);
            }))
            .child(action_menu_item(
                "Create pull request…",
                &PR_ICON,
                kit,
                |w| {
                    w.pr_proto.open_stacked(StackedActionKind::CreatePr);
                },
            ))
            .child(el().w_full().h(1.0).my(3.0).fill(c.border_muted))
            .child(action_menu_item(
                "Link pull request or issue…",
                &LINK_ICON,
                kit,
                |w| {
                    w.pr_proto.close_popovers();
                    w.pr_proto.link_modal_open = true;
                },
            ))
            .child(action_menu_item(
                "Checkout pull request…",
                &BRANCH_ICON,
                kit,
                |w| w.pr_proto.open_checkout(),
            ));
        layer.push(
            menu.modal_tx(true, |w: &mut Window, _| w.pr_proto.close_popovers())
                .modal_click_outside(true),
        );
    }
}

fn action_menu_item(
    label: &str,
    ic: &'static rune::Icon,
    kit: &Kit,
    on_pick: fn(&mut Window),
) -> El {
    kit.interactive(
        row()
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(7.0)
            .center_y()
            .radius(kit.radius.sm)
            .child(icon(ic, 13.0).color(kit.c.icon_muted))
            .child(text(label).font(kit.ty.ui).color(kit.c.text_base)),
    )
    .role("menuitem")
    .label(label)
    .on_press(on_pick)
}

pub(crate) fn view_link_modal(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.pr_proto.link_modal_open {
        return;
    }
    let kit = &styles.kit;
    let c = &kit.c;

    let panel = col()
        .key("proto-link-modal")
        .role("dialog")
        .label("Link pull request or issue")
        .w_full()
        .max_w(440.0)
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .fill(c.layer_01)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(7.0)
                .child(icon(&LINK_ICON, 14.0).color(c.icon_base))
                .child(
                    text("Link pull request or issue")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base)
                        .grow(1.0),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Close")
                        .on_press(|w: &mut Window| w.pr_proto.link_modal_open = false)
                        .build(kit),
                ),
        )
        .child(styled_input(
            &window.pr_proto.link_input,
            "Paste a GitHub PR/Issue URL or #number…",
            "proto-link-input",
            false,
            kit,
            |w: &mut Window| &mut w.pr_proto.link_input,
        ))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .child(
                    Button::new("+ Link PR #159")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            if !w.pr_proto.linked_prs.iter().any(|p| p.number == 159) {
                                w.pr_proto.linked_prs.push(LinkedPr {
                                    number: 159,
                                    repo: "jake-tucker/shaman",
                                    title: "Fix outbound TLS proxy bypass on macOS for GHES hosts",
                                    state: PrState::Open,
                                    head_branch: "fix-tls-proxy",
                                    base_branch: "main",
                                    author: "mira-chen",
                                    checks: PrChecksState::Passing,
                                    review: PrReviewDecision::ReviewRequired,
                                    mergeability: PrMergeability::Mergeable,
                                    additions: 62,
                                    deletions: 14,
                                    changed_files: 3,
                                    source: "manual",
                                    watch: None,
                                    expanded_checks: false,
                                });
                            }
                            w.pr_proto.link_modal_open = false;
                            w.pr_proto.status_note = Some("Linked pull request #159.".to_owned());
                        })
                        .build(kit),
                )
                .child(
                    Button::new("+ Link issue #1049")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            if !w
                                .pr_proto
                                .linked_issues
                                .iter()
                                .any(|i| i.display_key == "#1049")
                            {
                                w.pr_proto.linked_issues.push(LinkedIssue {
                                    display_key: "#1049",
                                    repo: "jake-tucker/shaman",
                                    title: "Stacked git actions, Errand copy generation, PR checkout",
                                    state_label: "Done",
                                    is_open: false,
                                    source: "manual",
                                });
                            }
                            w.pr_proto.link_modal_open = false;
                            w.pr_proto.status_note = Some("Linked issue #1049.".to_owned());
                        })
                        .build(kit),
                ),
        );
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, |w: &mut Window, _| w.pr_proto.link_modal_open = false)
        .modal_click_outside(true);

    push_modal(panel, "proto-link", kit, layer);
}

// ---------------------------------------------------------------------------
// 6. Floating Bottom-Center Variant Switcher Bar (`UI.md` + quick scenarios)
// ---------------------------------------------------------------------------

pub(crate) fn view_floating_switcher(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;
    let variant = window.pr_proto.variant;
    let density = window.model.settings().sidebar.row_density;
    let density_label = match density {
        SidebarRowDensity::Detailed => "Detailed",
        SidebarRowDensity::Balanced => "Balanced",
        SidebarRowDensity::Compact => "Compact",
    };
    let aside_open = window.panes.aside.is_open();

    let bar = row()
        .key("proto-pr-switcher-bar")
        .px(10.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .radius(999.0)
        .fill(c.layer_01)
        .border(1.0, c.border_focus.alpha(0.65))
        .shadow(6.0, 20.0, c.scrim)
        // Left arrow
        .child(
            Button::new("←")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.pr_proto.close_popovers();
                    w.pr_proto.variant = w.pr_proto.variant.prev();
                })
                .build(kit)
                .key("proto-pr-prev"),
        )
        // Current variant label
        .child(
            row()
                .px(6.0)
                .gap(5.0)
                .center_y()
                .child(
                    row()
                        .px(5.0)
                        .py(1.0)
                        .radius(kit.radius.sm)
                        .fill(c.info.bg)
                        .child(
                            text(variant.code())
                                .font(kit.ty.small_medium)
                                .color(c.info.fg),
                        ),
                )
                .child(
                    text(variant.label())
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                ),
        )
        // Right arrow
        .child(
            Button::new("→")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.pr_proto.close_popovers();
                    w.pr_proto.variant = w.pr_proto.variant.next();
                })
                .build(kit)
                .key("proto-pr-next"),
        )
        .child(el().w(1.0).h(16.0).fill(c.border_base))
        // Quick scenario buttons to test every requirement of #1061 in one click
        .child(
            Button::new(format!("Rows: {density_label}"))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(super::cycle_sidebar_density)
                .build(kit),
        )
        .child(
            Button::new(if aside_open {
                "Shut aside"
            } else {
                "Open aside"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| w.panes.toggle_aside())
            .build(kit),
        )
        .child(
            Button::new("Stacked action")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.pr_proto.open_stacked(StackedActionKind::CommitPushPr);
                })
                .build(kit),
        )
        .child(
            Button::new("Worktree / PR")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.pr_proto.close_popovers();
                    w.pr_proto.worktree_selector_open = !w.pr_proto.worktree_selector_open;
                })
                .build(kit),
        )
        .child(
            Button::new("Checkout PR")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.open_checkout())
                .build(kit),
        );

    layer.push(
        col()
            .key("proto-pr-switcher-anchor")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pb(12.0)
            .justify_end()
            .items_center()
            .child(bar),
    );
}

// ---------------------------------------------------------------------------
// Tiny helpers
// ---------------------------------------------------------------------------

fn styled_input(
    edit: &TextEdit,
    placeholder: &str,
    key: &'static str,
    multiline: bool,
    kit: &Kit,
    lens: fn(&mut Window) -> &mut TextEdit,
) -> El {
    let c = &kit.c;
    let mut field = text_input(edit, kit.ty.ui)
        .key(key)
        .label(placeholder.to_owned())
        .w_full()
        .px(9.0)
        .py(6.0)
        .radius(kit.radius.sm)
        .fill(c.bg_base)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                c.border_base
            },
        )
        .color(c.text_base)
        .caret(c.text_base, kit.selection())
        .placeholder(placeholder.to_owned(), c.text_faint)
        .on_edit(lens);
    if multiline {
        field = field.min_h(58.0);
    } else {
        field = field.single_line();
    }
    field
}

fn toggle_pill(
    label: &str,
    active: bool,
    kit: &Kit,
    on_press: impl Fn(&mut Window) + 'static,
) -> El {
    let c = &kit.c;
    kit.interactive(
        row()
            .px(7.0)
            .py(3.0)
            .radius(kit.radius.sm)
            .fill(if active { c.info.bg } else { c.layer_02 })
            .border(
                1.0,
                if active {
                    c.info.icon.alpha(0.45)
                } else {
                    c.border_muted
                },
            )
            .child(
                text(label.to_owned())
                    .font(if active {
                        kit.ty.small_medium
                    } else {
                        kit.ty.small
                    })
                    .color(if active { c.info.fg } else { c.text_muted }),
            ),
    )
    .role("button")
    .label(label.to_owned())
    .on_press(on_press)
}

fn push_modal(panel: El, prefix: &str, kit: &Kit, layer: &mut Vec<El>) {
    layer.push(
        el().key(format!("{prefix}-scrim"))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(kit.c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key(format!("{prefix}-layer"))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}
