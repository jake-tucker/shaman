//! The confirmation standing over the settings sheet before something is removed: a `440 pt` modal drawn as the Delete
//! session dialog is (`dialogs/delete.rs`), asking its question over what it ends, with the keys on "Cancel". While the
//! Server works on it the dialog cannot be dismissed; what it refuses is said inside it, and it stays to be asked again.

use rune::{El, LiveRegion, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::chord::Key as ModelKey;

use crate::chords::{bare_chord, button_label_with_key, format_chord};
use crate::window::Window;

/// The dialog's width, as the Delete session dialog's.
pub(super) const DIALOG_WIDTH: f32 = 440.0;

/// One confirmation, as it stands.
pub(super) struct Confirmation {
    /// What its elements are keyed by: the dialog itself, and `-scrim`, `-prompt`, `-error`, `-cancel` and `-confirm`
    /// after it.
    pub(super) key: &'static str,
    /// What the dialog is called.
    pub(super) label: String,
    /// What heads it, where anything does.
    pub(super) header: Option<El>,
    pub(super) question: String,
    /// What answering yes ends.
    pub(super) effects: El,
    /// What the Server refused it with, as it was last asked.
    pub(super) failure: Option<String>,
    /// What answers yes.
    pub(super) confirm: &'static str,
    /// What that says while the Server works on it, where it does.
    pub(super) running: Option<&'static str>,
    pub(super) on_confirm: fn(&mut Window, &mut Tx),
    pub(super) on_cancel: fn(&mut Window, &mut Tx),
}

impl Confirmation {
    /// Draws it and its scrim into `layer`.
    pub(super) fn draw(self, window: &Window, kit: &Kit, layer: &mut Vec<El>) {
        let c = &kit.c;
        let key = |part: &str| format!("{}-{part}", self.key);
        let running = self.running.is_some();
        let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

        let body = col()
            .w_full()
            .px(16.0)
            .py(14.0)
            .gap(10.0)
            .child(
                text(self.question)
                    .key(key("prompt"))
                    .font(kit.ty.body_medium)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(self.effects)
            .children(self.failure.map(|failure| {
                text(failure)
                    .key(key("error"))
                    .role("status")
                    .live_region(LiveRegion::Polite)
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap()
            }));
        let confirm = match self.running {
            Some(running) => {
                crate::controls::busy_button(running, ControlSize::Regular, kit).key(key("confirm"))
            }
            None => Button::new(self.confirm)
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Regular)
                .on_press(self.on_confirm)
                .build(kit)
                .key(key("confirm"))
                .press_on_return(),
        };
        let cancel = Button::new("Cancel")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Regular)
            .disabled(running)
            .label_with(button_label_with_key("Cancel", esc_hint))
            .on_press(self.on_cancel)
            .build(kit)
            .key(key("cancel"))
            .autofocus()
            .press_on_return();
        let panel = col()
            .key(self.key)
            .role("dialog")
            .label(self.label)
            .w_full()
            .max_w(DIALOG_WIDTH)
            .min_w(0.0)
            .radius(kit.radius.xl)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .children(self.header)
            .child(body)
            .child(
                row()
                    .w_full()
                    .px(16.0)
                    .py(12.0)
                    .gap(8.0)
                    .center_y()
                    .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                    .child(el().grow(1.0))
                    .child(cancel)
                    .child(confirm),
            );
        let panel = kit.elevate(panel, &kit.elevation.overlay);
        let panel = if running {
            panel.modal_trap()
        } else {
            panel
                .modal_tx(true, self.on_cancel)
                .modal_click_outside(true)
        };
        layer.push(
            el().key(key("scrim"))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(c.scrim)
                .a11y_hidden(),
        );
        layer.push(
            col()
                .key(key("layer"))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(16.0)
                .center()
                .child(panel),
        );
    }
}
