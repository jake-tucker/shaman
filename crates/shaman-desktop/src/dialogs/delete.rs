//! The Delete session confirmation dialog (spec E17): names the Session by its Title and offers "Delete" and "Cancel"
//! with keyboard focus starting on "Cancel".
//!
//! Never opens on a Working Session (whose menu item and palette entry are dimmed with the reason). If the Session
//! begins working while the dialog stands open, or if the Server refuses deletion, the dialog says the refusal in a
//! line of its own and stays open.

use rune::{El, Key, KeyEvent, LiveRegion, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{SessionErrorCode, SessionReference};

use crate::chords::{bare_chord, button_label_with_key, format_chord, tooltip_with_chord};
use crate::run::Ask;
use crate::window::Window;

/// Title of the Delete confirmation dialog.
pub(crate) const TITLE: &str = "Delete session";

/// Action button labels.
pub(crate) const DELETE: &str = "Delete";
pub(crate) const CANCEL: &str = "Cancel";

/// Refusal wording when a Working Session cannot be deleted.
pub(crate) const WORKING_REFUSAL: &str = "Stop this session before deleting it";

/// Maximum width of the Delete confirmation dialog, in points.
const DIALOG_WIDTH: f32 = 440.0;

/// State of the Delete confirmation dialog while open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeleteDialog {
    pub(crate) session: SessionReference,
    /// The Session's Title as known when the dialog opened, used as fallback if the listing updates.
    pub(crate) title: String,
    /// True while a `DeleteSession` request is in flight.
    pub(crate) deleting: bool,
    /// A refusal or error from the Server (or caught on confirm), shown in a line of its own inside the dialog.
    pub(crate) error: Option<String>,
}

/// Draws the Delete confirmation dialog and its scrim into `layer` when open.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(dialog) = &window.dialogs.delete else {
        return;
    };
    let c = &kit.c;
    let unreachable = crate::sessions::is_origin_unreachable(window, &dialog.session.origin);
    let banner = crate::unreachable::dialog_banner_for_origin(
        window,
        &dialog.session.origin,
        "delete-dialog",
        kit,
    );
    let live_refusal = window.model.delete_session_refusal(&dialog.session);
    let refusal = live_refusal.as_deref().or(dialog.error.as_deref());
    let title = live_session_title(window, dialog);
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

    let mut head_left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(TITLE)
                .key("delete-dialog-title")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(remote) = dialog.session.origin.remote_name() {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key("delete-dialog-outlook")
                .font(kit.ty.small)
                .color(c.text_muted)
                .truncate()
                .min_w(0.0),
        );
    }

    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .disabled(dialog.deleting)
        .build(kit)
        .key("delete-dialog-close")
        .size(22.0, 22.0);
    let close_button = if dialog.deleting {
        close_button
    } else {
        close_button
            .help(tooltip_with_chord("Close", &esc_hint))
            .shortcut_hint(esc_hint.clone())
            .on_press(Window::cancel_delete_dialog)
    };

    let header = row()
        .key("delete-dialog-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(head_left)
        .child(close_button);

    let mut body = col()
        .key("delete-dialog-body")
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text(format!("Delete “{title}”?"))
                .key("delete-dialog-prompt")
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text("This session and its history will be removed.")
                .key("delete-dialog-note")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    if let Some(reason) = refusal {
        body = body.child(
            text(reason.to_owned())
                .key("delete-dialog-error")
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    let delete_disabled = dialog.deleting || unreachable || live_refusal.is_some();
    let delete_btn = if dialog.deleting {
        let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
        Button::new("Deleting…")
            .variant(ButtonVariant::Loading)
            .control_size(ControlSize::Regular)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(spinner)
                    .child(text("Deleting…").font(font).color(ink))
            })
            .build(kit)
            .key("delete-dialog-confirm")
            .busy(true)
    } else {
        Button::new(DELETE)
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Regular)
            .disabled(delete_disabled)
            .on_press(Window::confirm_delete_dialog)
            .build(kit)
            .key("delete-dialog-confirm")
            .press_on_return()
    };

    // Keys start on "Cancel" (spec E17), and Return activates whichever button holds focus.
    let cancel_btn = Button::new(CANCEL)
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .disabled(dialog.deleting)
        .label_with(button_label_with_key(CANCEL, esc_hint))
        .on_press(Window::cancel_delete_dialog)
        .build(kit)
        .key("delete-dialog-cancel")
        .autofocus()
        .press_on_return();

    let footer = row()
        .key("delete-dialog-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(cancel_btn)
        .child(delete_btn);

    let panel = col()
        .key("delete-dialog")
        .role("dialog")
        .label(TITLE)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .min_w(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .children(banner)
        .child(body)
        .child(footer);
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if dialog.deleting {
        panel.modal_trap()
    } else {
        panel
            .modal(true, Window::cancel_delete_dialog)
            .modal_click_outside(true)
    };
    let panel = panel.on_key_preview(delete_key);

    layer.push(
        el().key("delete-dialog-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("delete-dialog-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}

fn live_session_title(window: &Window, dialog: &DeleteDialog) -> String {
    if window.model.open().reference() == Some(&dialog.session)
        && let Some(snapshot) = window.model.open().snapshot()
        && !snapshot.title.trim().is_empty()
    {
        return snapshot.title.clone();
    }
    if let Some(listed) = window.model.sidebar().listed_session(&dialog.session) {
        return crate::sessions::title(listed);
    }
    dialog.title.clone()
}

/// Keys while the Delete confirmation dialog stands open: Esc cancels (unless deletion is in flight); Return and Space
/// are handled directly by Rune on whichever button holds focus, starting on "Cancel".
fn delete_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.cancel_delete_dialog();
        }
        return true;
    }
    false
}

impl Window {
    /// Opens the Delete confirmation dialog for the open Session (from the palette or macOS menu bar).
    pub(crate) fn open_delete_dialog_for_open_session(&mut self) -> bool {
        let Some(session) = self.model.open().reference().cloned() else {
            return false;
        };
        self.open_delete_dialog(session);
        true
    }

    /// Opens the Delete confirmation dialog for the highlighted Sidebar row (`⌘D` / `Ctrl+D` in Sidebar).
    pub(crate) fn delete_highlighted_sidebar_row(&mut self) -> bool {
        let Some(session) = self.active_sidebar_highlight() else {
            return false;
        };
        self.open_delete_dialog(session);
        true
    }

    /// Opens the Delete confirmation dialog for `session`, refusing without opening if `session` is Working, a
    /// Subagent, or on an Unreachable Remote.
    pub(crate) fn open_delete_dialog(&mut self, session: SessionReference) {
        if self.refuse_origin_if_unreachable(&session.origin) {
            return;
        }
        if let Some(reason) = self.model.delete_session_refusal(&session) {
            self.model.say(reason);
            return;
        }
        let (title, _) = self.session_title_and_icon(&session);
        self.prepare_for_session_dialog();
        self.dialogs.delete = Some(DeleteDialog {
            session,
            title,
            deleting: false,
            error: None,
        });
    }

    /// Confirms deletion from the Delete dialog. If the Session began working while the dialog stood open, records
    /// the refusal inside the dialog and stays open without asking the Server.
    pub(crate) fn confirm_delete_dialog(&mut self) {
        let Some(session) = self
            .dialogs
            .delete
            .as_ref()
            .filter(|dialog| !dialog.deleting)
            .map(|dialog| dialog.session.clone())
        else {
            return;
        };
        if crate::sessions::is_origin_unreachable(self, &session.origin) {
            self.model.present_recovery_now(&session.origin);
            return;
        }
        if let Some(reason) = self.model.delete_session_refusal(&session) {
            if let Some(dialog) = &mut self.dialogs.delete {
                dialog.error = Some(reason);
            }
            return;
        }
        if let Some(dialog) = &mut self.dialogs.delete {
            dialog.deleting = true;
            dialog.error = None;
        }
        self.reply(vec![Ask::Runtime(RuntimeRequest::DeleteSession {
            session,
        })]);
    }

    /// Cancels the Delete dialog when no deletion is in flight and restores keyboard focus.
    pub(crate) fn cancel_delete_dialog(&mut self) {
        if self
            .dialogs
            .delete
            .as_ref()
            .is_some_and(|dialog| dialog.deleting)
        {
            return;
        }
        if self.dialogs.delete.take().is_some() {
            self.restore_focus_after_session_dialog();
        }
    }

    /// Lands a confirmed deletion response from the runtime: closes the Delete dialog if open on `session`.
    pub(crate) fn land_session_deleted(&mut self, session: &SessionReference) {
        self.note_session_deleted_in_dialogs(session);
    }

    /// Lands a deletion refusal/failure from the Server: keeps the Delete dialog open with the refusal in a line of
    /// its own (mapping `WorkingSession` to the plain-English refusal sentence).
    pub(crate) fn land_session_deletion_failed(
        &mut self,
        session: &SessionReference,
        code: Option<SessionErrorCode>,
        error: String,
    ) {
        let message = match code {
            Some(SessionErrorCode::WorkingSession) => WORKING_REFUSAL.to_owned(),
            Some(SessionErrorCode::SubagentSession) => {
                "A subagent's session is deleted with its parent".to_owned()
            }
            _ => error,
        };
        if let Some(dialog) = self
            .dialogs
            .delete
            .as_mut()
            .filter(|dialog| &dialog.session == session)
        {
            dialog.deleting = false;
            dialog.error = Some(message);
        } else {
            self.model.say(message);
        }
    }
}
