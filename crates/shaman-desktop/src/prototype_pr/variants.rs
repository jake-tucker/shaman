//! Four structurally different layouts for Desktop in-Session PR workflows, status badges,
//! Aside links, and PR watches (#1061):
//! - **A (`T3ThreadDetails`)**: T3-inspired Git Actions split control at top of Aside + flat
//!   Pull requests / Issues rows above real Subagents/Changes/Context.
//! - **B (`AsideLinksAndChangesHeader`)**: Unified Aside `Links` section (PRs + Issues + inline
//!   watch bar) + `Commit & PR ▾` split trigger inside the real `Changes` section header.
//! - **C (`BandActionBarAndPopovers`)**: Untouched Aside; Band holds `#142 ● 👁 checks ▾` Links/
//!   Watch popover trigger + split `Commit, push & PR | ▾` action bar.
//! - **D (`ComposerDockAndSplitAside`)**: Expandable Git & PR dock at the foot of Main (inline
//!   stacked-action & streaming hook log, zero modal) + separate `Pull requests` and `Issues`
//!   sections in the Aside.

use rune::{El, ScrollSpec, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};

use crate::theme::Styles;
use crate::window::Window;

use super::shared::{
    checks_color, checks_dot, linked_issue_row, linked_pr_card, pr_state_color, pr_state_icon,
    stacked_action_body, view_landing_handoff, watch_cue_icon,
};
use super::{
    BRANCH_ICON, CHEVRON_DOWN_ICON, COMMIT_ICON, EYE_ICON, EYE_OFF_ICON, ISSUE_ICON, LINK_ICON,
    PR_ICON, PUSH_ICON, PrVariant, StackedActionKind,
};

// ---------------------------------------------------------------------------
// Band integration (beside Checkout State + trailing action/fallback cluster)
// ---------------------------------------------------------------------------

/// Compact PR status chip placed right beside `Checkout State` in the Band.
pub(crate) fn view_band_after_checkout(window: &Window, styles: &Styles) -> Option<El> {
    if !window.pr_proto.active {
        return None;
    }
    // Variant C places the richer PR/Watch trigger in the trailing cluster instead of duplicating
    // beside Checkout State.
    if window.pr_proto.variant == PrVariant::BandActionBarAndPopovers {
        return None;
    }
    let pr = window.pr_proto.primary_pr()?;
    let kit = &styles.kit;
    let tone = pr_state_color(pr.state, styles);

    let mut chip = row()
        .px(6.0)
        .py(2.0)
        .gap(4.0)
        .center_y()
        .radius(kit.radius.sm)
        .fill(tone.alpha(0.11))
        .border(1.0, tone.alpha(0.24))
        .child(icon(pr_state_icon(pr.state), 11.5).color(tone))
        .child(
            text(format!("#{}", pr.number))
                .font(kit.ty.small_medium)
                .color(tone),
        )
        .child(checks_dot(pr.checks, 6.0, kit));

    if let Some(watch) = &pr.watch {
        chip = chip.child(watch_cue_icon(watch.holding, kit));
    }

    let extra_count = window.pr_proto.linked_prs.len().saturating_sub(1);
    if extra_count > 0 {
        chip = chip.child(
            text(format!("+{extra_count}"))
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        );
    }

    let aside_shut = !window.panes.aside.is_open();
    Some(
        kit.interactive(chip)
            .key("proto-band-pr-trigger")
            .role("button")
            .label(format!("Pull request #{}", pr.number))
            .help(if aside_shut {
                "Open linked pull requests and watches"
            } else {
                "Toggle linked pull requests popover"
            })
            .on_press(|w: &mut Window| {
                w.pr_proto.band_action_menu = false;
                w.pr_proto.changes_action_menu = false;
                w.pr_proto.band_links_popover = !w.pr_proto.band_links_popover;
            }),
    )
}

/// Trailing Band cluster:
/// - Variant C: always renders `#142 ● 👁 checks ▾` Links/Watch popover trigger + split
///   `Commit, push & PR | ▾` button.
/// - Variants A, B, D: stay quiet while Aside is open, and promote compact Band fallback controls
///   when the Aside is shut so PR status, watches, and stacked actions never disappear!
pub(crate) fn view_band_trailing(window: &Window, styles: &Styles) -> Vec<El> {
    if !window.pr_proto.active {
        return Vec::new();
    }
    let kit = &styles.kit;
    let c = &kit.c;
    let aside_open = window.panes.aside.is_open();
    let variant = window.pr_proto.variant;

    let mut items = Vec::new();

    if variant == PrVariant::BandActionBarAndPopovers {
        if let Some(pr) = window.pr_proto.primary_pr() {
            let tone = pr_state_color(pr.state, styles);
            let mut pr_btn = row()
                .px(7.0)
                .py(3.0)
                .gap(5.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(if window.pr_proto.band_links_popover {
                    c.layer_03
                } else {
                    c.layer_02
                })
                .border(1.0, c.border_base)
                .child(icon(pr_state_icon(pr.state), 12.0).color(tone))
                .child(
                    text(format!("#{}", pr.number))
                        .font(kit.ty.small_medium)
                        .color(tone),
                )
                .child(checks_dot(pr.checks, 6.0, kit));
            if let Some(watch) = &pr.watch {
                pr_btn = pr_btn.child(watch_cue_icon(watch.holding, kit)).child(
                    text(watch.until.label())
                        .font(kit.ty.small)
                        .color(if watch.holding {
                            c.info.fg
                        } else {
                            c.text_muted
                        }),
                );
            }
            let extra = window.pr_proto.linked_prs.len().saturating_sub(1)
                + window.pr_proto.linked_issues.len();
            if extra > 0 {
                pr_btn = pr_btn.child(
                    text(format!("+{extra}"))
                        .font(kit.ty.small)
                        .color(c.text_faint),
                );
            }
            pr_btn = pr_btn.child(icon(&CHEVRON_DOWN_ICON, 11.0).color(c.icon_muted));
            items.push(
                kit.interactive(pr_btn)
                    .key("proto-band-pr-trigger")
                    .role("button")
                    .label("Linked pull requests and watches")
                    .on_press(|w: &mut Window| {
                        w.pr_proto.band_action_menu = false;
                        w.pr_proto.band_links_popover = !w.pr_proto.band_links_popover;
                    }),
            );
        } else if let Some(issue) = window.pr_proto.linked_issues.first() {
            let tone = if issue.is_open {
                c.success.icon
            } else {
                c.text_muted
            };
            let issue_btn = row()
                .px(7.0)
                .py(3.0)
                .gap(5.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(if window.pr_proto.band_links_popover {
                    c.layer_03
                } else {
                    c.layer_02
                })
                .border(1.0, c.border_base)
                .child(icon(&ISSUE_ICON, 12.0).color(tone))
                .child(
                    text(issue.display_key)
                        .font(kit.ty.small_medium)
                        .color(tone),
                )
                .child(icon(&CHEVRON_DOWN_ICON, 11.0).color(c.icon_muted));
            items.push(
                kit.interactive(issue_btn)
                    .key("proto-band-pr-trigger")
                    .role("button")
                    .label("Linked issues")
                    .on_press(|w: &mut Window| {
                        w.pr_proto.band_action_menu = false;
                        w.pr_proto.band_links_popover = !w.pr_proto.band_links_popover;
                    }),
            );
        }
        // Context-aware primary label: Commit & push when dirty with an open PR, else Commit, push & PR / Push / Create PR.
        let has_open_pr = window
            .pr_proto
            .primary_pr()
            .is_some_and(|p| matches!(p.state, super::PrState::Open | super::PrState::Draft));
        let (smart_label, smart_kind) = if window.pr_proto.changed_files > 0 {
            if has_open_pr {
                ("Commit & push", StackedActionKind::CommitPush)
            } else {
                ("Commit, push & PR", StackedActionKind::CommitPushPr)
            }
        } else if window.pr_proto.ahead_count > 0 {
            ("Push", StackedActionKind::Push)
        } else if !has_open_pr {
            ("Create PR", StackedActionKind::CreatePr)
        } else {
            ("Commit & PR", StackedActionKind::CommitPushPr)
        };
        items.push(split_git_action_button_kind(
            smart_label,
            smart_kind,
            "proto-band-action-trigger",
            false,
            kit,
        ));
    } else if !aside_open {
        // Aside-shut fallback: compact Git actions split button (PR chip is already clickable beside Checkout State)
        items.push(split_git_action_button(
            "Commit & PR",
            "proto-band-action-trigger",
            false,
            kit,
        ));
    }

    items
}

/// Split button (`Primary action | ▾`) used in Band (Variant C / Aside-shut) and Changes header (Variant B).
pub(crate) fn split_git_action_button(
    primary_label: &str,
    anchor_key: &'static str,
    for_changes_header: bool,
    kit: &Kit,
) -> El {
    split_git_action_button_kind(
        primary_label,
        StackedActionKind::CommitPushPr,
        anchor_key,
        for_changes_header,
        kit,
    )
}

fn split_git_action_button_kind(
    primary_label: &str,
    primary_kind: StackedActionKind,
    anchor_key: &'static str,
    for_changes_header: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let primary = kit
        .interactive(
            row()
                .px(7.0)
                .py(3.0)
                .gap(4.0)
                .center_y()
                .child(icon(&COMMIT_ICON, 11.5).color(c.icon_base))
                .child(
                    text(primary_label.to_owned())
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                ),
        )
        .role("button")
        .label(primary_label.to_owned())
        .on_press(move |w: &mut Window| {
            w.pr_proto.open_stacked(primary_kind);
        });

    let chevron = kit
        .interactive(
            row()
                .px(4.0)
                .py(3.0)
                .center_y()
                .child(icon(&CHEVRON_DOWN_ICON, 11.0).color(c.icon_muted)),
        )
        .role("button")
        .label("Git action options")
        .on_press(move |w: &mut Window| {
            w.pr_proto.band_links_popover = false;
            if for_changes_header {
                w.pr_proto.band_action_menu = false;
                w.pr_proto.changes_action_menu = !w.pr_proto.changes_action_menu;
            } else {
                w.pr_proto.changes_action_menu = false;
                w.pr_proto.band_action_menu = !w.pr_proto.band_action_menu;
            }
        });

    row()
        .key(anchor_key)
        .center_y()
        .radius(kit.radius.sm)
        .fill(c.layer_02)
        .border(1.0, c.border_base)
        .child(primary)
        .child(el().w(1.0).h(14.0).fill(c.border_base))
        .child(chevron)
}

/// Variant B's compact trigger rendered right inside the real `Changes` section header.
pub(crate) fn changes_header_action(window: &Window, kit: &Kit) -> El {
    let _ = window;
    split_git_action_button("Commit & PR", "proto-changes-action-trigger", true, kit)
}

// ---------------------------------------------------------------------------
// Main pane integration (Landing handoff, feedback banner, Variant D Composer Dock)
// ---------------------------------------------------------------------------

pub(crate) fn view_main(window: &Window, styles: &Styles, real_main: El) -> El {
    if !window.pr_proto.active {
        return real_main;
    }
    let kit = &styles.kit;
    let c = &kit.c;

    // If user just completed a PR checkout, show the clean pre-populated Landing handoff!
    if let Some(handoff) = &window.pr_proto.landing_handoff {
        return view_landing_handoff(handoff, styles);
    }

    let mut stack = col().w_full().h_full().min_h(0.0).min_w(0.0);

    // Optional transient status toast / action confirmation
    if let Some(note) = &window.pr_proto.status_note {
        stack = stack.child(
            row()
                .w_full()
                .px(16.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .fill(c.info.bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.info.icon.alpha(0.25))
                .child(
                    text(note.clone())
                        .font(kit.ty.small)
                        .color(c.info.fg)
                        .grow(1.0),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label("Dismiss notice")
                        .on_press(|w: &mut Window| w.pr_proto.status_note = None)
                        .build(kit),
                ),
        );
    }

    stack = stack.child(
        row()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(real_main),
    );

    // Variant D: Composer-top / Main-foot Git & PR Dock (expands inline with zero modal!)
    if window.pr_proto.variant == PrVariant::ComposerDockAndSplitAside {
        stack = stack.child(view_variant_d_dock(window, styles));
    } else if window.pr_proto.show_switcher {
        // Breathing room so the floating bottom prototype switcher never obscures the Composer footer.
        stack = stack.pb(46.0);
    }

    stack
}

fn view_variant_d_dock(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let bottom_clear = if window.pr_proto.show_switcher {
        50.0
    } else {
        10.0
    };

    let mut summary_strip = row()
        .w_full()
        .px(12.0)
        .py(7.0)
        .gap(8.0)
        .center_y()
        .child(icon(&BRANCH_ICON, 12.5).color(c.icon_muted))
        .child(
            text(window.pr_proto.branch_name)
                .font(kit.ty.small_medium)
                .color(c.text_base),
        )
        .child(
            text(format!(
                "↑{} · +{} -{}",
                window.pr_proto.ahead_count, window.pr_proto.additions, window.pr_proto.deletions
            ))
            .font(kit.ty.small)
            .color(c.text_muted),
        );

    if let Some(pr) = window.pr_proto.primary_pr() {
        let tone = pr_state_color(pr.state, styles);
        summary_strip = summary_strip
            .child(text("·").font(kit.ty.small).color(c.text_faint))
            .child(icon(pr_state_icon(pr.state), 12.0).color(tone))
            .child(
                text(format!("#{}", pr.number))
                    .font(kit.ty.small_medium)
                    .color(tone),
            )
            .child(checks_dot(pr.checks, 6.0, kit))
            .child(
                text(pr.checks.short())
                    .font(kit.ty.small)
                    .color(checks_color(pr.checks, kit)),
            );
        if let Some(watch) = &pr.watch {
            summary_strip = summary_strip
                .child(watch_cue_icon(watch.holding, kit))
                .child(
                    text(format!("until {}", watch.until.label()))
                        .font(kit.ty.small)
                        .color(if watch.holding {
                            c.info.fg
                        } else {
                            c.text_faint
                        }),
                );
        }
    }

    summary_strip = summary_strip
        .child(el().grow(1.0))
        .child(
            Button::new("Commit")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.open_stacked(StackedActionKind::Commit))
                .build(kit),
        )
        .child(
            Button::new("Push")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.open_stacked(StackedActionKind::Push))
                .build(kit),
        )
        .child(
            Button::new("Commit, push & PR")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.pr_proto.open_stacked(StackedActionKind::CommitPushPr);
                })
                .build(kit),
        )
        .child(
            Button::new(if window.pr_proto.dock_expanded {
                "Collapse"
            } else {
                "Expand"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| {
                w.pr_proto.dock_expanded = !w.pr_proto.dock_expanded;
            })
            .build(kit),
        );

    let mut dock = col()
        .key("proto-variant-d-dock")
        .w_full()
        .max_w(760.0)
        .radius(10.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(summary_strip);

    if window.pr_proto.dock_expanded {
        dock = dock.child(
            col()
                .w_full()
                .max_h(340.0)
                .scroll(ScrollSpec::default())
                .padding(12.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                .child(stacked_action_body(window, styles, true)),
        );
    }

    row()
        .w_full()
        .px(24.0)
        .pt(4.0)
        .pb(bottom_clear)
        .justify_center()
        .child(dock)
}

// ---------------------------------------------------------------------------
// Aside integration per variant
// ---------------------------------------------------------------------------

pub(crate) fn view_aside(window: &Window, styles: &Styles, real_aside: El) -> El {
    if !window.pr_proto.active {
        return real_aside;
    }
    match window.pr_proto.variant {
        // Variant C leaves the Aside 100% untouched!
        PrVariant::BandActionBarAndPopovers => real_aside,
        // Variant A: T3 Thread Details style — Git Actions split button + flat PR rows + flat Issue rows
        PrVariant::T3ThreadDetails => view_aside_variant_a(window, styles, real_aside),
        // Variant B: Shaman-native unified `Links` section above real Aside (plus Changes header button)
        PrVariant::AsideLinksAndChangesHeader => view_aside_variant_b(window, styles, real_aside),
        // Variant D: Separate `Pull requests` and `Issues` sections above real Aside
        PrVariant::ComposerDockAndSplitAside => view_aside_variant_d(window, styles, real_aside),
    }
}

/// Variant A (T3 Thread Details): Git Actions split control right at the top of the Aside,
/// followed by compact flat Pull requests rows (with inline watch eye-toggle) and Issues rows.
fn view_aside_variant_a(window: &Window, styles: &Styles, real_aside: El) -> El {
    let kit = &styles.kit;
    let c = &kit.c;

    // T3-style full-width split Git Actions control
    let primary = kit
        .interactive(
            row()
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(6.0)
                .center_y()
                .child(icon(&PUSH_ICON, 13.0).color(c.icon_base))
                .child(
                    text("Commit, push & PR")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base)
                        .truncate()
                        .grow(1.0),
                )
                .child(
                    text(format!(
                        "+{} -{}",
                        window.pr_proto.additions, window.pr_proto.deletions
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                ),
        )
        .role("button")
        .label("Commit, push & PR")
        .on_press(|w: &mut Window| {
            w.pr_proto.open_stacked(StackedActionKind::CommitPushPr);
        });

    let dropdown = kit
        .interactive(
            row()
                .px(7.0)
                .py(6.0)
                .center_y()
                .child(icon(&CHEVRON_DOWN_ICON, 12.0).color(c.icon_muted)),
        )
        .role("button")
        .label("Git action options")
        .on_press(|w: &mut Window| {
            w.pr_proto.band_links_popover = false;
            w.pr_proto.changes_action_menu = false;
            w.pr_proto.band_action_menu = !w.pr_proto.band_action_menu;
        });

    let git_bar = row()
        .key("proto-band-action-trigger")
        .w_full()
        .center_y()
        .radius(kit.radius.md)
        .fill(c.layer_02)
        .border(1.0, c.border_base)
        .child(primary)
        .child(el().w(1.0).h(18.0).fill(c.border_base))
        .child(dropdown);

    // Compact T3-style flat PR rows
    let mut pr_list = col().w_full().gap(4.0);
    for pr in &window.pr_proto.linked_prs {
        let tone = pr_state_color(pr.state, styles);
        let pr_num = pr.number;
        let watch_btn = match &pr.watch {
            Some(watch) => kit
                .interactive(
                    row()
                        .px(5.0)
                        .py(2.0)
                        .gap(3.0)
                        .center_y()
                        .radius(kit.radius.sm)
                        .fill(if watch.holding { c.info.bg } else { c.layer_03 })
                        .child(watch_cue_icon(watch.holding, kit))
                        .child(text(watch.until.label()).font(kit.ty.small).color(
                            if watch.holding {
                                c.info.fg
                            } else {
                                c.text_muted
                            },
                        )),
                )
                .role("button")
                .label(format!("Cycle watch mode for #{pr_num}"))
                .help("Click to toggle checks / merged")
                .on_press(move |w: &mut Window| {
                    let next = w
                        .pr_proto
                        .linked_prs
                        .iter()
                        .find(|p| p.number == pr_num)
                        .and_then(|p| p.watch.as_ref())
                        .map(|wt| wt.until.toggle())
                        .unwrap_or(super::PrWatchUntil::Checks);
                    w.pr_proto.set_watch_until(pr_num, next);
                }),
            None => kit
                .interactive(
                    row()
                        .px(5.0)
                        .py(2.0)
                        .gap(3.0)
                        .center_y()
                        .radius(kit.radius.sm)
                        .child(icon(&EYE_OFF_ICON, 11.0).color(c.text_faint)),
                )
                .role("button")
                .label(format!("Watch pull request #{pr_num}"))
                .on_press(move |w: &mut Window| w.pr_proto.toggle_watch(pr_num)),
        };

        let row_el = col()
            .w_full()
            .px(7.0)
            .py(5.0)
            .gap(3.0)
            .radius(kit.radius.sm)
            .fill(c.layer_01)
            .border(1.0, c.border_muted)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(5.0)
                    .center_y()
                    .child(icon(pr_state_icon(pr.state), 12.5).color(tone))
                    .child(
                        text(format!("#{}", pr.number))
                            .font(kit.ty.small_medium)
                            .color(tone),
                    )
                    .child(checks_dot(pr.checks, 6.0, kit))
                    .child(
                        text(pr.title)
                            .font(kit.ty.small)
                            .color(c.text_base)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(watch_btn),
            )
            .child(
                row().w_full().pl(18.0).gap(5.0).center_y().child(
                    text(format!(
                        "{} · {} · {}",
                        pr.checks.short(),
                        pr.review.label(),
                        pr.mergeability.label()
                    ))
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .truncate()
                    .grow(1.0),
                ),
            );
        pr_list = pr_list.child(row_el);
    }

    let mut issue_list = col().w_full().gap(3.0);
    for issue in &window.pr_proto.linked_issues {
        issue_list = issue_list.child(linked_issue_row(issue, kit));
    }

    let top = col()
        .key("proto-aside-variant-a")
        .w_full()
        .px(8.0)
        .pt(8.0)
        .pb(6.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(git_bar)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    row()
                        .w_full()
                        .px(4.0)
                        .center_y()
                        .child(
                            text(format!(
                                "Pull requests {}",
                                window.pr_proto.linked_prs.len()
                            ))
                            .font(kit.ty.small_medium)
                            .color(c.text_muted)
                            .grow(1.0),
                        )
                        .child(
                            Button::new("+ Link")
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .on_press(|w: &mut Window| w.pr_proto.link_modal_open = true)
                                .build(kit),
                        ),
                )
                .child(pr_list),
        )
        .child(
            col()
                .w_full()
                .gap(3.0)
                .child(
                    row().w_full().px(4.0).center_y().child(
                        text(format!("Issues {}", window.pr_proto.linked_issues.len()))
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    ),
                )
                .child(issue_list),
        );

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(top)
        .child(col().w_full().grow(1.0).min_h(0.0).child(real_aside))
}

/// Variant B (Aside Links + Changes Header): Unified `Links` section matching Shaman's native
/// Aside cadence (with `+ Link` in header and full live watch controls per PR). The `Commit & PR ▾`
/// split button sits inside the real `Changes` section header below via `changes_header_action`.
fn view_aside_variant_b(window: &Window, styles: &Styles, real_aside: El) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let total_links = window.pr_proto.linked_prs.len() + window.pr_proto.linked_issues.len();

    let header = row()
        .w_full()
        .px(8.0)
        .pb(4.0)
        .gap(5.0)
        .center_y()
        .child(icon(&LINK_ICON, 12.0).color(c.icon_muted))
        .child(text("Links").font(kit.ty.small_medium).color(c.text_muted))
        .child(
            text(total_links.to_string())
                .font(kit.ty.small_medium)
                .color(c.text_muted)
                .grow(1.0),
        )
        .child(
            Button::new("+ Link")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.link_modal_open = true)
                .build(kit),
        );

    let mut list = col().w_full().gap(5.0);
    for pr in &window.pr_proto.linked_prs {
        list = list.child(linked_pr_card(pr, styles, false));
    }
    for issue in &window.pr_proto.linked_issues {
        list = list.child(linked_issue_row(issue, kit));
    }

    let links_section = col()
        .key("proto-aside-variant-b-links")
        .w_full()
        .px(8.0)
        .pt(8.0)
        .pb(8.0)
        .gap(4.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(header)
        .child(list);

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(links_section)
        .child(col().w_full().grow(1.0).min_h(0.0).child(real_aside))
}

/// Variant D (Split Aside): Separate titled `Pull requests` and `Issues` sections in the Aside,
/// while stacked git actions live in the expandable Composer-top Dock in Main.
fn view_aside_variant_d(window: &Window, styles: &Styles, real_aside: El) -> El {
    let kit = &styles.kit;
    let c = &kit.c;

    let pr_header = row()
        .w_full()
        .px(8.0)
        .pb(3.0)
        .gap(5.0)
        .center_y()
        .child(icon(&PR_ICON, 12.0).color(c.icon_muted))
        .child(
            text(format!(
                "Pull requests {}",
                window.pr_proto.linked_prs.len()
            ))
            .font(kit.ty.small_medium)
            .color(c.text_muted)
            .grow(1.0),
        )
        .child(
            Button::new("+")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.link_modal_open = true)
                .build(kit),
        );

    let mut pr_col = col().w_full().gap(5.0);
    for pr in &window.pr_proto.linked_prs {
        pr_col = pr_col.child(linked_pr_card(pr, styles, true));
    }

    let issue_header = row()
        .w_full()
        .px(8.0)
        .pt(6.0)
        .pb(3.0)
        .gap(5.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(icon(&ISSUE_ICON, 12.0).color(c.icon_muted))
        .child(
            text(format!("Issues {}", window.pr_proto.linked_issues.len()))
                .font(kit.ty.small_medium)
                .color(c.text_muted)
                .grow(1.0),
        )
        .child(
            Button::new("+")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| w.pr_proto.link_modal_open = true)
                .build(kit),
        );

    let mut issue_col = col().w_full().gap(3.0);
    for issue in &window.pr_proto.linked_issues {
        issue_col = issue_col.child(linked_issue_row(issue, kit));
    }

    let top = col()
        .key("proto-aside-variant-d")
        .w_full()
        .px(8.0)
        .pt(8.0)
        .pb(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(pr_header)
        .child(pr_col)
        .child(issue_header)
        .child(issue_col);

    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(top)
        .child(col().w_full().grow(1.0).min_h(0.0).child(real_aside))
}

#[allow(dead_code)]
fn _keep_eye_import() -> &'static rune::Icon {
    &EYE_ICON
}
