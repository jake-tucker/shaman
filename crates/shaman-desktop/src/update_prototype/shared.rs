//! Shared domain copy, release notes fixtures, manual upgrade instructions, verification badges,
//! rollback notice strip, and applying/restarting overlays shared across prototype variants.

use rune::{Cursor, El, LiveRegion, ScrollSpec, TextStyle, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::status::StatusRole;
use shaman_protocol::Outlook;

use super::{
    ApplyStep, COPY_ICON, EXTERNAL_ICON, ManualReason, ProtoUpdateState, PrototypeVariant,
    RollbackNotice, SHIELD_CHECK_ICON, UpdateMode, UpdatePrototype,
};
use crate::theme;
use crate::window::Window;

/// One version block in the simulated `release-notes.json` (filtered to `installed < v <= target`).
pub(crate) struct ReleaseNoteEntry {
    pub(crate) version: &'static str,
    pub(crate) date: &'static str,
    pub(crate) highlights: &'static [(&'static str, &'static str)],
}

/// Multi-version release notes fixture (skipping v0.5.4 → v0.6.0 from installed v0.5.3).
pub(crate) const RELEASE_NOTES: &[ReleaseNoteEntry] = &[
    ReleaseNoteEntry {
        version: "0.6.0",
        date: "Dec 3, 2026",
        highlights: &[
            (
                "Added",
                "Automated cross-platform updates with Ed25519 manifest verification and automatic rollback on startup failure.",
            ),
            (
                "Added",
                "Usage metrics view with spending trends, activity cadence heatmap, and per-model token breakdowns.",
            ),
            (
                "Added",
                "Split-guide onboarding flow for configuring providers and workspace roots on first launch.",
            ),
            (
                "Fixed",
                "Ignore stationary pointer hover when selecting composer command completions.",
            ),
            (
                "Fixed",
                "Keep aside context breakdown steady and segmented across streaming updates.",
            ),
        ],
    },
    ReleaseNoteEntry {
        version: "0.5.4",
        date: "Nov 28, 2026",
        highlights: &[
            (
                "Fixed",
                "Preserve resolved login shell environment across macOS server restarts.",
            ),
            (
                "Fixed",
                "Resolve race condition while loading ACP provider skills at session startup.",
            ),
        ],
    },
];

/// Plain sentence clarifying update scope on this machine regardless of Outlook (aligned with `restart.rs`).
pub(crate) fn scope_sentence(outlook: &Outlook) -> String {
    match outlook {
        Outlook::Local => {
            "This updates and restarts Shaman on this machine. Every session is kept.".to_owned()
        }
        Outlook::Remote(remote) => format!(
            "This updates and restarts Shaman on this machine. Sessions on {remote} aren't affected."
        ),
    }
}

/// Plain sentence counting local Sessions with a working Turn that will be interrupted (aligned with `restart.rs`).
pub(crate) fn working_sentence(count: usize) -> String {
    match count {
        0 => "No sessions on this machine are working right now.".to_owned(),
        1 => "1 session on this machine has a working turn and will be interrupted.".to_owned(),
        n => format!("{n} sessions on this machine have a working turn and will be interrupted."),
    }
}

/// Standard progress bar built strictly from `kit.c.*` tokens.
pub(crate) fn progress_bar(percent: u8, width: Option<f32>, height: f32, kit: &Kit) -> El {
    let c = &kit.c;
    let frac = (f32::from(percent.min(100)) / 100.0).clamp(0.0, 1.0);
    let mut track = row()
        .h(height)
        .radius(height * 0.5)
        .clip_rounded(height * 0.5)
        .fill(c.layer_02);
    if let Some(w) = width {
        track = track.w(w);
    } else {
        track = track.w_full();
    }
    if frac > 0.0 {
        track = track.child(
            el().h_full()
                .grow(frac)
                .radius(height * 0.5)
                .fill(c.bg_accent),
        );
    }
    if frac < 1.0 {
        track = track.child(el().h_full().grow(1.0 - frac));
    }
    track
}

/// Renders a compact category pill (`Added` / `Fixed`) using theme tokens.
fn category_pill(kind: &str, kit: &Kit) -> El {
    let c = &kit.c;
    let tint = if kind == "Added" {
        theme::role(kit, StatusRole::Info)
    } else {
        c.text_muted
    };
    el().px(6.0)
        .py(1.0)
        .radius(kit.radius.sm)
        .fill(c.layer_02)
        .border(0.5, c.border_base)
        .child(text(kind.to_owned()).font(kit.ty.small_medium).color(tint))
}

/// What link stands at the foot of the release notes list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotesFooterLink {
    /// Opens the GitHub Release page in the system browser.
    GitHub,
    /// Opens the in-app full release notes Split Sheet (Variant C popover).
    FullNotesSheet,
}

/// Renders scrollable multi-version release notes (`v0.6.0` + `v0.5.4`) with either the GitHub fallback link
/// or an in-app "View full release notes" trigger.
pub(crate) fn release_notes_list(
    max_height: f32,
    compact: bool,
    footer_link: NotesFooterLink,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut content = col().w_full().gap(if compact { 10.0 } else { 14.0 });

    for (idx, entry) in RELEASE_NOTES.iter().enumerate() {
        if compact && idx > 0 {
            content = content.child(
                text("+ 2 fixes in v0.5.4")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            );
            break;
        }
        let header = row()
            .w_full()
            .center_y()
            .gap(8.0)
            .child(
                text(format!("v{}", entry.version))
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(text(entry.date).font(kit.ty.small).color(c.text_faint));

        let mut items = col().w_full().gap(if compact { 6.0 } else { 8.0 });
        let limit = if compact { 3 } else { entry.highlights.len() };
        for &(kind, summary) in entry.highlights.iter().take(limit) {
            items = items.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_start()
                    .child(category_pill(kind, kit))
                    .child(
                        text(summary)
                            .font(if compact { kit.ty.small } else { kit.ty.body })
                            .color(c.text_base)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }

        let mut block = col().w_full().gap(6.0).child(header).child(items);
        if idx > 0 {
            block = block
                .pt(10.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);
        }
        content = content.child(block);
    }

    let footer_el = match footer_link {
        NotesFooterLink::GitHub => kit
            .interactive(
                row()
                    .gap(5.0)
                    .px(6.0)
                    .py(3.0)
                    .radius(kit.radius.sm)
                    .center_y()
                    .child(
                        text("View full release notes on GitHub")
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(rune::icon(&EXTERNAL_ICON, 12.0).color(c.icon_muted)),
            )
            .key("proto-open-github-notes")
            .role("link")
            .label("View full release notes on GitHub")
            .cursor(Cursor::Pointer)
            .on_press(Window::proto_update_open_github),
        NotesFooterLink::FullNotesSheet => kit
            .interactive(
                row()
                    .gap(5.0)
                    .px(6.0)
                    .py(3.0)
                    .radius(kit.radius.sm)
                    .center_y()
                    .child(
                        text("View full release notes →")
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    ),
            )
            .key("proto-open-full-notes-sheet")
            .role("button")
            .label("View full release notes")
            .cursor(Cursor::Pointer)
            .on_press(Window::proto_update_open_full_notes),
    };

    content = content.child(row().pt(2.0).child(footer_el));

    col()
        .w_full()
        .max_h(max_height)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

/// Renders tailored manual upgrade instructions (Homebrew / non-writable `/Applications` / updater too old)
/// with a one-click copyable command box and zero OS elevation prompts.
pub(crate) fn manual_guidance_box(reason: ManualReason, copied: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let warn = theme::role(kit, StatusRole::Warning);

    let copy_label = if copied { "Copied" } else { "Copy" };
    let copy_btn = Button::new(copy_label)
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label_with(move |font, ink| {
            row()
                .gap(4.0)
                .center_y()
                .child(rune::icon(&COPY_ICON, 12.0).color(ink))
                .child(text(copy_label).font(font).color(ink))
        })
        .on_press(Window::proto_update_copy_command)
        .build(kit)
        .key("proto-manual-copy");

    let cmd_box = row()
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            text(reason.command())
                .font(kit.ty.mono)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(copy_btn);

    col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(c.layer_02)
        .border(1.0, c.border_base)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(text("!").font(kit.ty.small_medium).color(warn))
                .child(
                    text(reason.badge_text())
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                ),
        )
        .child(
            text(reason.explanation())
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(cmd_box)
}

/// Verification badge showing cryptographic verification succeeded during staging.
pub(crate) fn verified_pill(kit: &Kit) -> El {
    let c = &kit.c;
    let ok = theme::role(kit, StatusRole::Success);
    row()
        .gap(4.0)
        .px(7.0)
        .py(2.0)
        .center_y()
        .radius(999.0)
        .fill(c.layer_02)
        .border(0.5, c.border_base)
        .child(rune::icon(&SHIELD_CHECK_ICON, 12.0).color(ok))
        .child(
            text("Signed & verified")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        )
}

/// Claim-once post-rollback Notice strip (shared across all variants; rollback is an urgent alert Notice).
pub(crate) fn rollback_notice_strip(rollback: &RollbackNotice, kit: &Kit) -> El {
    let c = &kit.c;
    let warn = theme::role(kit, StatusRole::Warning);

    let msg = format!(
        "Update to v{} failed and was rolled back to v{}. {}",
        rollback.attempted_version, rollback.restored_version, rollback.reason
    );

    let strip = row()
        .key("proto-rollback-notice-row")
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            row()
                .role("status")
                .live_region(LiveRegion::Polite)
                .grow(1.0)
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(text("!").font(kit.ty.small_medium).color(warn))
                .child(
                    text(msg)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        )
        .child(
            Button::new("Show log")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(Window::proto_update_show_log)
                .build(kit)
                .key("proto-rollback-show-log"),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Dismiss notice")
                .on_press(Window::proto_update_dismiss_rollback)
                .build(kit)
                .key("proto-rollback-dismiss"),
        );

    col()
        .key("proto-rollback-notice")
        .w_full()
        .min_w(0.0)
        .child(strip)
}

/// Segmented control for the `updates.mode` Setting (`Auto` | `Check only` | `Off`), matching `settings.rs`.
pub(crate) fn mode_segmented_control(mode: UpdateMode, kit: &Kit) -> El {
    let c = &kit.c;
    let m = kit
        .metrics
        .segmented
        .unwrap_or_else(|| rune_kit::SegmentedMetrics::kit(kit));
    let inner_h = m.height - 2.0 * m.inset;
    let inner_r = (m.radius - m.inset).max(0.0);
    let font = TextStyle {
        line_height: 13.0,
        ..kit.ty.ui
    };
    let mut track = row()
        .equal_columns(UpdateMode::ALL.len())
        .h(m.height)
        .center_y()
        .radius(m.radius)
        .fill(c.layer_01)
        .padding(m.inset)
        .gap(m.gap)
        .box_shadow(rune::Shadow {
            spread: 0.5,
            color: c.border_base,
            ..Default::default()
        })
        .child(
            el().key("proto-mode-indicator")
                .grid_cell(mode.index())
                .h(inner_h)
                .radius(inner_r)
                .fill(c.bg_base)
                .box_shadow(rune::Shadow {
                    spread: 0.5,
                    color: c.border_strong,
                    ..Default::default()
                })
                .token_motion(kit.motion.control),
        );
    for choice in UpdateMode::ALL {
        let on = choice == mode;
        let seg = row()
            .key(format!("proto-mode-{}", choice.label()))
            .grid_cell(choice.index())
            .grow(1.0)
            .shrink()
            .h(inner_h)
            .px(10.0)
            .center()
            .radius(inner_r)
            .cursor(Cursor::Pointer)
            .on_press(move |window: &mut Window| {
                window.proto_update_set_mode(choice);
            })
            .child(
                text(choice.label())
                    .font(font)
                    .color(if on { c.text_base } else { c.text_muted })
                    .truncate(),
            );
        track = track.child(if on { seg } else { kit.interactive(seg) });
    }
    track
}

/// Whole-window Applying / Restarting / RelaunchFallback overlay.
/// Variants A & C use a compact `reconnect.rs`-style overlay; Variant B uses a detailed 5-step checklist.
pub(crate) fn applying_overlay(proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;

    match &proto.state {
        ProtoUpdateState::Applying { step, .. } => {
            let content = if proto.variant == PrototypeVariant::B {
                variant_b_applying_card(proto, *step, kit)
            } else {
                compact_applying_card(proto, *step, kit)
            };

            let card = kit.elevate(content, &kit.elevation.overlay);
            layer.push(
                el().key("proto-apply-scrim")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(c.scrim)
                    .a11y_hidden(),
            );
            layer.push(
                col()
                    .key("proto-apply-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .padding(24.0)
                    .center()
                    .child(card),
            );
        }
        ProtoUpdateState::RelaunchFallback => {
            let content = col()
                .key("proto-relaunch-fallback")
                .role("alertdialog")
                .label("Shaman was updated")
                .w_full()
                .max_w(440.0)
                .padding(20.0)
                .gap(12.0)
                .radius(kit.radius.xl)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text("Shaman was updated. Quit and open it again.")
                        .font(kit.ty.body_medium)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    text("Shaman 0.6.0 is installed and its server is running. This window couldn't close automatically.")
                        .font(kit.ty.body)
                        .color(c.text_muted)
                        .wrap(),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new("Quit")
                                .variant(ButtonVariant::Contrast)
                                .on_press(Window::proto_update_reset)
                                .build(kit)
                                .key("proto-fallback-quit"),
                        ),
                );
            let card = kit.elevate(content, &kit.elevation.overlay);
            layer.push(
                el().key("proto-apply-scrim")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(c.scrim)
                    .a11y_hidden(),
            );
            layer.push(
                col()
                    .key("proto-apply-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .padding(24.0)
                    .center()
                    .child(card),
            );
        }
        _ => {}
    }
}

/// Compact `reconnect.rs`-style updating card used by Variants A and C.
fn compact_applying_card(proto: &UpdatePrototype, step: ApplyStep, kit: &Kit) -> El {
    let c = &kit.c;
    let ok = theme::role(kit, StatusRole::Success);
    let heading = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(if step == ApplyStep::CompletedDemo {
            text("✓").font(kit.ty.body_medium).color(ok)
        } else {
            Spinner::new().size(14.0).color(c.icon_muted).build(kit)
        })
        .child(
            text(if step == ApplyStep::CompletedDemo {
                format!("Updated to Shaman {}", proto.target_version)
            } else {
                format!("Updating Shaman to {}…", proto.target_version)
            })
            .font(kit.ty.body_medium)
            .color(c.text_base),
        );

    let mut card = col()
        .key("proto-applying-card")
        .role("alertdialog")
        .label("Updating Shaman")
        .w_full()
        .max_w(440.0)
        .padding(20.0)
        .gap(10.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(heading)
        .child(
            text(if step == ApplyStep::CompletedDemo {
                "Shaman would now gracefully quit and relaunch v0.6.0. Sessions and shell environment were preserved."
            } else {
                step.headline()
            })
            .font(kit.ty.body)
            .color(c.text_muted)
            .wrap(),
        );

    if step == ApplyStep::CompletedDemo {
        card = card.child(
            row().pt(4.0).gap(8.0).child(
                Button::new("Reset demo to v0.5.3")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_reset)
                    .build(kit),
            ),
        );
    } else {
        card = card.child(
            text("If startup fails, Shaman automatically restores v0.5.3 and your sessions.")
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
    }
    card
}

/// Detailed multi-step progress card used by Variant B.
fn variant_b_applying_card(proto: &UpdatePrototype, step: ApplyStep, kit: &Kit) -> El {
    let c = &kit.c;
    let ok = theme::role(kit, StatusRole::Success);
    let steps: [(usize, &str); 5] = [
        (0, "Stop local server"),
        (1, "Snapshot session database"),
        (2, "Replace Shaman.app"),
        (3, "Start v0.6.0 and verify health"),
        (4, "Quit and relaunch desktop window"),
    ];
    let current = step.ordinal();

    let mut list = col().w_full().gap(8.0).pt(4.0);
    for (idx, label) in steps {
        let marker = if idx < current || step == ApplyStep::CompletedDemo {
            text("✓").font(kit.ty.small_medium).color(ok)
        } else if idx == current {
            Spinner::new().size(11.0).color(c.text_base).build(kit)
        } else {
            text("○").font(kit.ty.small).color(c.text_faint)
        };
        let ink = if idx == current && step != ApplyStep::CompletedDemo {
            c.text_base
        } else if idx < current || step == ApplyStep::CompletedDemo {
            c.text_muted
        } else {
            c.text_faint
        };
        list = list.child(
            row()
                .gap(9.0)
                .center_y()
                .child(row().w(14.0).justify_center().child(marker))
                .child(text(label).font(kit.ty.small).color(ink)),
        );
    }

    let mut card = col()
        .key("proto-applying-card-b")
        .role("alertdialog")
        .label("Updating Shaman")
        .w_full()
        .max_w(440.0)
        .padding(20.0)
        .gap(10.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    text(format!(
                        "Updating Shaman {} → {}",
                        proto.current_version, proto.target_version
                    ))
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
                )
                .child(verified_pill(kit)),
        )
        .child(list);

    if step == ApplyStep::CompletedDemo {
        card = card.child(
            row().pt(6.0).justify_end().child(
                Button::new("Reset demo to v0.5.3")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_reset)
                    .build(kit),
            ),
        );
    } else {
        card = card.child(
            text("Automatic rollback stays armed until the new server passes its health check.")
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap()
                .pt(2.0),
        );
    }
    card
}
