//! Variant A — "Notice strip + Unified release dialog"
//!
//! - Surfacing: Top notice strip directly below the band (matching `notice_strip.rs`), dismissible.
//! - Review & Confirm: Single centered modal dialog (520pt) combining version header, scrollable
//!   release notes, scope/working-turn confirmation, and one-step Install & restart (or Download /
//!   manual upgrade command).
//! - Settings: "Updates" group inside the General tab (`updates.mode` segmented row + compact
//!   version/status and "Check for updates" row).

use rune::{El, LiveRegion, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::status::StatusRole;

use super::{OpenSurface, ProtoUpdateState, REFRESH_ICON, UPDATE_ICON, UpdatePrototype, shared};
use crate::theme;
use crate::window::Window;

/// Notice strip directly beneath the band (same geometry as `notice_strip.rs`).
pub(crate) fn notice_strip(proto: &UpdatePrototype, kit: &Kit) -> Option<El> {
    if proto.dismissed {
        return None;
    }
    let c = &kit.c;

    match &proto.state {
        ProtoUpdateState::UpToDate { .. }
        | ProtoUpdateState::Checking { .. }
        | ProtoUpdateState::Applying { .. }
        | ProtoUpdateState::RelaunchFallback => None,

        ProtoUpdateState::Ready { .. } => {
            let strip = row()
                .key("proto-a-strip-row")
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
                        .child(
                            rune::icon(&UPDATE_ICON, 14.0)
                                .color(theme::role(kit, StatusRole::Info)),
                        )
                        .child(
                            text(format!(
                                "Shaman {} is ready to install.",
                                proto.target_version
                            ))
                            .font(kit.ty.small_medium)
                            .color(c.text_base)
                            .truncate()
                            .min_w(0.0),
                        )
                        .child(
                            text("Downloaded & verified")
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(
                    Button::new("Review & install")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(Window::proto_update_open_review)
                        .build(kit)
                        .key("proto-a-strip-action"),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Dismiss notice")
                        .on_press(Window::proto_update_dismiss)
                        .build(kit)
                        .key("proto-a-strip-dismiss"),
                );
            Some(col().key("proto-a-strip").w_full().min_w(0.0).child(strip))
        }

        ProtoUpdateState::Available { manual } => {
            let (msg, action_label) = match manual {
                None => (
                    format!("Shaman {} is available.", proto.target_version),
                    "Review & download",
                ),
                Some(reason) => (
                    format!(
                        "Shaman {} is available ({}).",
                        proto.target_version,
                        reason.badge_text().to_lowercase()
                    ),
                    "Upgrade instructions",
                ),
            };
            let strip = row()
                .key("proto-a-strip-row")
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
                        .child(rune::icon(&UPDATE_ICON, 14.0).color(c.icon_muted))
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
                    Button::new(action_label)
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(Window::proto_update_open_review)
                        .build(kit)
                        .key("proto-a-strip-action"),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Dismiss notice")
                        .on_press(Window::proto_update_dismiss)
                        .build(kit)
                        .key("proto-a-strip-dismiss"),
                );
            Some(col().key("proto-a-strip").w_full().min_w(0.0).child(strip))
        }

        ProtoUpdateState::Downloading { percent, .. } => {
            let mb = (f32::from(*percent) / 100.0) * 30.0;
            let strip = row()
                .key("proto-a-strip-row")
                .w_full()
                .min_w(0.0)
                .px(16.0)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .fill(c.layer_01)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(Spinner::new().size(12.0).color(c.icon_muted).build(kit))
                .child(
                    text(format!(
                        "Downloading Shaman {}… {}% ({mb:.1} / 30.0 MB)",
                        proto.target_version, percent
                    ))
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0),
                )
                .child(shared::progress_bar(*percent, Some(120.0), 4.0, kit))
                .child(row().grow(1.0))
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(Window::proto_update_cancel_download)
                        .build(kit)
                        .key("proto-a-strip-cancel"),
                );
            Some(col().key("proto-a-strip").w_full().min_w(0.0).child(strip))
        }

        ProtoUpdateState::Verifying { .. } => {
            let strip = row()
                .key("proto-a-strip-row")
                .w_full()
                .min_w(0.0)
                .px(16.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .fill(c.layer_01)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(Spinner::new().size(12.0).color(c.icon_muted).build(kit))
                .child(
                    text(format!(
                        "Verifying Shaman {} signature and smoke check…",
                        proto.target_version
                    ))
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .grow(1.0)
                    .min_w(0.0),
                );
            Some(col().key("proto-a-strip").w_full().min_w(0.0).child(strip))
        }

        ProtoUpdateState::Error { message, .. } => {
            let err = theme::role(kit, StatusRole::Error);
            let strip = row()
                .key("proto-a-strip-row")
                .w_full()
                .min_w(0.0)
                .px(16.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .fill(c.layer_01)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(text("×").font(kit.ty.small_medium).color(err))
                .child(
                    text(*message)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Retry")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press_tx(Window::proto_update_start_download)
                        .build(kit)
                        .key("proto-a-strip-retry"),
                )
                .child(
                    IconButton::new(kit.glyph.close)
                        .variant(IconButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label("Dismiss notice")
                        .on_press(Window::proto_update_dismiss)
                        .build(kit)
                        .key("proto-a-strip-dismiss"),
                );
            Some(col().key("proto-a-strip").w_full().min_w(0.0).child(strip))
        }
    }
}

/// Unified centered Release & Confirmation dialog (520pt wide).
pub(crate) fn overlay(_window: &Window, proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    if proto.surface != OpenSurface::Review {
        return;
    }
    let c = &kit.c;
    let working = proto.local_working_count;
    let outlook = proto.outlook_for_copy();

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(Window::proto_update_close_surface)
        .build(kit)
        .key("proto-a-dialog-close")
        .size(22.0, 22.0);

    let mut header_left = col()
        .gap(2.0)
        .grow(1.0)
        .min_w(0.0)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    text(format!("Shaman {}", proto.target_version))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!("from v{}", proto.current_version))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .children(
                    matches!(proto.state, ProtoUpdateState::Ready { .. })
                        .then(|| shared::verified_pill(kit)),
                ),
        )
        .child(
            text("Stable release · Desktop app (Shaman.app)")
                .font(kit.ty.small)
                .color(c.text_faint),
        );
    header_left = header_left.min_w(0.0);

    let header = row()
        .w_full()
        .px(18.0)
        .py(14.0)
        .center_y()
        .gap(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(header_left)
        .child(close_btn);

    let mut body = col()
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(14.0)
        .child(shared::release_notes_list(
            250.0,
            false,
            shared::NotesFooterLink::GitHub,
            kit,
        ));

    // Contextual footer panel inside the dialog: manual guidance OR integrated apply impact summary.
    match &proto.state {
        ProtoUpdateState::Available {
            manual: Some(reason),
        } => {
            body = body.child(shared::manual_guidance_box(
                *reason,
                proto.copied_command,
                kit,
            ));
        }
        ProtoUpdateState::Downloading { percent, .. } => {
            let mb = (f32::from(*percent) / 100.0) * 30.0;
            body = body.child(
                col()
                    .w_full()
                    .padding(12.0)
                    .gap(8.0)
                    .radius(kit.radius.lg)
                    .fill(c.layer_02)
                    .border(1.0, c.border_base)
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .center_y()
                            .child(
                                text("Downloading & verifying…")
                                    .font(kit.ty.small_medium)
                                    .color(c.text_base),
                            )
                            .child(
                                text(format!("{percent}% ({mb:.1} / 30.0 MB)"))
                                    .font(kit.ty.small)
                                    .color(c.text_muted),
                            ),
                    )
                    .child(shared::progress_bar(*percent, None, 5.0, kit)),
            );
        }
        ProtoUpdateState::Error { message, .. } => {
            body = body.child(
                col()
                    .w_full()
                    .padding(12.0)
                    .gap(4.0)
                    .radius(kit.radius.lg)
                    .fill(c.layer_02)
                    .border(1.0, c.border_base)
                    .child(
                        text("Update failed")
                            .font(kit.ty.small_medium)
                            .color(c.danger.fg),
                    )
                    .child(text(*message).font(kit.ty.small).color(c.text_muted).wrap()),
            );
        }
        _ => {
            // Integrated Restart-style scope & working-turn confirmation block (no second modal!).
            body = body.child(
                col()
                    .w_full()
                    .padding(12.0)
                    .gap(6.0)
                    .radius(kit.radius.lg)
                    .fill(c.layer_02)
                    .border(1.0, c.border_base)
                    .child(
                        text(shared::scope_sentence(&outlook))
                            .font(kit.ty.small)
                            .color(c.text_base)
                            .wrap(),
                    )
                    .child(
                        text(shared::working_sentence(working))
                            .font(kit.ty.small_medium)
                            .color(if working > 0 {
                                c.warning.fg
                            } else {
                                c.text_muted
                            })
                            .wrap(),
                    ),
            );
        }
    }

    let footer = match &proto.state {
        ProtoUpdateState::Ready { .. } => {
            let primary_variant = if working > 0 {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Contrast
            };
            row()
                .w_full()
                .px(18.0)
                .py(12.0)
                .gap(8.0)
                .justify_end()
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                .child(
                    Button::new("Remind me later")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Regular)
                        .on_press(Window::proto_update_dismiss)
                        .build(kit)
                        .key("proto-a-later"),
                )
                .child(
                    Button::new("Install & restart")
                        .variant(primary_variant)
                        .control_size(ControlSize::Regular)
                        .on_press_tx(Window::proto_update_begin_apply_tx)
                        .build(kit)
                        .key("proto-a-install"),
                )
        }
        ProtoUpdateState::Available { manual: None } => row()
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(8.0)
            .justify_end()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Remind me later")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_dismiss)
                    .build(kit),
            )
            .child(
                Button::new("Download update")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press_tx(Window::proto_update_start_download)
                    .build(kit)
                    .key("proto-a-download"),
            ),
        ProtoUpdateState::Available { manual: Some(_) } => row()
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(8.0)
            .justify_end()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Open GitHub Release")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_open_github)
                    .build(kit),
            )
            .child(
                Button::new("Done")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit),
            ),
        ProtoUpdateState::Downloading { .. } => row()
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(8.0)
            .justify_end()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Hide to background")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit),
            ),
        ProtoUpdateState::Error { .. } => row()
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(8.0)
            .justify_end()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Close")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit),
            )
            .child(
                Button::new("Retry download")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press_tx(Window::proto_update_start_download)
                    .build(kit),
            ),
        _ => row()
            .w_full()
            .px(18.0)
            .py(12.0)
            .justify_end()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Close")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit),
            ),
    };

    let panel = col()
        .key("proto-a-dialog")
        .role("dialog")
        .label("Software update")
        .w_full()
        .max_w(520.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
        .child(footer);

    let panel = kit.elevate(panel, &kit.elevation.overlay);

    layer.push(
        el().key("proto-a-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(Window::proto_update_close_surface)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("proto-a-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

/// Variant A's Settings integration: an "Updates" group inside the General tab matching existing rows.
pub(crate) fn settings_group(proto: &UpdatePrototype, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;

    let heading = text("Updates")
        .role("heading")
        .level(2)
        .font(kit.ty.small)
        .color(c.text_muted)
        .px(8.0)
        .pt(4.0)
        .pb(4.0);

    // Row 1: `updates.mode` Setting (matches SettingGroup::General from #953).
    let mode_text = col()
        .gap(2.0)
        .min_w(0.0)
        .child(
            text("Automatic updates")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text("Choose whether Shaman downloads updates in the background, only notifies, or checks manually.")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    let mode_control = shared::mode_segmented_control(proto.mode, kit);
    let mode_row = if stacked {
        col()
            .w_full()
            .px(8.0)
            .py(8.0)
            .gap(8.0)
            .radius(kit.radius.md)
            .child(mode_text)
            .child(mode_control)
    } else {
        row()
            .w_full()
            .px(8.0)
            .py(8.0)
            .gap(16.0)
            .center_y()
            .child(mode_text.grow(1.0))
            .child(mode_control)
    };

    // Row 2: Compact version, live status & Check for updates action.
    let status_sub = match &proto.state {
        ProtoUpdateState::UpToDate { checked_label } => {
            format!("Up to date · {checked_label}")
        }
        ProtoUpdateState::Checking { .. } => "Checking for updates…".to_owned(),
        ProtoUpdateState::Available { manual: None } => {
            format!("v{} is available to download.", proto.target_version)
        }
        ProtoUpdateState::Available { manual: Some(m) } => {
            format!(
                "v{} is available ({}).",
                proto.target_version,
                m.badge_text()
            )
        }
        ProtoUpdateState::Downloading { percent, .. } => {
            format!("Downloading v{} ({percent}%)…", proto.target_version)
        }
        ProtoUpdateState::Verifying { .. } => {
            format!("Verifying v{}…", proto.target_version)
        }
        ProtoUpdateState::Ready { staged_label } => {
            format!(
                "v{} ready to install · {staged_label}",
                proto.target_version
            )
        }
        ProtoUpdateState::Error { message, .. } => (*message).to_owned(),
        _ => "Update in progress…".to_owned(),
    };

    let status_text = col()
        .gap(2.0)
        .min_w(0.0)
        .child(
            text(format!("Shaman v{} (desktop)", proto.current_version))
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text(status_sub)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    let action_btn = match &proto.state {
        ProtoUpdateState::Checking { .. } => {
            crate::controls::busy_button("Checking…", ControlSize::Small, kit)
        }
        ProtoUpdateState::Ready { .. } => Button::new("Review & install")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| {
                w.settings.pose_close();
                w.proto_update_open_review();
            })
            .build(kit),
        ProtoUpdateState::Available { .. } => Button::new("Review update")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press(|w: &mut Window| {
                w.settings.pose_close();
                w.proto_update_open_review();
            })
            .build(kit),
        _ => Button::new("Check for updates")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label_with(|font, ink| {
                row()
                    .gap(5.0)
                    .center_y()
                    .child(rune::icon(&REFRESH_ICON, 12.0).color(ink))
                    .child(text("Check for updates").font(font).color(ink))
            })
            .on_press_tx(Window::proto_update_check_now)
            .build(kit),
    };

    let status_row = if stacked {
        col()
            .w_full()
            .px(8.0)
            .py(8.0)
            .gap(8.0)
            .child(status_text)
            .child(action_btn)
    } else {
        row()
            .w_full()
            .px(8.0)
            .py(8.0)
            .gap(16.0)
            .center_y()
            .child(status_text.grow(1.0))
            .child(action_btn)
    };

    col()
        .key("proto-a-settings-group")
        .w_full()
        .gap(2.0)
        .child(heading)
        .child(mode_row)
        .child(status_row)
}
