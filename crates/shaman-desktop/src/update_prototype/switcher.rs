//! Floating bottom-center prototype switcher & scenario bar, shared by all three variants.
//!
//! Visually distinct (`bg_inverse` pill with `elevation.overlay`) so it is obviously not part of
//! the design being evaluated. Provides `←`/`→` variant switching, live state readout, quick
//! scenario presets (`Ready`, `Avail`, `Down`, `Apply`, `Manual`, `Err`, `Rollback`, `UpToDate`),
//! Working-session & Remote-Outlook toggles, Settings toggle, Light/Dark toggle, and Reset.

use rune::{Cursor, El, col, el, row, text};
use rune_kit::Kit;

use super::{ProtoUpdateState, StatePreset, UpdatePrototype};
use crate::window::Window;

/// Renders the floating bottom-center prototype switcher bar into `layer`.
pub(crate) fn view(window: &Window, proto: &UpdatePrototype, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;

    let divider = || {
        el().w(1.0)
            .h(14.0)
            .fill(c.text_inverse.alpha(0.22))
            .a11y_hidden()
    };

    let prev_btn = el()
        .key("proto-switcher-prev")
        .role("button")
        .label("Previous variant")
        .cursor(Cursor::Pointer)
        .px(7.0)
        .py(3.0)
        .radius(6.0)
        .hover_fill(c.contrast_hover)
        .on_press(Window::proto_update_prev_variant)
        .child(text("←").font(kit.ty.ui_medium).color(c.text_inverse));

    let label = row()
        .key("proto-switcher-label")
        .gap(6.0)
        .center_y()
        .px(3.0)
        .child(
            text("PROTOTYPE")
                .font(kit.ty.small_medium)
                .color(c.text_inverse.alpha(0.58)),
        )
        .child(
            text(format!(
                "{} ({})",
                proto.variant.key(),
                proto.variant.name()
            ))
            .font(kit.ty.small_medium)
            .color(c.text_inverse),
        );

    let next_btn = el()
        .key("proto-switcher-next")
        .role("button")
        .label("Next variant")
        .cursor(Cursor::Pointer)
        .px(7.0)
        .py(3.0)
        .radius(6.0)
        .hover_fill(c.contrast_hover)
        .on_press(Window::proto_update_next_variant)
        .child(text("→").font(kit.ty.ui_medium).color(c.text_inverse));

    let state_text = text(format!("{} · {}", proto.state_digest(), proto.last_action))
        .key("proto-switcher-state")
        .font(kit.ty.small)
        .color(c.text_inverse.alpha(0.8))
        .truncate()
        .max_w(340.0);

    let settings_btn =
        el().key("proto-switcher-settings")
            .role("button")
            .label("Toggle Settings sheet")
            .cursor(Cursor::Pointer)
            .px(7.0)
            .py(3.0)
            .radius(6.0)
            .fill(if window.settings.is_open() {
                c.bg_accent
            } else {
                c.bg_inverse
            })
            .hover_fill(c.contrast_hover)
            .on_press(Window::proto_update_open_settings)
            .child(text("Settings").font(kit.ty.small_medium).color(
                if window.settings.is_open() {
                    c.text_contrast
                } else {
                    c.text_inverse
                },
            ));

    let theme_label = if kit.dark { "Light" } else { "Dark" };
    let theme_btn = el()
        .key("proto-switcher-theme")
        .role("button")
        .label("Toggle light or dark theme")
        .cursor(Cursor::Pointer)
        .px(7.0)
        .py(3.0)
        .radius(6.0)
        .hover_fill(c.contrast_hover)
        .on_press(Window::proto_update_toggle_theme)
        .child(
            text(theme_label)
                .font(kit.ty.small_medium)
                .color(c.text_inverse),
        );

    let reset_btn = el()
        .key("proto-switcher-reset")
        .role("button")
        .label("Reset prototype state")
        .cursor(Cursor::Pointer)
        .px(7.0)
        .py(3.0)
        .radius(6.0)
        .hover_fill(c.contrast_hover)
        .on_press(Window::proto_update_reset)
        .child(
            text("Reset")
                .font(kit.ty.small_medium)
                .color(c.text_inverse.alpha(0.85)),
        );

    let main_pill = row()
        .key("proto-switcher-pill")
        .center_y()
        .gap(5.0)
        .px(10.0)
        .py(5.0)
        .radius(999.0)
        .fill(c.bg_inverse)
        .border(1.0, c.border_strong)
        .child(prev_btn)
        .child(label)
        .child(next_btn)
        .child(divider())
        .child(state_text)
        .child(divider())
        .child(settings_btn)
        .child(theme_btn)
        .child(reset_btn);

    // Row 2: Compact scenario presets + context toggles (Working turns, Remote Outlook, Apply edge cases).
    let preset_chip = |title: &'static str, preset: StatePreset, active: bool| {
        el().key(format!("proto-preset-{title}"))
            .role("button")
            .label(format!("Switch state to {title}"))
            .cursor(Cursor::Pointer)
            .px(7.0)
            .py(2.0)
            .radius(999.0)
            .fill(if active { c.bg_accent } else { c.bg_inverse })
            .hover_fill(c.contrast_hover)
            .on_press(move |w: &mut Window| w.proto_update_set_preset(preset))
            .child(text(title).font(kit.ty.small_medium).color(if active {
                c.text_contrast
            } else {
                c.text_inverse.alpha(0.82)
            }))
    };

    let is_ready = matches!(proto.state, ProtoUpdateState::Ready { .. });
    let is_avail = matches!(proto.state, ProtoUpdateState::Available { manual: None });
    let is_down = matches!(
        proto.state,
        ProtoUpdateState::Downloading { .. } | ProtoUpdateState::Verifying { .. }
    );
    let is_apply = matches!(
        proto.state,
        ProtoUpdateState::Applying { .. } | ProtoUpdateState::RelaunchFallback
    );
    let is_manual = matches!(proto.state, ProtoUpdateState::Available { manual: Some(_) });
    let is_err = matches!(proto.state, ProtoUpdateState::Error { .. });
    let is_rollback = proto.rollback_notice.is_some();
    let is_uptodate = matches!(proto.state, ProtoUpdateState::UpToDate { .. }) && !is_rollback;

    let manual_title = if is_manual {
        match proto.state {
            ProtoUpdateState::Available { manual: Some(m) } => m.short_label(),
            _ => "Manual",
        }
    } else {
        "Manual"
    };

    let working_btn = el()
        .key("proto-toggle-working")
        .role("button")
        .label("Toggle local working sessions")
        .cursor(Cursor::Pointer)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .hover_fill(c.contrast_hover)
        .on_press(Window::proto_update_toggle_working)
        .child(
            text(if proto.local_working_count == 0 {
                "Working: 0"
            } else {
                "Working: 2"
            })
            .font(kit.ty.small_medium)
            .color(c.text_inverse),
        );

    let outlook_btn = el()
        .key("proto-toggle-outlook")
        .role("button")
        .label("Toggle local or remote outlook")
        .cursor(Cursor::Pointer)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .hover_fill(c.contrast_hover)
        .on_press(Window::proto_update_toggle_outlook)
        .child(
            text(if proto.remote_outlook {
                "Outlook: studio"
            } else {
                "Outlook: Local"
            })
            .font(kit.ty.small_medium)
            .color(c.text_inverse),
        );

    let mut controls_pill = row()
        .key("proto-switcher-controls")
        .center_y()
        .gap(3.0)
        .px(8.0)
        .py(4.0)
        .radius(999.0)
        .fill(c.bg_inverse)
        .border(1.0, c.border_strong)
        .child(preset_chip("Ready", StatePreset::Ready, is_ready))
        .child(preset_chip("Avail", StatePreset::Available, is_avail))
        .child(preset_chip("Down", StatePreset::Downloading, is_down))
        .child(preset_chip("Apply", StatePreset::Applying, is_apply))
        .child(preset_chip(manual_title, StatePreset::Manual, is_manual))
        .child(preset_chip("Err", StatePreset::Error, is_err))
        .child(preset_chip("Rollback", StatePreset::Rollback, is_rollback))
        .child(preset_chip("UpToDate", StatePreset::UpToDate, is_uptodate))
        .child(divider())
        .child(working_btn)
        .child(outlook_btn);

    // Extra edge-case triggers while Applying overlay is showing.
    if is_apply {
        controls_pill = controls_pill
            .child(divider())
            .child(
                el().key("proto-sim-rollback")
                    .role("button")
                    .label("Simulate health rollback")
                    .cursor(Cursor::Pointer)
                    .px(7.0)
                    .py(2.0)
                    .radius(999.0)
                    .hover_fill(c.contrast_hover)
                    .on_press(Window::proto_update_simulate_rollback)
                    .child(
                        text("Fail→Rollback")
                            .font(kit.ty.small_medium)
                            .color(c.text_inverse),
                    ),
            )
            .child(
                el().key("proto-sim-quit-refused")
                    .role("button")
                    .label("Simulate quit refused fallback")
                    .cursor(Cursor::Pointer)
                    .px(7.0)
                    .py(2.0)
                    .radius(999.0)
                    .hover_fill(c.contrast_hover)
                    .on_press(Window::proto_update_simulate_quit_refused)
                    .child(
                        text("Quit fallback")
                            .font(kit.ty.small_medium)
                            .color(c.text_inverse),
                    ),
            );
    }

    let stack = col()
        .items_center()
        .gap(6.0)
        .child(kit.elevate(controls_pill, &kit.elevation.overlay))
        .child(kit.elevate(main_pill, &kit.elevation.overlay));

    let bar_h = 74.0;
    let y = (window.viewport[1] - bar_h - 12.0).max(12.0);
    layer.push(
        row()
            .key("proto-switcher-layer")
            .absolute(0.0, y)
            .w_full()
            .justify_center()
            .child(stack),
    );
}
