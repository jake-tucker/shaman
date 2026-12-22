//! The confirmation an apply is asked through, as the "Restart server" dialog asks a restart (`src/restart.rs`): `460
//! pt` wide, saying it updates and restarts this machine's Shaman whatever the Outlook is turned to, and how many
//! Sessions working here it interrupts, its button Danger where any are.

use rune::{El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::update::{LocalWork, scope_sentence, working_sentence};

use super::Surface;
use crate::chords::{bare_chord, button_label_with_key, format_chord, tooltip_with_chord};
use crate::window::Window;

/// The confirmation's primary button.
pub(crate) const UPDATE_AND_RESTART: &str = "Update & restart";

/// The confirmation's width at most, in points.
const DIALOG_WIDTH: f32 = 460.0;

/// How many Sessions working on this machine an apply interrupts: as read for the confirmation, and as the Sidebar
/// lists them until that reading is in.
pub(crate) fn working_here(window: &Window) -> usize {
    match window.model.update().local_work() {
        LocalWork::Read(titles) => titles.len(),
        LocalWork::Unread | LocalWork::Reading | LocalWork::Failed => {
            window.model.local_working_sessions()
        }
    }
}

/// Pushes the confirmation and its scrim into `layer` while it stands.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if window.update.surface != Surface::Confirming {
        return;
    }
    let c = &kit.c;
    let target = window
        .model
        .update()
        .release()
        .map(|release| release.version.clone())
        .unwrap_or_default();
    let title = format!("Update Shaman to {target}");
    let working = working_here(window);
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(title.clone())
                .key("update-confirm-title")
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
                .help(tooltip_with_chord("Close", &esc_hint))
                .on_press(Window::close_update_surface)
                .build(kit)
                .key("update-confirm-close")
                .shortcut_hint(esc_hint.clone())
                .size(22.0, 22.0),
        );

    let mut body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text(scope_sentence(window.model.open_origin()))
                .key("update-confirm-scope")
                .font(kit.ty.body)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(working_sentence(working))
                .key("update-confirm-working")
                .font(kit.ty.body)
                .color(if working > 0 {
                    c.warning.fg
                } else {
                    c.text_muted
                })
                .wrap(),
        );
    if let LocalWork::Read(titles) = window.model.update().local_work() {
        for (index, title) in titles.iter().enumerate() {
            body = body.child(
                text(format!("· {title}"))
                    .key(format!("update-confirm-session-{index}"))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate(),
            );
        }
    }

    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .label_with(button_label_with_key("Cancel", esc_hint))
                .on_press(Window::close_update_surface)
                .build(kit)
                .key("update-confirm-cancel"),
        )
        .child(
            Button::new(UPDATE_AND_RESTART)
                .variant(if working > 0 {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Contrast
                })
                .control_size(ControlSize::Regular)
                .label_with(button_label_with_key(UPDATE_AND_RESTART, enter_hint))
                .on_press(Window::confirm_update_apply)
                .build(kit)
                .key("update-confirm-apply")
                .default_button()
                .autofocus(),
        );

    let panel = col()
        .key("update-confirm")
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .min_w(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .token_motion(kit.motion.overlay)
        .child(header)
        .child(body)
        .child(footer);
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal(true, Window::close_update_surface)
        .modal_click_outside(true)
        .on_key_preview(super::surface_key);

    layer.push(
        el().key("update-confirm-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(kit.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("update-confirm-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}
