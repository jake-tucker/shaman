//! Variant B — "Sidebar footer card + Wide Split Release Sheet"
//!
//! - Surfacing: Zero main-canvas shift! A quiet docked card directly above `sidebar-foot` shows
//!   ready/available/downloading status and snoozes into a subtle badge dot on the Settings gear
//!   icon when dismissed.
//! - Review & Confirm: Wide two-column Split Sheet (760pt): full scrollable release notes on the
//!   left; sticky right action rail showing cryptographic verification checks, scope badge, an
//!   explicit named list of local working sessions that will be interrupted, and an inline
//!   two-step confirmation when sessions are working.
//! - Settings: Dedicated "Software update" summary card at the top of the General tab paired with
//!   the `updates.mode` row directly beneath it.

use rune::{Cursor, El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::status::StatusRole;

use super::{
    OpenSurface, ProtoUpdateState, REFRESH_ICON, SHIELD_CHECK_ICON, UPDATE_ICON, UpdatePrototype,
    WORKING_SESSIONS, shared,
};
use crate::theme;
use crate::window::Window;

/// Quiet docked card rendered directly above `sidebar-foot` (zero main-view shift).
pub(crate) fn sidebar_card(proto: &UpdatePrototype, kit: &Kit) -> Option<El> {
    if proto.dismissed || proto.state.is_blocking_overlay() {
        return None;
    }
    let c = &kit.c;

    let card = match &proto.state {
        ProtoUpdateState::UpToDate { .. }
        | ProtoUpdateState::Checking { .. }
        | ProtoUpdateState::Applying { .. }
        | ProtoUpdateState::RelaunchFallback => return None,

        ProtoUpdateState::Ready { .. } => {
            let accent = theme::role(kit, StatusRole::Info);
            let dismiss_btn = IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Snooze update card")
                .on_press(Window::proto_update_dismiss)
                .build(kit)
                .key("proto-b-card-dismiss")
                .size(18.0, 18.0);

            let top = row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(el().size(6.0, 6.0).radius(3.0).fill(accent))
                .child(
                    text(format!("Update ready · v{}", proto.target_version))
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(dismiss_btn);

            let body = kit
                .interactive(
                    col()
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .gap(3.0)
                        .radius(kit.radius.md)
                        .fill(c.layer_01)
                        .border(1.0, c.border_base)
                        .child(top)
                        .child(
                            text("Review notes & install →")
                                .font(kit.ty.small)
                                .color(c.text_muted),
                        ),
                )
                .key("proto-b-sidebar-card")
                .role("button")
                .label("Review Shaman 0.6.0 update")
                .cursor(Cursor::Pointer)
                .on_press(Window::proto_update_open_review);

            col().w_full().px(8.0).pb(6.0).child(body)
        }

        ProtoUpdateState::Available { manual } => {
            let subtitle = match manual {
                None => "Click to view notes & download",
                Some(reason) => reason.badge_text(),
            };
            let dismiss_btn = IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Snooze update card")
                .on_press(Window::proto_update_dismiss)
                .build(kit)
                .size(18.0, 18.0);

            let top = row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(rune::icon(&UPDATE_ICON, 13.0).color(c.icon_muted))
                .child(
                    text(format!("Shaman {} available", proto.target_version))
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(dismiss_btn);

            let body = kit
                .interactive(
                    col()
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .gap(3.0)
                        .radius(kit.radius.md)
                        .fill(c.layer_01)
                        .border(1.0, c.border_base)
                        .child(top)
                        .child(
                            text(subtitle)
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .truncate(),
                        ),
                )
                .key("proto-b-sidebar-card")
                .role("button")
                .label("Review Shaman 0.6.0 update")
                .cursor(Cursor::Pointer)
                .on_press(Window::proto_update_open_review);

            col().w_full().px(8.0).pb(6.0).child(body)
        }

        ProtoUpdateState::Downloading { percent, .. } => {
            let box_el = col()
                .key("proto-b-sidebar-card")
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(6.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(6.0)
                        .child(Spinner::new().size(11.0).color(c.icon_muted).build(kit))
                        .child(
                            text(format!("Downloading v{}", proto.target_version))
                                .font(kit.ty.small_medium)
                                .color(c.text_base)
                                .grow(1.0)
                                .truncate(),
                        )
                        .child(
                            text(format!("{percent}%"))
                                .font(kit.ty.small)
                                .color(c.text_muted),
                        ),
                )
                .child(shared::progress_bar(*percent, None, 3.5, kit));

            col().w_full().px(8.0).pb(6.0).child(box_el)
        }

        ProtoUpdateState::Verifying { .. } => {
            let box_el = row()
                .key("proto-b-sidebar-card")
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(7.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(Spinner::new().size(11.0).color(c.icon_muted).build(kit))
                .child(
                    text(format!("Verifying v{}…", proto.target_version))
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .truncate(),
                );
            col().w_full().px(8.0).pb(6.0).child(box_el)
        }

        ProtoUpdateState::Error { .. } => {
            let err = theme::role(kit, StatusRole::Error);
            let dismiss_btn = IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Dismiss")
                .on_press(Window::proto_update_dismiss)
                .build(kit)
                .size(18.0, 18.0);
            let box_el = kit
                .interactive(
                    col()
                        .w_full()
                        .px(10.0)
                        .py(8.0)
                        .gap(3.0)
                        .radius(kit.radius.md)
                        .fill(c.layer_01)
                        .border(1.0, c.border_base)
                        .child(
                            row()
                                .w_full()
                                .center_y()
                                .gap(6.0)
                                .child(text("×").font(kit.ty.small_medium).color(err))
                                .child(
                                    text("Update download failed")
                                        .font(kit.ty.small_medium)
                                        .color(c.text_base)
                                        .grow(1.0)
                                        .truncate(),
                                )
                                .child(dismiss_btn),
                        )
                        .child(
                            text("Inspect & retry →")
                                .font(kit.ty.small)
                                .color(c.text_muted),
                        ),
                )
                .key("proto-b-sidebar-card")
                .role("button")
                .label("Inspect update failure")
                .cursor(Cursor::Pointer)
                .on_press(Window::proto_update_open_review);

            col().w_full().px(8.0).pb(6.0).child(box_el)
        }
    };
    Some(card)
}

/// Wide two-column Split Release Sheet (760pt): Release Notes on the left, Action & Safety Rail on the right.
pub(crate) fn overlay(_window: &Window, proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    if proto.surface != OpenSurface::Review {
        return;
    }
    let c = &kit.c;
    let working = proto.local_working_count;
    let outlook = proto.outlook_for_copy();
    let ok = theme::role(kit, StatusRole::Success);

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(Window::proto_update_close_surface)
        .build(kit)
        .key("proto-b-sheet-close")
        .size(22.0, 22.0);

    let header = row()
        .w_full()
        .px(20.0)
        .py(14.0)
        .center_y()
        .gap(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(rune::icon(&UPDATE_ICON, 16.0).color(c.text_base))
        .child(
            text(format!("Update to Shaman {}", proto.target_version))
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            el().px(7.0)
                .py(2.0)
                .radius(kit.radius.sm)
                .fill(c.layer_02)
                .border(0.5, c.border_base)
                .child(text("Stable").font(kit.ty.small_medium).color(c.text_muted)),
        )
        .child(row().grow(1.0))
        .child(close_btn);

    // Left column: full scrollable release notes across skipped versions.
    let left_col = col()
        .grow(1.0)
        .min_w(0.0)
        .padding(20.0)
        .gap(10.0)
        .child(
            text(format!("What's new since v{}", proto.current_version))
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        )
        .child(shared::release_notes_list(
            360.0,
            false,
            shared::NotesFooterLink::GitHub,
            kit,
        ));

    // Right rail: version transition + verification checklist + scope + named working sessions + CTA.
    let version_card = col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Version").font(kit.ty.small).color(c.text_muted))
                .child(
                    text(format!(
                        "v{} → v{}",
                        proto.current_version, proto.target_version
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
                .child(text("Install").font(kit.ty.small).color(c.text_muted))
                .child(
                    text("Shaman.app")
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                ),
        )
        .children(
            matches!(proto.state, ProtoUpdateState::Ready { .. }).then(|| {
                col()
                    .w_full()
                    .pt(6.0)
                    .gap(4.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(rune::icon(&SHIELD_CHECK_ICON, 12.0).color(ok))
                            .child(
                                text("Ed25519 manifest verified")
                                    .font(kit.ty.small)
                                    .color(c.text_muted),
                            ),
                    )
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(rune::icon(&SHIELD_CHECK_ICON, 12.0).color(ok))
                            .child(
                                text("Apple Developer ID + smoke test")
                                    .font(kit.ty.small)
                                    .color(c.text_muted),
                            ),
                    )
            }),
        );

    // Scope & explicit named working sessions panel (key structural difference from A and C!).
    let mut impact_card = col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            text(if proto.remote_outlook {
                "This machine only · studio unaffected"
            } else {
                "This machine"
            })
            .font(kit.ty.small_medium)
            .color(c.text_base),
        )
        .child(
            text(shared::scope_sentence(&outlook))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    if working > 0 {
        let mut sessions_col = col()
            .w_full()
            .pt(6.0)
            .gap(5.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                text(format!("{working} working sessions will be interrupted:"))
                    .font(kit.ty.small_medium)
                    .color(c.warning.fg)
                    .wrap(),
            );
        for sess in WORKING_SESSIONS.iter().take(working) {
            sessions_col = sessions_col.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(el().size(5.0, 5.0).radius(2.5).fill(c.warning.fg))
                    .child(
                        text(sess.title)
                            .font(kit.ty.small)
                            .color(c.text_base)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(text(sess.duration).font(kit.ty.small).color(c.text_faint)),
            );
        }
        impact_card = impact_card.child(sessions_col);
    } else {
        impact_card = impact_card.child(
            text("No sessions are working right now.")
                .font(kit.ty.small)
                .color(ok),
        );
    }

    // Rail bottom action block — includes Variant B's inline two-step interrupt confirm when working > 0!
    let rail_actions = match &proto.state {
        ProtoUpdateState::Available {
            manual: Some(reason),
        } => col()
            .w_full()
            .gap(8.0)
            .child(shared::manual_guidance_box(
                *reason,
                proto.copied_command,
                kit,
            ))
            .child(
                Button::new("Close")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit)
                    .w_full(),
            ),
        ProtoUpdateState::Downloading { percent, .. } => col()
            .w_full()
            .gap(8.0)
            .child(
                text(format!("Downloading… {percent}%"))
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            )
            .child(shared::progress_bar(*percent, None, 4.5, kit))
            .child(
                Button::new("Continue in background")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit)
                    .w_full(),
            ),
        ProtoUpdateState::Error { message, .. } => col()
            .w_full()
            .gap(8.0)
            .child(text(*message).font(kit.ty.small).color(c.danger.fg).wrap())
            .child(
                Button::new("Retry download")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press_tx(Window::proto_update_start_download)
                    .build(kit)
                    .w_full(),
            ),
        ProtoUpdateState::Available { manual: None } => col()
            .w_full()
            .gap(6.0)
            .child(
                Button::new("Download v0.6.0")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press_tx(Window::proto_update_start_download)
                    .build(kit)
                    .w_full(),
            )
            .child(
                Button::new("Snooze")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_dismiss)
                    .build(kit)
                    .w_full(),
            ),
        ProtoUpdateState::Ready { .. } => {
            if proto.b_confirm_interrupt {
                col()
                    .w_full()
                    .padding(10.0)
                    .gap(8.0)
                    .radius(kit.radius.md)
                    .fill(c.layer_02)
                    .border(1.0, c.danger.fg)
                    .child(
                        text(format!(
                            "Interrupt {working} working sessions and restart now?"
                        ))
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .wrap(),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .child(
                                Button::new("Back")
                                    .variant(ButtonVariant::Ghost)
                                    .control_size(ControlSize::Small)
                                    .on_press(Window::proto_update_b_cancel_interrupt)
                                    .build(kit)
                                    .grow(1.0),
                            )
                            .child(
                                Button::new("Interrupt & install")
                                    .variant(ButtonVariant::Danger)
                                    .control_size(ControlSize::Small)
                                    .on_press_tx(Window::proto_update_begin_apply_tx)
                                    .build(kit)
                                    .key("proto-b-confirm-interrupt")
                                    .grow(1.0),
                            ),
                    )
            } else {
                let primary_variant = if working > 0 {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Contrast
                };
                col()
                    .w_full()
                    .gap(6.0)
                    .child(
                        Button::new("Install & restart")
                            .variant(primary_variant)
                            .control_size(ControlSize::Regular)
                            .on_press_tx(Window::proto_update_b_primary_click)
                            .build(kit)
                            .key("proto-b-install")
                            .w_full(),
                    )
                    .child(
                        Button::new("Snooze")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(Window::proto_update_dismiss)
                            .build(kit)
                            .key("proto-b-snooze")
                            .w_full(),
                    )
            }
        }
        _ => col().w_full().child(
            Button::new("Close")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press(Window::proto_update_close_surface)
                .build(kit)
                .w_full(),
        ),
    };

    let right_rail = col()
        .w(284.0)
        .padding(16.0)
        .gap(12.0)
        .fill(c.layer_02)
        .border_sides([0.0, 0.0, 0.0, 1.0], c.border_base)
        .child(version_card)
        .children(
            (!matches!(proto.state, ProtoUpdateState::Available { manual: Some(_) }))
                .then_some(impact_card),
        )
        .child(col().grow(1.0))
        .child(rail_actions);

    let body = row().w_full().min_h(0.0).child(left_col).child(right_rail);

    let panel = col()
        .key("proto-b-sheet")
        .role("dialog")
        .label("Update to Shaman 0.6.0")
        .w_full()
        .max_w(760.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body);

    let panel = kit.elevate(panel, &kit.elevation.overlay);

    layer.push(
        el().key("proto-b-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(Window::proto_update_close_surface)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("proto-b-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

/// Variant B's Settings integration: top "Software update" summary card inside General tab + `updates.mode` row.
pub(crate) fn settings_top_card(proto: &UpdatePrototype, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let ok = theme::role(kit, StatusRole::Success);
    let info = theme::role(kit, StatusRole::Info);

    let (status_badge, badge_color) = match &proto.state {
        ProtoUpdateState::Ready { .. } => ("v0.6.0 ready to install", info),
        ProtoUpdateState::Available { manual: None } => ("v0.6.0 available", info),
        ProtoUpdateState::Available { manual: Some(m) } => (m.badge_text(), c.warning.fg),
        ProtoUpdateState::Downloading { .. } => ("Downloading v0.6.0…", info),
        ProtoUpdateState::Checking { .. } => ("Checking…", c.text_muted),
        ProtoUpdateState::Error { .. } => ("Last check failed", c.danger.fg),
        _ => ("Up to date", ok),
    };

    let primary_action = match &proto.state {
        ProtoUpdateState::Checking { .. } => {
            crate::controls::busy_button("Checking…", ControlSize::Small, kit)
        }
        ProtoUpdateState::Ready { .. } | ProtoUpdateState::Available { .. } => {
            Button::new("Review v0.6.0")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|w: &mut Window| {
                    w.settings.pose_close();
                    w.proto_update_open_review();
                })
                .build(kit)
        }
        _ => Button::new("Check now")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label_with(|font, ink| {
                row()
                    .gap(5.0)
                    .center_y()
                    .child(rune::icon(&REFRESH_ICON, 12.0).color(ink))
                    .child(text("Check now").font(font).color(ink))
            })
            .on_press_tx(Window::proto_update_check_now)
            .build(kit),
    };

    let top_bar = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(format!("Shaman v{}", proto.current_version))
                                .font(kit.ty.ui_medium)
                                .color(c.text_base),
                        )
                        .child(
                            text(status_badge)
                                .font(kit.ty.small_medium)
                                .color(badge_color),
                        ),
                )
                .child(
                    text("/Applications/Shaman.app · Stable track · Ed25519 verified")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .truncate(),
                ),
        )
        .child(primary_action);

    let mode_line = if stacked {
        col()
            .w_full()
            .pt(10.0)
            .gap(8.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                text(format!("Updates: {}", proto.mode.summary()))
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
            .child(shared::mode_segmented_control(proto.mode, kit))
    } else {
        row()
            .w_full()
            .pt(10.0)
            .gap(12.0)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text("Update mode")
                            .font(kit.ty.small_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(proto.mode.summary())
                            .font(kit.ty.small)
                            .color(c.text_muted),
                    ),
            )
            .child(shared::mode_segmented_control(proto.mode, kit))
    };

    col()
        .key("proto-b-settings-card")
        .w_full()
        .px(8.0)
        .pt(6.0)
        .pb(10.0)
        .child(
            col()
                .w_full()
                .padding(14.0)
                .gap(10.0)
                .radius(kit.radius.lg)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .child(top_bar)
                .child(mode_line),
        )
}
