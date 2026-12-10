//! Full-window image viewer over Rune's [`Preview`] (spec E9 & E10):
//! pinch or ⌘/Ctrl + wheel zooms, drag pans, ← and → step through every
//! readable picture of the open Session in Transcript order, Esc fits a zoomed
//! picture first and then shuts, and a pill over the picture names it and its
//! place among the others.

use rune::{El, Icon, Key, KeyEvent, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Preview, Spinner};
use shaman_client_model::pictures::{PictureSource, viewer_pill};
use shaman_protocol::SessionReference;

use super::{
    PictureState, VIEWER_IMAGE_KEY, VIEWER_PILL_KEY, VIEWER_PILL_TEXT_KEY, VIEWER_RETRY_KEY,
    VIEWER_SCRIM_KEY,
};
use crate::chords::is_mac_quit_or_close;
use crate::composer::bare;
use crate::window::Window;

/// Minus glyph for the viewer's zoom-out control.
pub(crate) static ZOOM_OUT_ICON: Icon = Icon {
    name: "shaman-zoom-out",
    view: 16.0,
    body: r#"<path d="M3.5 8H12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// Plus glyph for the viewer's zoom-in control.
pub(crate) static ZOOM_IN_ICON: Icon = Icon {
    name: "shaman-zoom-in",
    view: 16.0,
    body: r#"<path d="M8 3.5V12.5M3.5 8H12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// Which Session and picture the full-window viewer currently stands on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PictureViewer {
    pub(crate) session: SessionReference,
    pub(crate) current: PictureSource,
}

/// Pushes the full-window image viewer scrim and [`Preview`] into `layer` when
/// open.
pub(crate) fn view(window: &Window, kit: &Kit, reduced_motion: bool, layer: &mut Vec<El>) {
    let Some(viewer) = window.pictures.viewer.as_ref() else {
        return;
    };
    if window.model.open().reference() != Some(&viewer.session) {
        return;
    }
    let gallery = window.session_gallery();
    let Some(index) = gallery
        .iter()
        .position(|item| item.source == viewer.current)
    else {
        return;
    };
    let item = &gallery[index];
    let origin = viewer.session.origin.clone();

    let image_el = match window.pictures.state_of(&item.attachment_id) {
        PictureState::Ready(image) => el()
            .key(VIEWER_IMAGE_KEY)
            .role("image")
            .label(item.name.clone())
            .pixels(image.pixels()),
        PictureState::Failed => {
            let retry_id = item.attachment_id.clone();
            let retry_origin = origin;
            let retry = Button::new(crate::transcript::TRY_AGAIN)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(move |window: &mut Window| {
                    window.retry_picture(retry_origin.clone(), retry_id.clone());
                })
                .build(kit)
                .key(VIEWER_RETRY_KEY);
            col()
                .key(VIEWER_IMAGE_KEY)
                .center()
                .gap(8.0)
                .padding(16.0)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .role("image")
                .label(item.name.clone())
                .child(
                    text("Could not load picture")
                        .font(kit.ty.small)
                        .color(kit.c.text_muted),
                )
                .child(retry)
        }
        PictureState::Loading => col()
            .key(VIEWER_IMAGE_KEY)
            .center()
            .fill(kit.c.layer_01)
            .border(1.0, kit.c.border_base)
            .role("image")
            .label(item.name.clone())
            .child(Spinner::new().size(20.0).color(kit.c.icon_muted).build(kit)),
    };

    let natural = [item.dimensions[0] as f32, item.dimensions[1] as f32];
    let preview = Preview::new(
        |window: &mut Window| &mut window.pictures.viewer_zoom,
        natural,
        image_el,
    )
    .icons(&ZOOM_OUT_ICON, &ZOOM_IN_ICON)
    .on_key(handle_key);
    // Called via UFCS so `tests/source.rs` distinguishes `Preview::on_close`
    // from `App::on_close`, which remains forbidden everywhere.
    let preview = Preview::on_close(preview, Window::close_viewer);
    let built = preview.build(
        &window.pictures.viewer_zoom,
        kit,
        window.viewport,
        reduced_motion,
    );

    let pill_label = viewer_pill(&item.name, index, gallery.len());
    layer.push(
        el().key(VIEWER_SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(kit.c.scrim),
    );
    layer.push(built.child(pill(pill_label, kit)));
}

/// The pill over an image in a full-window viewer, saying `words` of it.
pub(crate) fn pill(words: String, kit: &Kit) -> El {
    let pill = row()
        .key(VIEWER_PILL_KEY)
        .px(12.0)
        .py(5.0)
        .center_y()
        .radius(999.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("status")
        .label(words.clone())
        .child(
            text(words)
                .key(VIEWER_PILL_TEXT_KEY)
                .font(kit.ty.small_medium)
                .color(kit.c.text_base),
        );
    row()
        .pin(Some(0.0), Some(12.0), Some(0.0), None)
        .justify_center()
        .child(pill)
}

/// Key hook running inside [`Preview`] before its own zoom/Escape keys: handles
/// macOS quit/close and ← / → stepping across the open Session's readable
/// pictures, leaving ⌘+, ⌘−, ⌘0, 0, and Escape to Rune's [`Preview`].
fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if is_mac_quit_or_close(window.platform, ev) {
        if !tx.key_repeat() {
            window.quit(tx);
        }
        return true;
    }
    if bare(ev.mods) {
        match ev.key {
            Key::Left => {
                window.step_viewer(-1);
                return true;
            }
            Key::Right => {
                window.step_viewer(1);
                return true;
            }
            _ => {}
        }
    }
    false
}
