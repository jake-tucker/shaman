//! The confirmation an ACP Provider's "Uninstall…" or "Remove…" opens ([`Confirmation`]), naming the Provider and saying
//! that past Sessions on it stay readable and what runs in its place afterwards, where anything does. What the Server
//! refuses it with is said inside it, a `409 Conflict` such as a Session on the Provider Working in a line of its own.

use rune::{El, Tx, col, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::provider_management::{self, Removal, RemovalKind};
use shaman_protocol::ProviderId;

use super::{ProvidersRequest, RemovalDialog, providers_ask};
use crate::chords::{bare_chord, format_chord, tooltip_with_chord};
use crate::settings::confirmation::Confirmation;
use crate::window::Window;

/// Element keys of the dialog.
pub(crate) const DIALOG_KEY: &str = "provider-removal";
pub(crate) const TITLE_KEY: &str = "provider-removal-title";
#[cfg(test)]
pub(crate) const PROMPT_KEY: &str = "provider-removal-prompt";
pub(crate) const NOTES_KEY: &str = "provider-removal-notes";
#[cfg(test)]
pub(crate) const ERROR_KEY: &str = "provider-removal-error";
pub(crate) const CLOSE_KEY: &str = "provider-removal-close";
pub(crate) const CANCEL_KEY: &str = "provider-removal-cancel";
#[cfg(test)]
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
            .shortcut_hint(esc_hint)
            .on_press(Window::cancel_provider_removal)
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
    Confirmation {
        key: DIALOG_KEY,
        label: kind.title().to_owned(),
        header: Some(header),
        question: format!("{} “{}”?", kind.action(), dialog.name),
        effects: notes,
        failure: dialog.failure.as_ref().map(|failure| {
            provider_management::act_failed_words(
                kind.verb(),
                &failure.message,
                failure.is_conflict(),
            )
        }),
        confirm: kind.action(),
        running: removing.then(|| kind.running()),
        on_confirm: |w, _| w.confirm_provider_removal(),
        on_cancel: Window::cancel_provider_removal,
    }
    .draw(window, kit, layer);
}
