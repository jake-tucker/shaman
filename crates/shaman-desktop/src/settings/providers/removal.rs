//! The confirmation an ACP Provider's "Uninstall…" or "Remove…" opens: a `440 pt` modal over the settings sheet,
//! drawn as the Delete session dialog is (`dialogs/delete.rs`), naming the Provider and saying that past Sessions on
//! it stay readable and what runs in its place afterwards, where anything does. Keys start on "Cancel". While the
//! Server works on it the dialog cannot be dismissed; a refusal, a `409 Conflict` such as a Session on the Provider
//! Working among them, is said inside it in a line of its own, and it stays open to be asked again.

use rune::{El, LiveRegion, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::provider_management::{Removal, RemovalKind};
use shaman_protocol::ProviderId;

use super::{ProvidersRequest, RemovalDialog, providers_ask};
use crate::chords::{bare_chord, button_label_with_key, format_chord, tooltip_with_chord};
use crate::window::Window;

/// The dialog's width, as the Delete session dialog's.
pub(crate) const DIALOG_WIDTH: f32 = 440.0;

/// Element keys of the dialog.
pub(crate) const DIALOG_KEY: &str = "provider-removal";
pub(crate) const SCRIM_KEY: &str = "provider-removal-scrim";
pub(crate) const TITLE_KEY: &str = "provider-removal-title";
pub(crate) const PROMPT_KEY: &str = "provider-removal-prompt";
pub(crate) const NOTES_KEY: &str = "provider-removal-notes";
pub(crate) const ERROR_KEY: &str = "provider-removal-error";
pub(crate) const CLOSE_KEY: &str = "provider-removal-close";
pub(crate) const CANCEL_KEY: &str = "provider-removal-cancel";
pub(crate) const CONFIRM_KEY: &str = "provider-removal-confirm";

impl Window {
    /// Opens the confirmation for removing `provider`.
    pub(crate) fn open_provider_removal(
        &mut self,
        provider: ProviderId,
        name: String,
        removal: Removal,
        tx: &mut Tx,
    ) {
        self.settings.providers.removal = Some(RemovalDialog {
            provider,
            name,
            removal,
            removing: None,
            failure: None,
        });
        tx.focus_when_shown(CANCEL_KEY, false);
    }

    /// Shuts the confirmation, unless the Server is working on it.
    pub(crate) fn cancel_provider_removal(&mut self, tx: &mut Tx) {
        if self
            .settings
            .providers
            .removal
            .as_ref()
            .is_some_and(|dialog| dialog.removing.is_some())
        {
            return;
        }
        if self.settings.providers.removal.take().is_some() {
            tx.focus_when_shown(super::REMOVE_KEY, false);
        }
    }

    /// Asks the Server to remove the Provider the confirmation names.
    pub(crate) fn confirm_provider_removal(&mut self) {
        let request_id = self.settings.providers.take_request_id();
        let Some(dialog) = self.settings.providers.removal.as_mut() else {
            return;
        };
        if dialog.removing.is_some() {
            return;
        }
        dialog.removing = Some(request_id);
        dialog.failure = None;
        let provider = dialog.provider.clone();
        let request = match dialog.removal.kind {
            RemovalKind::Uninstall => ProvidersRequest::Uninstall {
                request_id,
                provider,
            },
            RemovalKind::Remove => ProvidersRequest::RemoveManual {
                request_id,
                provider,
            },
        };
        self.reply(vec![providers_ask(request)]);
    }
}

/// Draws the confirmation and its scrim into `layer` when open, over the settings sheet.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(dialog) = &window.settings.providers.removal else {
        return;
    };
    let c = &kit.c;
    let kind = dialog.removal.kind;
    let removing = dialog.removing.is_some();
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .disabled(removing)
        .build(kit)
        .key(CLOSE_KEY)
        .size(22.0, 22.0);
    let close_button = if removing {
        close_button
    } else {
        close_button
            .help(tooltip_with_chord("Close", &esc_hint))
            .shortcut_hint(esc_hint.clone())
            .on_press_tx(Window::cancel_provider_removal)
    };

    let header = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(kind.title())
                .key(TITLE_KEY)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(close_button);

    let mut notes = col().key(NOTES_KEY).w_full().gap(4.0);
    for note in dialog.removal.notes() {
        notes = notes.child(text(note).font(kit.ty.small).color(c.text_muted).wrap());
    }
    let mut body = col()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text(format!("{} “{}”?", kind.action(), dialog.name))
                .key(PROMPT_KEY)
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(notes);
    if let Some(failure) = &dialog.failure {
        body = body.child(
            text(failure.message.clone())
                .key(ERROR_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    let confirm = if removing {
        let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
        let running = kind.running();
        Button::new(running)
            .variant(ButtonVariant::Loading)
            .control_size(ControlSize::Regular)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(spinner)
                    .child(text(running).font(font).color(ink))
            })
            .build(kit)
            .key(CONFIRM_KEY)
            .busy(true)
    } else {
        Button::new(kind.action())
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Regular)
            .on_press(Window::confirm_provider_removal)
            .build(kit)
            .key(CONFIRM_KEY)
            .press_on_return()
    };
    let cancel = Button::new("Cancel")
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .disabled(removing)
        .label_with(button_label_with_key("Cancel", esc_hint))
        .on_press_tx(Window::cancel_provider_removal)
        .build(kit)
        .key(CANCEL_KEY)
        .autofocus()
        .press_on_return();

    let footer = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(cancel)
        .child(confirm);

    let panel = col()
        .key(DIALOG_KEY)
        .role("dialog")
        .label(kind.title())
        .w_full()
        .max_w(DIALOG_WIDTH)
        .min_w(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
        .child(footer);
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if removing {
        panel.modal_trap()
    } else {
        panel
            .modal_tx(true, Window::cancel_provider_removal)
            .modal_click_outside(true)
    };

    layer.push(
        el().key(SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("provider-removal-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}
