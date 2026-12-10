//! Full-window image viewer over Rune's [`Preview`] (spec E9 & E10):
//! pinch or ⌘/Ctrl + wheel zooms, drag pans, ← and → step through every
//! readable picture of the open Session in Transcript order, Esc fits a zoomed
//! picture first and then shuts, and a pill over the picture names it and its
//! place among the others.

use rune::{El, Icon, Key, KeyEvent, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, ImageZoom, Kit, Preview, Spinner};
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
static ZOOM_OUT_ICON: Icon = Icon {
    name: "shaman-zoom-out",
    view: 16.0,
    body: r#"<path d="M3.5 8H12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// Plus glyph for the viewer's zoom-in control.
static ZOOM_IN_ICON: Icon = Icon {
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
            not_drawn(&item.name, retry, kit)
        }
        PictureState::Loading => loading(&item.name, kit),
    };

    FullWindow {
        scrim: VIEWER_SCRIM_KEY,
        image: image_el.key(VIEWER_IMAGE_KEY),
        natural: [item.dimensions[0] as f32, item.dimensions[1] as f32],
        zoom: |window| &mut window.pictures.viewer_zoom,
        says: viewer_pill(&item.name, index, gallery.len()),
        on_key: step_key,
        dismissed: Window::close_viewer,
    }
    .push(
        &window.pictures.viewer_zoom,
        window,
        kit,
        reduced_motion,
        layer,
    );
}

/// The size an image's place takes where there is none to draw, in points.
pub(crate) const NOTHING_DRAWN: [u32; 2] = [320, 200];

/// What stands in the place of an image called `name` while it is on its way.
pub(crate) fn loading(name: &str, kit: &Kit) -> El {
    col()
        .center()
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("image")
        .label(name.to_owned())
        .busy(true)
        .child(Spinner::new().size(20.0).color(kit.c.icon_muted).build(kit))
}

/// What stands in the place of an image called `name` that could not be drawn, over what the reader may do about it.
pub(crate) fn not_drawn(name: &str, act: El, kit: &Kit) -> El {
    col()
        .center()
        .gap(8.0)
        .padding(16.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("image")
        .label(name.to_owned())
        .child(
            text("Could not load picture")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(act)
}

/// An image standing over the whole window on Rune's [`Preview`], zoomed and panned, with a pill saying what it is. The
/// Transcript's pictures and a Forge's images ([`crate::forge_media`]) each stand in one; never both at once.
pub(crate) struct FullWindow {
    /// The element key of its backdrop.
    pub(crate) scrim: &'static str,
    pub(crate) image: El,
    /// The image's size at which it is neither zoomed in nor out.
    pub(crate) natural: [f32; 2],
    pub(crate) zoom: fn(&mut Window) -> &mut ImageZoom,
    pub(crate) says: String,
    /// The keys it takes before Rune's own, beyond quitting and closing on a Mac.
    pub(crate) on_key: fn(&mut Window, &KeyEvent, &mut Tx) -> bool,
    pub(crate) dismissed: fn(&mut Window, &mut Tx),
}

impl FullWindow {
    /// Pushes it into `layer`, zoomed as `zoom`, which `self.zoom` reaches, now stands.
    pub(crate) fn push(
        self,
        zoom: &ImageZoom,
        window: &Window,
        kit: &Kit,
        reduced_motion: bool,
        layer: &mut Vec<El>,
    ) {
        let on_key = self.on_key;
        let preview = Preview::new(self.zoom, self.natural, self.image)
            .icons(&ZOOM_OUT_ICON, &ZOOM_IN_ICON)
            .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                if is_mac_quit_or_close(window.platform, ev) {
                    if !tx.key_repeat() {
                        window.quit(tx);
                    }
                    return true;
                }
                on_key(window, ev, tx)
            });
        // Called via UFCS so `tests/source.rs` distinguishes `Preview::on_close`
        // from `App::on_close`, which remains forbidden everywhere.
        let preview = Preview::on_close(preview, self.dismissed);
        layer.push(
            el().key(self.scrim)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(kit.c.scrim),
        );
        layer.push(
            preview
                .build(zoom, kit, window.viewport, reduced_motion)
                .child(pill(self.says, kit)),
        );
    }
}

/// The pill over an image in a full-window viewer, saying `words` of it.
fn pill(words: String, kit: &Kit) -> El {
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

/// ← and → step across the open Session's readable pictures, leaving ⌘+, ⌘−,
/// ⌘0, 0, and Escape to Rune's [`Preview`].
fn step_key(window: &mut Window, ev: &KeyEvent, _: &mut Tx) -> bool {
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
