//! The Context Breakdown dialog (spec E17): read once as it opens and not again, showing the total fill, each source
//! with its tokens and its share of the window, up to five items under a source and `"N more"`, then what is reserved
//! and free (or unoccupied); where the Provider cannot say, the TUI's sentence stands beside the Session's Context
//! Fill.

use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::context::{
    ContextBreakdownRefusal, ContextBreakdownView, ContextRow, READING_TEXT, unsupported_sentence,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::ContextBreakdown;

use crate::chords::{bare_chord, button_label_with_key, format_chord, tooltip_with_chord};
use crate::composer::bare;
use crate::run::Ask;
use crate::window::Window;

/// Title of the Context Breakdown dialog.
pub(crate) const TITLE: &str = "Context";

/// Element key of the dialog's scrollable body.
pub(crate) const SCROLL_KEY: &str = "context-dialog-scroll";

/// Maximum width of the Context Breakdown dialog, in points.
const DIALOG_WIDTH: f32 = 520.0;

/// Maximum height of the Context Breakdown dialog, in points.
const DIALOG_MAX_HEIGHT: f32 = 520.0;

/// Width reserved for the right-aligned token count column, in points.
const TOKENS_COL_WIDTH: f32 = 68.0;

/// Width reserved for the right-aligned window-share column, in points.
const SHARE_COL_WIDTH: f32 = 46.0;

/// Draws the Context Breakdown dialog and its scrim into `layer` when open.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if !window.dialogs.context.is_open() {
        return;
    }
    let c = &kit.c;
    let session = window.dialogs.context.session();
    let banner = session.and_then(|session| {
        crate::unreachable::dialog_banner_for_origin(window, &session.origin, "context-dialog", kit)
    });
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

    let mut head_left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(TITLE)
                .key("context-dialog-title")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(remote) = session.and_then(|session| session.origin.remote_name()) {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key("context-dialog-outlook")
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
        .build(kit)
        .key("context-dialog-close")
        .size(22.0, 22.0)
        .help(tooltip_with_chord("Close", &esc_hint))
        .shortcut_hint(esc_hint.clone())
        .on_press(Window::close_context_dialog);

    let header = row()
        .key("context-dialog-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(head_left)
        .child(close_button);

    let mut content = col().w_full().px(16.0).py(14.0).gap(6.0);
    match window.dialogs.context.view() {
        ContextBreakdownView::Reading => {
            content = content.child(
                row()
                    .key("context-dialog-reading")
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(Spinner::new().size(14.0).build(kit))
                    .child(
                        text(READING_TEXT)
                            .font(kit.ty.body)
                            .color(c.text_muted)
                            .wrap(),
                    ),
            );
        }
        ContextBreakdownView::Failed(message) => {
            content = content.child(
                text(message.to_owned())
                    .key("context-dialog-error")
                    .font(kit.ty.body)
                    .color(c.danger.fg)
                    .selectable(true)
                    .wrap(),
            );
        }
        ContextBreakdownView::Unsupported { provider, fill } => {
            if let Some(fill) = fill {
                content = content.child(
                    text(fill)
                        .key("context-dialog-fill")
                        .font(kit.ty.body_medium)
                        .color(c.text_base)
                        .selectable(true)
                        .wrap(),
                );
            }
            content = content.child(
                text(unsupported_sentence(provider))
                    .key("context-dialog-unsupported")
                    .font(kit.ty.body)
                    .color(c.text_muted)
                    .selectable(true)
                    .wrap(),
            );
        }
        ContextBreakdownView::Unavailable { reason, fill } => {
            if let Some(fill) = fill {
                content = content.child(
                    text(fill)
                        .key("context-dialog-fill")
                        .font(kit.ty.body_medium)
                        .color(c.text_base)
                        .selectable(true)
                        .wrap(),
                );
            }
            content = content.child(
                text(reason.to_owned())
                    .key("context-dialog-unavailable")
                    .font(kit.ty.body)
                    .color(c.text_muted)
                    .selectable(true)
                    .wrap(),
            );
        }
        ContextBreakdownView::Rows(rows) => {
            let mut part_index = 0usize;
            let mut item_index = 0usize;
            let mut prev_blank = false;
            for entry in rows {
                match entry {
                    ContextRow::Fill(fill) => {
                        prev_blank = false;
                        content = content.child(
                            text(fill)
                                .key("context-dialog-fill")
                                .font(kit.ty.body_medium)
                                .color(c.text_base)
                                .selectable(true)
                                .wrap(),
                        );
                    }
                    ContextRow::Note(note) => {
                        prev_blank = false;
                        content = content.child(
                            text(note)
                                .key("context-dialog-note")
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .selectable(true)
                                .wrap(),
                        );
                    }
                    ContextRow::Blank => {
                        if !prev_blank {
                            content = content.child(
                                el().w_full()
                                    .h(1.0)
                                    .my(4.0)
                                    .fill(c.border_base)
                                    .a11y_hidden(),
                            );
                            prev_blank = true;
                        }
                    }
                    ContextRow::Part {
                        label,
                        tokens,
                        share,
                    } => {
                        prev_blank = false;
                        let key = format!("context-dialog-part-{part_index}");
                        part_index += 1;
                        let spoken = match &share {
                            Some(share) => format!("{label}, {tokens} tokens, {share}"),
                            None => format!("{label}, {tokens} tokens"),
                        };
                        content = content.child(breakdown_row(
                            key, spoken, label, tokens, share, false, false, kit,
                        ));
                    }
                    ContextRow::Item { label, tokens } => {
                        prev_blank = false;
                        let key = format!("context-dialog-item-{item_index}");
                        item_index += 1;
                        let spoken = format!("{label}, {tokens} tokens");
                        content = content.child(breakdown_row(
                            key, spoken, label, tokens, None, true, true, kit,
                        ));
                    }
                    ContextRow::Capacity {
                        label,
                        tokens,
                        share,
                    } => {
                        prev_blank = false;
                        let key = format!("context-dialog-capacity-{}", label.to_ascii_lowercase());
                        let spoken = format!("{label}, {tokens} tokens, {share}");
                        content = content.child(breakdown_row(
                            key,
                            spoken,
                            label.to_owned(),
                            tokens,
                            Some(share),
                            false,
                            true,
                            kit,
                        ));
                    }
                }
            }
        }
    }

    let body = col()
        .key(SCROLL_KEY)
        .w_full()
        .shrink()
        .min_h(0.0)
        .focusable(true)
        .autofocus()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content);

    let footer = row()
        .key("context-dialog-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(
            Button::new("Close")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .label_with(button_label_with_key("Close", esc_hint))
                .on_press(Window::close_context_dialog)
                .build(kit)
                .key("context-dialog-close-button"),
        );

    let panel = col()
        .key("context-dialog")
        .role("dialog")
        .label(TITLE)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .max_h(DIALOG_MAX_HEIGHT)
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .fill(c.layer_01)
        .child(header)
        .children(banner)
        .child(body)
        .child(footer);
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal(true, Window::close_context_dialog)
        .modal_click_outside(true)
        .on_key_preview(dialog_key);

    layer.push(
        el().key("context-dialog-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("context-dialog-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}

#[allow(clippy::too_many_arguments)]
fn breakdown_row(
    key: String,
    spoken: String,
    label: String,
    tokens: String,
    share: Option<String>,
    indented: bool,
    subdued: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let label_color = if subdued { c.text_muted } else { c.text_base };
    let label_font = if subdued {
        kit.ty.small
    } else {
        kit.ty.ui_medium
    };
    let tokens_color = if subdued { c.text_muted } else { c.text_base };
    let share_cell = match share {
        Some(share) => row().w(SHARE_COL_WIDTH).justify_end().child(
            text(share)
                .key(format!("{key}-share"))
                .font(kit.ty.mono)
                .color(c.text_muted)
                .nowrap(),
        ),
        None => el().w(SHARE_COL_WIDTH).a11y_hidden(),
    };
    row()
        .key(key.clone())
        .role("group")
        .label(spoken)
        .w_full()
        .pl(if indented { 16.0 } else { 0.0 })
        .gap(8.0)
        .center_y()
        .child(
            text(label)
                .key(format!("{key}-label"))
                .font(label_font)
                .color(label_color)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            row().w(TOKENS_COL_WIDTH).justify_end().child(
                text(tokens)
                    .key(format!("{key}-tokens"))
                    .font(kit.ty.mono)
                    .color(tokens_color)
                    .nowrap(),
            ),
        )
        .child(share_cell)
}

/// Keys while the Context Breakdown dialog stands: Esc closes, PageUp/PageDown page its scrollable body.
fn dialog_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.close_context_dialog();
        }
        return true;
    }
    if bare(ev.mods) {
        match ev.key {
            Key::PageUp => {
                tx.scroll_page(SCROLL_KEY, -1);
                return true;
            }
            Key::PageDown => {
                tx.scroll_page(SCROLL_KEY, 1);
                return true;
            }
            _ => {}
        }
    }
    false
}

impl Window {
    /// Opens the Context Breakdown dialog on the open Session and asks its Provider once for what fills its context.
    pub(crate) fn open_context_dialog(&mut self) -> bool {
        let Some(session) = self.model.open().reference().cloned() else {
            return false;
        };
        self.model.clear_composer_line();
        self.prepare_for_session_dialog();
        let snapshot = self.model.open().snapshot();
        let fill = snapshot.and_then(|snapshot| snapshot.session.context_fill);
        let provider = self.model.open_session_provider_name();
        let request_id = uuid::Uuid::new_v4();
        self.dialogs
            .context
            .open(Some(session.clone()), request_id, fill, provider);
        self.reply(vec![Ask::Runtime(RuntimeRequest::ReadContextBreakdown {
            session,
            request_id,
        })]);
        true
    }

    /// Takes the Server's answer to the open Context Breakdown dialog request,
    /// ignoring stale or duplicate responses.
    pub(crate) fn land_context_breakdown(
        &mut self,
        request_id: uuid::Uuid,
        result: Result<ContextBreakdown, ContextBreakdownRefusal>,
    ) {
        let _ = self.dialogs.context.receive(request_id, result);
    }

    /// Closes the Context Breakdown dialog and returns keyboard focus to the main view's foot.
    pub(crate) fn close_context_dialog(&mut self) {
        if !self.dialogs.context.is_open() {
            return;
        }
        self.dialogs.context.close();
        self.restore_focus_after_session_dialog();
    }
}
