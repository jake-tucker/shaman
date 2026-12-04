//! The overlay an apply is watched through, as the reconnect overlay stands while this machine's Server is lost
//! (`src/reconnect.rs`): `440 pt` wide over a scrim across the whole window, saying what the helper's journal says it
//! is doing and that a failed start is put back. Once Shaman was updated under the window it says so while the window
//! quits, and, should the window still be open a while later, offers "Quit".

use rune::{El, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit, Spinner};
use shaman_client_model::update::{apply_step_words, rollback_reassurance, rolling_back_words};

use super::UPDATED;
use crate::window::Window;

/// The overlay's width at most, in points.
const CARD_WIDTH: f32 = 440.0;

/// What the overlay says beneath its heading while the window quits for the build it was updated to.
fn quitting_words(target: &str) -> String {
    format!("Shaman {target} is ready. Closing this window so it opens in its place…")
}

/// Pushes the applying overlay and its scrim into `layer` while it stands. Called last, it stands over everything.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if !window.applying_overlay_open() {
        return;
    }
    let c = &kit.c;
    let apply = window.model.update().apply();
    // Handed over, the version is the one the window quit for, whatever the new build's updater has said since.
    let target = match &window.update.handover {
        Some(handover) => handover.target.clone(),
        None => apply
            .map(|apply| apply.target_version.clone())
            .unwrap_or_default(),
    };
    let from = apply
        .map(|apply| apply.from_version.clone())
        .unwrap_or_default();

    let card = match &window.update.handover {
        Some(handover) if handover.still_open => col()
            .key("update-applying")
            .role("alertdialog")
            .label("Shaman was updated")
            .child(
                text(UPDATED)
                    .key("update-applying-title")
                    .font(kit.ty.body_medium)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                text(format!(
                    "Shaman {target} is installed and its server is running, but this window couldn't close by itself."
                ))
                .key("update-applying-step")
                .font(kit.ty.body)
                .color(c.text_muted)
                .wrap(),
            )
            .child(
                row().key("update-applying-actions").gap(8.0).child(
                    Button::new("Quit")
                        .variant(ButtonVariant::Contrast)
                        .on_press_tx(Window::quit)
                        .build(kit)
                        .key("update-applying-quit")
                        .default_button()
                        .autofocus(),
                ),
            ),
        _ => {
            let step = match (&window.update.handover, apply) {
                (Some(_), _) => quitting_words(&target),
                (None, Some(apply)) if apply.rolling_back => rolling_back_words(&from, &target),
                (None, Some(apply)) => {
                    apply_step_words(apply.step, &target).unwrap_or_else(|| quitting_words(&target))
                }
                (None, None) => String::new(),
            };
            col()
                .key("update-applying")
                .role("alertdialog")
                .label("Updating Shaman")
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(10.0)
                        .center_y()
                        .child(Spinner::new().size(14.0).color(c.icon_muted).build(kit))
                        .child(
                            text(format!("Updating Shaman to {target}…"))
                                .key("update-applying-title")
                                .font(kit.ty.body_medium)
                                .color(c.text_base),
                        ),
                )
                .child(
                    text(step)
                        .key("update-applying-step")
                        .font(kit.ty.body)
                        .color(c.text_muted)
                        .wrap(),
                )
                .child(
                    text(rollback_reassurance(&from, &target))
                        .key("update-applying-reassurance")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .wrap(),
                )
        }
    };
    let card = card
        .w_full()
        .max_w(CARD_WIDTH)
        .min_w(0.0)
        .padding(20.0)
        .gap(12.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .token_motion(kit.motion.overlay);
    let card = kit.elevate(card, &kit.elevation.overlay).modal_trap();

    layer.push(
        el().key("update-applying-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(kit.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("update-applying-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(card),
    );
}
