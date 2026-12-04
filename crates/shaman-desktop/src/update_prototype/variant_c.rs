//! Variant C — "Band pill + Anchored popover + Restart-style confirmation + Updates Settings tab"
//!
//! - Surfacing: Quiet compact pill in the Band's trailing cluster right beside the Command Palette
//!   button (zero vertical shift of the main view and zero sidebar space cost).
//! - Review: Clicking the pill drops a lightweight, scrim-free anchored popover (380pt) right
//!   below the band for quick browsing of highlights.
//! - Apply confirmation: Clicking "Update…" closes the popover and opens a dedicated 460pt
//!   confirmation modal mirroring `restart.rs` ("Restart server") 1-to-1 — separating browsing
//!   from the high-stakes interrupt decision.
//! - Settings: Dedicated 3rd tab (`Updates`) in the Settings header switcher (`General | Providers | Updates`).

use rune::{Cursor, El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::status::StatusRole;

use super::{
    OpenSurface, ProtoUpdateState, REFRESH_ICON, SHIELD_CHECK_ICON, UPDATE_ICON, UpdatePrototype,
    shared,
};
use crate::theme;
use crate::window::Window;

/// Quiet pill in the Band's trailing cluster (beside the Command Palette button).
pub(crate) fn band_pill(proto: &UpdatePrototype, kit: &Kit) -> Option<El> {
    if proto.dismissed || proto.state.is_blocking_overlay() {
        return None;
    }
    let c = &kit.c;
    let info = theme::role(kit, StatusRole::Info);
    let err = theme::role(kit, StatusRole::Error);
    let active = proto.surface == OpenSurface::Review;

    let inner = match &proto.state {
        ProtoUpdateState::UpToDate { .. }
        | ProtoUpdateState::Checking { .. }
        | ProtoUpdateState::Applying { .. }
        | ProtoUpdateState::RelaunchFallback => return None,
        ProtoUpdateState::Ready { .. } => row()
            .gap(5.0)
            .center_y()
            .child(el().size(6.0, 6.0).radius(3.0).fill(info))
            .child(
                text(format!("Update {}", proto.target_version))
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            ),
        ProtoUpdateState::Available { manual: None } => row()
            .gap(5.0)
            .center_y()
            .child(rune::icon(&UPDATE_ICON, 12.0).color(c.icon_muted))
            .child(
                text(format!("v{}", proto.target_version))
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            ),
        ProtoUpdateState::Available { manual: Some(_) } => row()
            .gap(5.0)
            .center_y()
            .child(rune::icon(&UPDATE_ICON, 12.0).color(c.warning.fg))
            .child(
                text(format!("v{} · manual", proto.target_version))
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            ),
        ProtoUpdateState::Downloading { percent, .. } => row()
            .gap(5.0)
            .center_y()
            .child(Spinner::new().size(11.0).color(c.icon_muted).build(kit))
            .child(
                text(format!("{percent}%"))
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            ),
        ProtoUpdateState::Verifying { .. } => row()
            .gap(5.0)
            .center_y()
            .child(Spinner::new().size(11.0).color(c.icon_muted).build(kit))
            .child(
                text("Verifying")
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            ),
        ProtoUpdateState::Error { .. } => row()
            .gap(5.0)
            .center_y()
            .child(text("×").font(kit.ty.small_medium).color(err))
            .child(text("Update failed").font(kit.ty.small_medium).color(err)),
    };

    let pill = kit
        .interactive(
            row()
                .px(8.0)
                .py(3.0)
                .radius(999.0)
                .fill(if active { c.layer_02 } else { c.layer_01 })
                .border(
                    1.0,
                    if active {
                        c.border_strong
                    } else {
                        c.border_base
                    },
                )
                .center_y()
                .child(inner),
        )
        .key("proto-c-band-pill")
        .role("button")
        .label("Software update")
        .help("Inspect Shaman update")
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .on_press(Window::proto_update_toggle_popover);

    Some(pill)
}

/// Anchored popover beneath the Band pill (no scrim), streamlined full-notes Split Sheet,
/// OR dedicated Restart-style confirmation modal.
pub(crate) fn overlay(window: &Window, proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    match proto.surface {
        OpenSurface::None => {}
        OpenSurface::Review => popover(window, proto, kit, layer),
        OpenSurface::FullNotes => full_notes_sheet(proto, kit, layer),
        OpenSurface::ConfirmApply => confirm_dialog(window, proto, kit, layer),
    }
}

/// Scrim-free anchored 380pt popover below the band's trailing cluster.
fn popover(window: &Window, proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;

    let status_sub = match &proto.state {
        ProtoUpdateState::Ready { staged_label } => *staged_label,
        ProtoUpdateState::Available { manual: None } => "Available to download",
        ProtoUpdateState::Available { manual: Some(m) } => m.badge_text(),
        ProtoUpdateState::Downloading { .. } => "Downloading in background…",
        ProtoUpdateState::Verifying { .. } => "Verifying signature & binary…",
        ProtoUpdateState::Error { .. } => "Download failed",
        _ => "Up to date",
    };

    let header = row()
        .w_full()
        .px(14.0)
        .py(11.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(
                            text(format!("Shaman {}", proto.target_version))
                                .font(kit.ty.ui_medium)
                                .color(c.text_base),
                        )
                        .children(
                            matches!(proto.state, ProtoUpdateState::Ready { .. })
                                .then(|| shared::verified_pill(kit)),
                        ),
                )
                .child(text(status_sub).font(kit.ty.small).color(c.text_muted)),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Close popover")
                .on_press(Window::proto_update_close_surface)
                .build(kit)
                .size(20.0, 20.0),
        );

    let mut body = col().w_full().px(14.0).py(12.0).gap(10.0);
    match &proto.state {
        ProtoUpdateState::Available {
            manual: Some(reason),
        } => {
            body = body
                .child(shared::manual_guidance_box(
                    *reason,
                    proto.copied_command,
                    kit,
                ))
                .child(shared::release_notes_list(
                    150.0,
                    true,
                    shared::NotesFooterLink::FullNotesSheet,
                    kit,
                ));
        }
        ProtoUpdateState::Downloading { percent, .. } => {
            let mb = (f32::from(*percent) / 100.0) * 30.0;
            body = body
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .child(
                            text("Downloading package")
                                .font(kit.ty.small_medium)
                                .color(c.text_base),
                        )
                        .child(
                            text(format!("{percent}% · {mb:.1} / 30 MB"))
                                .font(kit.ty.small)
                                .color(c.text_muted),
                        ),
                )
                .child(shared::progress_bar(*percent, None, 4.0, kit))
                .child(shared::release_notes_list(
                    170.0,
                    true,
                    shared::NotesFooterLink::FullNotesSheet,
                    kit,
                ));
        }
        ProtoUpdateState::Error { message, .. } => {
            body = body.child(text(*message).font(kit.ty.small).color(c.danger.fg).wrap());
        }
        _ => {
            body = body.child(shared::release_notes_list(
                210.0,
                true,
                shared::NotesFooterLink::FullNotesSheet,
                kit,
            ));
        }
    }

    let footer = match &proto.state {
        ProtoUpdateState::Ready { .. } => row()
            .w_full()
            .px(14.0)
            .py(10.0)
            .gap(8.0)
            .justify_between()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Snooze")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_dismiss)
                    .build(kit)
                    .key("proto-c-hide"),
            )
            .child(
                Button::new("Update…")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_open_confirm)
                    .build(kit)
                    .key("proto-c-open-confirm"),
            ),
        ProtoUpdateState::Available { manual: None } => row()
            .w_full()
            .px(14.0)
            .py(10.0)
            .gap(8.0)
            .justify_between()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Snooze")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_dismiss)
                    .build(kit),
            )
            .child(
                Button::new("Download")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .on_press_tx(Window::proto_update_start_download)
                    .build(kit),
            ),
        ProtoUpdateState::Error { .. } => row()
            .w_full()
            .px(14.0)
            .py(10.0)
            .gap(8.0)
            .justify_end()
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Retry")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .on_press_tx(Window::proto_update_start_download)
                    .build(kit),
            ),
        _ => row()
            .w_full()
            .px(14.0)
            .py(10.0)
            .justify_end()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(
                Button::new("Close")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_close_surface)
                    .build(kit),
            ),
    };

    let pop_w = 380.0_f32;
    let x = (window.layout_width - pop_w - 48.0).max(16.0);
    let y = 44.0_f32;

    let card = col()
        .key("proto-c-popover")
        .role("dialog")
        .label("Update summary")
        .w(pop_w)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
        .child(footer);

    let card = kit.elevate(card, &kit.elevation.overlay);

    // Transparent backdrop for click-outside dismiss (no dark scrim — lightweight popover!).
    layer.push(
        el().key("proto-c-popover-backdrop")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .on_press(Window::proto_update_close_surface)
            .a11y_hidden(),
    );
    layer.push(
        el().key("proto-c-popover-anchor")
            .absolute(x, y)
            .child(card),
    );
}

/// Streamlined Split Sheet opened from "View full release notes" in Variant C's popover:
/// full scrollable multi-version changelog + GitHub fallback link on the left; version/install/
/// verification info + "Update…" / "Snooze" on the right (omitting the "This machine" impact card,
/// which belongs in the dedicated Restart-style confirmation modal).
fn full_notes_sheet(proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;
    let ok = theme::role(kit, StatusRole::Success);

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(Window::proto_update_close_surface)
        .build(kit)
        .key("proto-c-sheet-close")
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
        ProtoUpdateState::Ready { .. } => col()
            .w_full()
            .gap(6.0)
            .child(
                Button::new("Update…")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .on_press(Window::proto_update_open_confirm)
                    .build(kit)
                    .key("proto-c-sheet-update")
                    .w_full(),
            )
            .child(
                Button::new("Snooze")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(Window::proto_update_dismiss)
                    .build(kit)
                    .key("proto-c-sheet-snooze")
                    .w_full(),
            ),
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
        .w(264.0)
        .padding(16.0)
        .gap(12.0)
        .fill(c.layer_02)
        .border_sides([0.0, 0.0, 0.0, 1.0], c.border_base)
        .child(version_card)
        .child(col().grow(1.0))
        .child(rail_actions);

    let panel = col()
        .key("proto-c-sheet")
        .role("dialog")
        .label("Update to Shaman 0.6.0")
        .w_full()
        .max_w(760.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(row().w_full().min_h(0.0).child(left_col).child(right_rail));

    let panel = kit.elevate(panel, &kit.elevation.overlay);

    layer.push(
        el().key("proto-c-sheet-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(Window::proto_update_close_surface)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("proto-c-sheet-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

/// Dedicated 460pt confirmation dialog mirroring `restart.rs` ("Restart server") 1-to-1.
fn confirm_dialog(window: &Window, proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;
    let working = proto.local_working_count;
    let outlook = proto.outlook_for_copy();
    let esc_hint = crate::chords::format_chord(
        window.platform,
        crate::chords::bare_chord(shaman_client_model::chord::Key::Esc),
    );
    let enter_hint = crate::chords::format_chord(
        window.platform,
        crate::chords::bare_chord(shaman_client_model::chord::Key::Enter),
    );

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(format!("Update Shaman to {}", proto.target_version))
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label("Close")
                .on_press(Window::proto_update_close_surface)
                .build(kit)
                .size(22.0, 22.0),
        );

    let body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text(shared::scope_sentence(&outlook))
                .font(kit.ty.body)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(shared::working_sentence(working))
                .font(kit.ty.body)
                .color(if working > 0 {
                    c.warning.fg
                } else {
                    c.text_muted
                })
                .wrap(),
        );

    let primary_variant = if working > 0 {
        ButtonVariant::Danger
    } else {
        ButtonVariant::Contrast
    };
    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .justify_end()
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .label_with(crate::chords::button_label_with_key("Cancel", esc_hint))
                .on_press(Window::proto_update_close_surface)
                .build(kit)
                .key("proto-c-confirm-cancel"),
        )
        .child(
            Button::new("Update & restart")
                .variant(primary_variant)
                .control_size(ControlSize::Regular)
                .label_with(crate::chords::button_label_with_key(
                    "Update & restart",
                    enter_hint,
                ))
                .on_press_tx(Window::proto_update_begin_apply_tx)
                .build(kit)
                .key("proto-c-confirm-apply"),
        );

    let dialog = col()
        .key("proto-c-confirm-dialog")
        .role("alertdialog")
        .label("Update Shaman")
        .w_full()
        .max_w(460.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
        .child(footer);

    let dialog = kit.elevate(dialog, &kit.elevation.overlay);

    layer.push(
        el().key("proto-c-confirm-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .on_press(Window::proto_update_close_surface)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("proto-c-confirm-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(dialog),
    );
}

/// Variant C's dedicated 3rd Settings tab (`Updates`).
pub(crate) fn settings_updates_body(proto: &UpdatePrototype, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let ok = theme::role(kit, StatusRole::Success);
    let info = theme::role(kit, StatusRole::Info);

    let (headline, detail, badge_color) = match &proto.state {
        ProtoUpdateState::UpToDate { checked_label } => (
            format!("Shaman v{} is up to date", proto.current_version),
            (*checked_label).to_owned(),
            ok,
        ),
        ProtoUpdateState::Checking { .. } => (
            "Checking for updates…".to_owned(),
            "Querying GitHub Releases (rate-limit-free)".to_owned(),
            c.text_muted,
        ),
        ProtoUpdateState::Available { manual: None } => (
            format!("Shaman v{} is available", proto.target_version),
            "Download and verify before installing.".to_owned(),
            info,
        ),
        ProtoUpdateState::Available { manual: Some(m) } => (
            format!("Shaman v{} is available", proto.target_version),
            m.badge_text().to_owned(),
            c.warning.fg,
        ),
        ProtoUpdateState::Downloading { percent, .. } => (
            format!("Downloading Shaman v{}…", proto.target_version),
            format!("{percent}% complete"),
            info,
        ),
        ProtoUpdateState::Verifying { .. } => (
            format!("Verifying Shaman v{}…", proto.target_version),
            "Checking Ed25519 signature, SHA-256, and Apple Developer ID.".to_owned(),
            info,
        ),
        ProtoUpdateState::Ready { staged_label } => (
            format!("Shaman v{} is ready to install", proto.target_version),
            (*staged_label).to_owned(),
            info,
        ),
        ProtoUpdateState::Error { message, .. } => (
            "Update check or download failed".to_owned(),
            (*message).to_owned(),
            c.danger.fg,
        ),
        _ => (
            "Update in progress…".to_owned(),
            String::new(),
            c.text_muted,
        ),
    };

    let primary_btn = match &proto.state {
        ProtoUpdateState::Checking { .. } => {
            crate::controls::busy_button("Checking…", ControlSize::Regular, kit)
        }
        ProtoUpdateState::Ready { .. } => Button::new("Update & restart…")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Regular)
            .on_press(|w: &mut Window| {
                w.settings.pose_close();
                w.proto_update_open_confirm();
            })
            .build(kit),
        ProtoUpdateState::Available { manual: None } => Button::new("Download v0.6.0")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Regular)
            .on_press_tx(Window::proto_update_start_download)
            .build(kit),
        _ => Button::new("Check for updates")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Regular)
            .label_with(|font, ink| {
                row()
                    .gap(5.0)
                    .center_y()
                    .child(rune::icon(&REFRESH_ICON, 13.0).color(ink))
                    .child(text("Check for updates").font(font).color(ink))
            })
            .on_press_tx(Window::proto_update_check_now)
            .build(kit),
    };

    let mut hero = col()
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .radius(kit.radius.lg)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(3.0)
                        .child(text(headline).font(kit.ty.ui_medium).color(c.text_base))
                        .child(text(detail).font(kit.ty.small).color(badge_color).wrap())
                        .child(
                            text(format!(
                                "Installed: v{} · /Applications/Shaman.app · Stable track",
                                proto.current_version
                            ))
                            .font(kit.ty.small)
                            .color(c.text_faint),
                        ),
                )
                .child(primary_btn),
        );

    if let ProtoUpdateState::Downloading { percent, .. } = &proto.state {
        hero = hero.child(shared::progress_bar(*percent, None, 4.5, kit));
    }
    if let ProtoUpdateState::Available {
        manual: Some(reason),
    } = &proto.state
    {
        hero = hero.child(shared::manual_guidance_box(
            *reason,
            proto.copied_command,
            kit,
        ));
    }

    let mode_text = col()
        .gap(2.0)
        .min_w(0.0)
        .child(
            text("Automatic updates")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text("Auto downloads and verifies updates in the background; restart always waits for your confirmation.")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
    let mode_row = if stacked {
        col()
            .w_full()
            .gap(8.0)
            .child(mode_text)
            .child(shared::mode_segmented_control(proto.mode, kit))
    } else {
        row()
            .w_full()
            .gap(16.0)
            .center_y()
            .child(mode_text.grow(1.0))
            .child(shared::mode_segmented_control(proto.mode, kit))
    };

    let mut body = col()
        .key("proto-c-settings-updates")
        .w_full()
        .padding(20.0)
        .gap(16.0)
        .child(hero)
        .child(mode_row);

    if proto.state.has_release_surface() {
        body = body.child(
            col()
                .w_full()
                .pt(12.0)
                .gap(8.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                .child(
                    text(format!("Release notes for v{}", proto.target_version))
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(shared::release_notes_list(
                    200.0,
                    false,
                    shared::NotesFooterLink::GitHub,
                    kit,
                )),
        );
    }
    body
}
