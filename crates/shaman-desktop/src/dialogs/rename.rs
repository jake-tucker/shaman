//! The Rename session dialog (spec E17): a single-line Title field with a character count against
//! `MAX_TITLE_CHARS`, "Derive a title" (`⌘G` / `Ctrl+G`) where the Session's Origin offers one, Return to save, Esc to
//! cancel (or stop an in-flight derivation), and any validation, derivation, or save failure shown inside it.

use rune::{El, Key, KeyEvent, LiveRegion, TextEdit, Tx, col, el, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{MAX_TITLE_CHARS, SessionReference, one_line_title};

use crate::chords::{bare_chord, button_label_with_key, format_chord, matches, tooltip_with_chord};
use crate::composer::bare;
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

/// Title of the Rename dialog.
pub(crate) const TITLE: &str = "Rename session";

/// Label of the title derivation button when offered by the Session's Origin.
pub(crate) const DERIVE_A_TITLE: &str = "Derive a title";

/// Maximum width of the Rename dialog, in points.
const DIALOG_WIDTH: f32 = 460.0;

/// Draws the Rename dialog and its scrim into `layer` when open.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(view) = window.dialogs.rename.view() else {
        return;
    };
    let c = &kit.c;
    let unreachable = crate::sessions::is_origin_unreachable(window, &view.session.origin);
    let banner = crate::unreachable::dialog_banner_for_origin(
        window,
        &view.session.origin,
        "rename-dialog",
        kit,
    );
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
    let derive_hint = format_chord(window.platform, ModelChord::primary('g'));

    let mut head_left = row().grow(1.0).shrink().min_w(0.0).gap(8.0).center_y();
    if let Some(glyph) = view.icon.and_then(shaman_icons::glyph) {
        head_left =
            head_left.child(icons::glyph(glyph, 15.0, c.icon_base).key("rename-dialog-icon"));
    }
    head_left = head_left.child(
        text(TITLE)
            .key("rename-dialog-title")
            .font(kit.ty.ui_medium)
            .color(c.text_base)
            .truncate()
            .min_w(0.0),
    );
    if let Some(remote) = view.session.origin.remote_name() {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key("rename-dialog-outlook")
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
        .disabled(view.saving)
        .build(kit)
        .key("rename-dialog-close")
        .size(22.0, 22.0);
    let close_button = if view.saving {
        close_button
    } else {
        close_button
            .help(tooltip_with_chord("Close", &esc_hint))
            .shortcut_hint(esc_hint.clone())
            .on_press(Window::cancel_rename_dialog)
    };

    let header = row()
        .key("rename-dialog-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(head_left)
        .child(close_button);

    let locked = view.saving || view.deriving;
    let field = text_input(&window.dialogs.rename_edit, kit.ty.body)
        .key("rename-dialog-input")
        .label("Session title")
        .placeholder("Session title", c.text_faint)
        .color(if locked { c.text_muted } else { c.text_base })
        .w_full()
        .min_w(0.0)
        .autofocus()
        .on_edit(|window: &mut Window| &mut window.dialogs.rename_edit)
        .on_input_change(|window: &mut Window, _| {
            let locked = window
                .dialogs
                .rename
                .view()
                .is_some_and(|v| v.saving || v.deriving);
            if locked {
                if let Some(held) = window.dialogs.rename.view().map(|v| v.text.to_owned()) {
                    crate::pickers::sync_edit(&mut window.dialogs.rename_edit, &held);
                }
                return;
            }
            let text = window.dialogs.rename_edit.text.clone();
            window.dialogs.rename.set_text(&text);
            if let Some(sanitized) = window.dialogs.rename.view().map(|v| v.text.to_owned())
                && sanitized != window.dialogs.rename_edit.text
            {
                crate::pickers::sync_edit(&mut window.dialogs.rename_edit, &sanitized);
            }
        });

    let over = view.kept_chars > MAX_TITLE_CHARS;
    let field_border = if over || view.error.is_some() {
        c.danger.fg
    } else {
        c.border_base
    };

    let status_left = if let Some(error) = view.error {
        text(error.to_owned())
            .key("rename-dialog-error")
            .role("status")
            .live_region(LiveRegion::Polite)
            .font(kit.ty.small)
            .color(c.danger.fg)
            .wrap()
            .grow(1.0)
            .min_w(0.0)
    } else if view.deriving {
        row()
            .key("rename-dialog-deriving")
            .role("status")
            .live_region(LiveRegion::Polite)
            .gap(6.0)
            .center_y()
            .grow(1.0)
            .min_w(0.0)
            .child(Spinner::new().size(12.0).color(c.text_muted).build(kit))
            .child(
                text("Deriving a title…")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
    } else if view.saving {
        row()
            .key("rename-dialog-saving")
            .role("status")
            .live_region(LiveRegion::Polite)
            .gap(6.0)
            .center_y()
            .grow(1.0)
            .min_w(0.0)
            .child(Spinner::new().size(12.0).color(c.text_muted).build(kit))
            .child(text("Saving…").font(kit.ty.small).color(c.text_muted))
    } else {
        el().grow(1.0).min_w(0.0)
    };

    let count = text(format!("{}/{MAX_TITLE_CHARS}", view.kept_chars))
        .key("rename-dialog-count")
        .font(kit.ty.small)
        .color(if over { c.danger.fg } else { c.text_muted });

    let status_row = row()
        .key("rename-dialog-status-row")
        .w_full()
        .gap(10.0)
        .center_y()
        .child(status_left)
        .child(count);

    let body = col()
        .key("rename-dialog-body")
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(c.bg_base)
                .border(1.0, field_border)
                .child(field),
        )
        .child(status_row);

    let mut footer = row()
        .key("rename-dialog-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);

    if view.offered {
        footer = footer.child(
            Button::new(DERIVE_A_TITLE)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(locked || unreachable)
                .label_with(button_label_with_key(DERIVE_A_TITLE, derive_hint))
                .on_press(Window::derive_rename_title)
                .build(kit)
                .key("rename-dialog-derive")
                .preserve_focus_on_press(true),
        );
    }

    let cancel_label = if view.deriving {
        "Stop deriving"
    } else {
        "Cancel"
    };
    footer = footer
        .child(el().grow(1.0))
        .child(
            Button::new(cancel_label)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(view.saving)
                .label_with(button_label_with_key(cancel_label, esc_hint))
                .on_press(Window::cancel_rename_dialog)
                .build(kit)
                .key("rename-dialog-cancel"),
        )
        .child(
            Button::new("Save")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(locked || unreachable)
                .label_with(button_label_with_key("Save", enter_hint))
                .on_press(Window::save_rename_dialog)
                .build(kit)
                .key("rename-dialog-save"),
        );

    let panel = col()
        .key("rename-dialog")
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
    let panel = if view.saving {
        panel.modal_trap()
    } else {
        panel
            .modal(true, Window::cancel_rename_dialog)
            .modal_click_outside(true)
    };
    let panel = panel.on_key_preview(rename_key);

    layer.push(
        el().key("rename-dialog-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("rename-dialog-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}

/// Keys while the Rename dialog stands open: Return saves, Esc cancels (or stops deriving), and `⌘G` / `Ctrl+G`
/// derives a Title where offered.
fn rename_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.cancel_rename_dialog();
        }
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        if !tx.key_repeat() {
            window.save_rename_dialog();
        }
        return true;
    }
    if matches(window.platform, ev, ModelChord::primary('g')) {
        if !tx.key_repeat() {
            window.derive_rename_title();
        }
        return true;
    }
    false
}

impl Window {
    /// Opens the Rename dialog on the open Session (from the palette, macOS menu bar, band Title, or `/rename`).
    pub(crate) fn open_rename_dialog_for_open_session(&mut self, written: Option<String>) -> bool {
        let Some(session) = self.model.open().reference().cloned() else {
            return false;
        };
        self.open_rename_dialog(session, written);
        true
    }

    /// Opens the Rename dialog for any `session` (the open Session or any Sidebar row), or saves immediately when
    /// `written` (from `/rename <text>`) is non-empty and fits within `MAX_TITLE_CHARS`.
    pub(crate) fn open_rename_dialog(
        &mut self,
        session: SessionReference,
        written: Option<String>,
    ) {
        if self.refuse_origin_if_unreachable(&session.origin) {
            return;
        }
        let written = written.filter(|text| !one_line_title(text).is_empty());
        if let Some(text) = &written {
            let title = one_line_title(text);
            if title.chars().count() <= MAX_TITLE_CHARS {
                self.reply(vec![Ask::Runtime(RuntimeRequest::SetSessionTitle {
                    session,
                    title,
                })]);
                return;
            }
        }
        let (title, icon) = self.session_title_and_icon(&session);
        self.prepare_for_session_dialog();
        let opening_id = self
            .dialogs
            .rename
            .open(session.clone(), &title, icon, written);
        let initial = self
            .dialogs
            .rename
            .view()
            .map(|view| view.text.to_owned())
            .unwrap_or_default();
        self.dialogs.rename_edit = TextEdit::new(initial);
        self.dialogs.rename_edit.focused = true;
        self.reply(vec![Ask::Runtime(RuntimeRequest::AskTitleProposalOffer {
            session,
            opening_id,
        })]);
    }

    /// Asks the Session's Origin to derive a Title proposal (`"Derive a title"` or `⌘G` / `Ctrl+G`).
    pub(crate) fn derive_rename_title(&mut self) {
        let Some(origin) = self
            .dialogs
            .rename
            .session()
            .map(|session| session.origin.clone())
        else {
            return;
        };
        if crate::sessions::is_origin_unreachable(self, &origin) {
            self.model.present_recovery_now(&origin);
            return;
        }
        let Some((session, request_id)) = self.dialogs.rename.derive() else {
            return;
        };
        self.reply(vec![Ask::Runtime(RuntimeRequest::ProposeSessionTitle {
            session,
            request_id,
        })]);
    }

    /// Validates and saves the Rename dialog's Title (`"Save"` or `Return`).
    pub(crate) fn save_rename_dialog(&mut self) {
        let Some(origin) = self
            .dialogs
            .rename
            .session()
            .map(|session| session.origin.clone())
        else {
            return;
        };
        if crate::sessions::is_origin_unreachable(self, &origin) {
            self.model.present_recovery_now(&origin);
            return;
        }
        let Some((session, title)) = self.dialogs.rename.save() else {
            return;
        };
        self.reply(vec![Ask::Runtime(RuntimeRequest::SetSessionTitle {
            session,
            title,
        })]);
    }

    /// Cancels an in-flight Title derivation (restoring the previous field text), or closes the Rename dialog when
    /// not saving and restores keyboard focus.
    pub(crate) fn cancel_rename_dialog(&mut self) {
        let (closed, cancelled) = self.dialogs.rename.cancel();
        if cancelled.is_some() {
            if let Some(restored) = self.dialogs.rename.view().map(|view| view.text.to_owned()) {
                crate::pickers::sync_edit(&mut self.dialogs.rename_edit, &restored);
                self.dialogs.rename_edit.focused = true;
            }
            self.reply(vec![Ask::Runtime(RuntimeRequest::CancelTitleProposal)]);
            return;
        }
        if closed {
            self.dialogs.rename_edit = TextEdit::new("");
            self.restore_focus_after_session_dialog();
        }
    }

    /// Lands the Origin's answer to whether Title derivation is offered for `opening_id`.
    pub(crate) fn land_title_proposal_offer(&mut self, opening_id: u64, offered: bool) {
        self.dialogs.rename.offer_answered(opening_id, offered);
    }

    /// Lands a derived Title proposal or failure into the open Rename dialog.
    pub(crate) fn land_title_proposal(&mut self, request_id: u64, result: Result<String, String>) {
        if self.dialogs.rename.proposal_answered(request_id, result)
            && let Some(text) = self.dialogs.rename.view().map(|view| view.text.to_owned())
        {
            crate::pickers::sync_edit(&mut self.dialogs.rename_edit, &text);
            self.dialogs.rename_edit.focused = true;
        }
    }

    /// Lands a successful Session Title save: closes the Rename dialog waiting on `session` and restores focus.
    pub(crate) fn land_session_title_saved(&mut self, session: &SessionReference) {
        if self.dialogs.rename.saved(session) {
            self.dialogs.rename_edit = TextEdit::new("");
            self.restore_focus_after_session_dialog();
        }
    }

    /// Lands a failed Session Title save: displays the error inside the Rename dialog if it is waiting on `session`,
    /// or on the composer line if the rename came directly from `/rename <text>`.
    pub(crate) fn land_session_title_failed(&mut self, session: &SessionReference, error: String) {
        if !self.dialogs.rename.save_failed(session, error.clone()) {
            self.model.say(error);
        }
    }

    /// Updates the Rename dialog field when `session`'s Title changes on the Server while the reader hasn't edited it.
    pub(crate) fn note_session_title_changed(&mut self, session: &SessionReference, title: &str) {
        if self.dialogs.rename.title_changed(session, title) {
            crate::pickers::sync_edit(&mut self.dialogs.rename_edit, title);
        }
    }
}
