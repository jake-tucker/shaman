//! The images an issue or a pull request shows (ADR-0109): fetched through the Server that reaches their Forge Host
//! (`GET /v1/forge/media`, [`RuntimeRequest::FetchForgeMedia`]), never by the app itself, and held in memory alone up
//! to 64 MiB of their own ([`HeldImages`]), least recently shown dropped first, apart from a Transcript's pictures.
//!
//! A surface showing a body's images asks for those in and near view with [`Window::show_forge_media`], each time it
//! shows them, as the Transcript does its own, and draws each with [`image`]. One that is here opens in a lightbox over
//! the window when pressed; one that is not says it is on its way. Whatever its Server passes nothing on of — no PNG,
//! JPEG, GIF or WebP, one past 10 MiB, one the Forge would not give — or that Rune cannot draw stands as a link by its
//! name, which opens it in the browser, where the reader's own sign-in may reach it.

use rune::{Cursor, El, ImageCache, KeyEvent, Tx, el, row, text};
use rune_kit::{ImageZoom, Kit, Link, LinkUnderline, Preview, Spinner};
use shaman_client_model::forge_media::{ForgeMedia, ForgeMediaBytes, ForgeMediaRequest};
use shaman_client_model::pictures::DEFAULT_PICTURE_CACHE_BYTES;
use shaman_client_runtime::RuntimeRequest;

use crate::chords::is_mac_quit_or_close;
use crate::pictures::viewer::{ZOOM_IN_ICON, ZOOM_OUT_ICON, pill};
use crate::pictures::{HeldImages, PictureState};
use crate::run::Ask;
use crate::window::Window;

/// The most an image's height takes of the body it stands in, in points: past it the image is drawn smaller, whole, and
/// the lightbox shows it at its size.
const INLINE_MAX_HEIGHT: f32 = 420.0;

/// Element keys of the lightbox: its backdrop and its image.
pub(crate) const LIGHTBOX_SCRIM_KEY: &str = "forge-media-scrim";
pub(crate) const LIGHTBOX_IMAGE_KEY: &str = "forge-media-image";

/// The image the lightbox stands on, and what it returns to.
struct Lightbox {
    media: ForgeMedia,
    name: String,
    /// What held the keys as it opened, where anything did.
    returns_to: Option<String>,
}

/// What the window holds of a Forge's images.
pub(crate) struct ForgeMediaStore {
    held: HeldImages<ForgeMedia, ForgeMediaRequest>,
    lightbox: Option<Lightbox>,
    zoom: ImageZoom,
}

impl Default for ForgeMediaStore {
    fn default() -> Self {
        Self {
            held: HeldImages::with_budget(DEFAULT_PICTURE_CACHE_BYTES, ForgeMediaRequest::numbered),
            lightbox: None,
            zoom: ImageZoom::new(),
        }
    }
}

impl ForgeMediaStore {
    /// Decodes on the window's own cache, which wakes it as it finishes.
    pub(crate) fn attach_image_cache(&mut self, cache: ImageCache) {
        self.held.attach_cache(cache);
    }

    /// Every fetch in flight, which the runtime is told to keep.
    pub(crate) fn awaited(&self) -> std::collections::HashSet<ForgeMediaRequest> {
        self.held.awaited()
    }

    pub(crate) fn lightbox_open(&self) -> bool {
        self.lightbox.is_some()
    }

    /// Lands what `request` came to. The image in the lightbox counts as shown as others arrive, so it is never the one
    /// dropped for them.
    pub(crate) fn land(&mut self, request: ForgeMediaRequest, bytes: Option<ForgeMediaBytes>) {
        if let Some(lightbox) = &self.lightbox {
            self.held.show(&lightbox.media);
        }
        self.held
            .land(request, bytes.map(|ForgeMediaBytes(bytes)| bytes));
    }

    /// Lets go of what the run that ended was asked, and of the lightbox with the surface under it.
    pub(crate) fn end_run(&mut self) {
        self.held.clear_fetches();
        self.close_lightbox_quietly();
    }

    /// Shuts the lightbox where one is open, leaving the keys to whoever shut it.
    pub(crate) fn close_lightbox_quietly(&mut self) {
        if self.lightbox.take().is_some() {
            self.zoom.reset();
        }
    }

    #[cfg(test)]
    pub(crate) fn held(&mut self) -> &mut HeldImages<ForgeMedia, ForgeMediaRequest> {
        &mut self.held
    }
}

impl Window {
    /// Marks each of `shown` as shown now, and asks its Server for those not held.
    pub(crate) fn show_forge_media(&mut self, shown: impl IntoIterator<Item = ForgeMedia>) {
        if self.replier.is_none() {
            return;
        }
        let asks: Vec<Ask> = shown
            .into_iter()
            .filter_map(|media| {
                let request = self.forge_media.held.want(&media)?;
                Some(Ask::Runtime(RuntimeRequest::FetchForgeMedia {
                    request,
                    media,
                }))
            })
            .collect();
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Opens the lightbox on `media`, called `name`.
    pub(crate) fn open_forge_media(&mut self, media: ForgeMedia, name: String, tx: &mut Tx) {
        if !matches!(
            self.forge_media.held.state_of(&media),
            PictureState::Ready(_)
        ) {
            return;
        }
        self.forge_media.held.show(&media);
        self.forge_media.zoom.reset();
        self.forge_media.lightbox = Some(Lightbox {
            media,
            name,
            returns_to: tx.focused().map(str::to_owned),
        });
        tx.focus_when_shown(rune_kit::image_zoom::KEY, false);
    }

    /// Shuts the lightbox, giving the keys back to what held them.
    pub(crate) fn close_forge_media(&mut self, tx: &mut Tx) {
        let Some(lightbox) = self.forge_media.lightbox.take() else {
            return;
        };
        self.forge_media.zoom.reset();
        if let Some(key) = lightbox.returns_to {
            tx.focus_when_shown(key, false);
        } else if !self.overlay_open() {
            self.focus_main_foot(tx);
        }
    }

    /// What moves of its own accord at the start of a frame: the lightbox's zoom, and images that finished decoding.
    pub(crate) fn poll_forge_media(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if self.forge_media.lightbox.is_some() && self.forge_media.zoom.gliding() {
            changed |= self.forge_media.zoom.poll(clock, tx);
        }
        changed | self.forge_media.held.poll_decoded()
    }
}

/// `natural` drawn whole within `max_width` points and the most an image takes of a body's height, never larger than
/// it is.
fn fitted([width, height]: [u32; 2], max_width: f32) -> [f32; 2] {
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = (max_width / width).min(INLINE_MAX_HEIGHT / height).min(1.0);
    [width * scale, height * scale]
}

/// `media` as a body shows it, keyed `key`: the image, pressed to open it in the lightbox; its name beside a spinner
/// while it is on its way; or its name as a link where there is no image to draw. `alt` is what its author called it.
pub(crate) fn image(
    window: &Window,
    media: &ForgeMedia,
    alt: &str,
    key: String,
    max_width: f32,
    kit: &Kit,
) -> El {
    let name = media.name(alt);
    match window.forge_media.held.state_of(media) {
        PictureState::Ready(image) => {
            let [width, height] = fitted(image.size().unwrap_or([1, 1]), max_width);
            let opened = media.clone();
            let called = name.clone();
            el().key(key)
                .role("image")
                .label(name)
                .size(width, height)
                .radius(kit.radius.md)
                .pixels(image.pixels())
                .cursor(Cursor::ZoomIn)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.open_forge_media(opened.clone(), called.clone(), tx);
                })
        }
        PictureState::Loading => row()
            .key(key)
            .role("image")
            .label(name.clone())
            .busy(true)
            .gap(6.0)
            .center_y()
            .min_w(0.0)
            .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
            .child(
                text(name)
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .truncate()
                    .min_w(0.0),
            ),
        PictureState::Failed => match media.link() {
            Some(url) => {
                let url = url.to_owned();
                Link::new(format!("{name} ↗"))
                    .underline(LinkUnderline::Always)
                    .truncate()
                    .on_press(move |window: &mut Window, tx: &mut Tx| {
                        window.services.links.open(tx, &url);
                    })
                    .build(kit)
                    .key(key)
            }
            // An address no browser opens is said rather than offered.
            None => text(name)
                .key(key)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate()
                .min_w(0.0),
        },
    }
}

/// Pushes the lightbox into `layer`, where one is open on an image still held.
pub(crate) fn view(window: &Window, kit: &Kit, reduced_motion: bool, layer: &mut Vec<El>) {
    let store = &window.forge_media;
    let Some(lightbox) = &store.lightbox else {
        return;
    };
    let PictureState::Ready(image) = store.held.state_of(&lightbox.media) else {
        return;
    };
    let [width, height] = image.size().unwrap_or([1, 1]);
    let drawn = el()
        .key(LIGHTBOX_IMAGE_KEY)
        .role("image")
        .label(lightbox.name.clone())
        .pixels(image.pixels());
    let preview = Preview::new(
        |window: &mut Window| &mut window.forge_media.zoom,
        [width as f32, height as f32],
        drawn,
    )
    .icons(&ZOOM_OUT_ICON, &ZOOM_IN_ICON)
    .on_key(handle_key);
    // As `pictures::viewer` says: told from `App::on_close`, which `tests/source.rs` forbids.
    let preview = Preview::on_close(preview, Window::close_forge_media);
    layer.push(
        el().key(LIGHTBOX_SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(kit.c.scrim),
    );
    layer.push(
        preview
            .build(&store.zoom, kit, window.viewport, reduced_motion)
            .child(pill(lightbox.name.clone(), kit)),
    );
}

/// Quitting and closing stay the window's on a Mac while the lightbox holds the keys; the rest are Rune's.
fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_mac_quit_or_close(window.platform, ev) {
        return false;
    }
    if !tx.key_repeat() {
        window.quit(tx);
    }
    true
}

#[cfg(test)]
mod tests;
