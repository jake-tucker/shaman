//! The images an issue or a pull request shows (ADR-0109): fetched through the Server that reaches their Forge Host
//! (`GET /v1/forge/media`, [`RuntimeRequest::FetchForgeMedia`]), never by the app itself, and held in memory alone up
//! to 64 MiB of their own ([`HeldImages`]), least recently shown dropped first, apart from a Transcript's pictures.
//!
//! Whoever writes an issue chooses its images, so what one costs decoded is bounded too: one past [`MOST_PIXELS`], by
//! its header, is never decoded; a body draws still previews, which take at most [`PREVIEWS_BUDGET`] between them beside
//! those in view; and the lightbox alone decodes one whole, plays it where it moves, and lets go of it as it shuts.
//!
//! A surface showing a body's images says which are in and near view with [`Window::show_forge_media`], all of them each
//! time that changes and none as it goes, and draws each with [`image`]. One that is here opens in a lightbox over
//! the window when pressed; one that is not says it is on its way. Whatever its Server passes nothing on of — no PNG,
//! JPEG, GIF or WebP, one past 10 MiB, one the Forge would not give — or that is not drawn stands as a link by its name,
//! which opens it in the browser, where the reader's own sign-in may reach it. One that may yet be fetched, a rate limit
//! having passed or a Server come back, is asked for again while it is in view, or as it next is
//! ([`ForgeMediaFailure::retry`]).

use std::time::Duration;

use rune::{Cursor, El, Image, ImageCache, ImageLimits, KeyEvent, Tx, el, row, text};
use rune_kit::{ImageZoom, Kit, Link, LinkUnderline, Spinner};
use shaman_client_model::forge_media::{
    ForgeMedia, ForgeMediaBytes, ForgeMediaFailure, ForgeMediaRequest,
};
use shaman_client_model::pictures::DEFAULT_PICTURE_CACHE_BYTES;
use shaman_client_runtime::RuntimeRequest;

use crate::pictures::viewer::{self, FullWindow};
use crate::pictures::{Decoding, HeldImages, PictureState};
use crate::run::Ask;
use crate::window::Window;

/// The most an image's height takes of the body it stands in, in points: past it the image is drawn smaller, whole, and
/// the lightbox shows it at its size.
const INLINE_MAX_HEIGHT: f32 = 420.0;

/// The most pixels an image may measure to be drawn at all: somewhat past a 6K display's whole picture. Decoded whole,
/// with the smaller copies of itself it is drawn from, one takes some 128 MB while the lightbox shows it.
const MOST_PIXELS: u64 = 24_000_000;

/// The most a frame may measure for the lightbox to play an animation, in pixels: somewhat past a 1440p display's. Three
/// frames are held at once as one plays, some 64 MB of the largest; a larger one stands still on its first.
const MOST_MOVING_PIXELS: u64 = 4_000_000;

/// The most a preview's longer side measures, in pixels: twice over what a body draws it at. The largest, a square, takes
/// some 9 MB decoded.
const PREVIEW_SIDE: f32 = 1_280.0;

/// The most bytes the previews decoded take between them, beside those in view: some fifteen of the largest there are.
const PREVIEWS_BUDGET: usize = 128 * 1024 * 1024;

/// Past this, an animation in the lightbox is decoded as it plays rather than held whole.
const STREAM_ANIMATIONS_OVER: u64 = 8 * 1024 * 1024;

/// What an image may measure, read from its header before any of it is decoded.
const LIMITS: ImageLimits = ImageLimits::new().with_max_pixels(MOST_PIXELS);

/// How the lightbox decodes `bytes`: whole, and playing where they are of an animation small enough to.
fn whole_limits(bytes: &[u8]) -> ImageLimits {
    if frame_pixels(bytes).is_some_and(|pixels| pixels <= MOST_MOVING_PIXELS) {
        LIMITS.with_stream_animations_over(STREAM_ANIMATIONS_OVER)
    } else {
        LIMITS.with_first_frame_only(true)
    }
}

/// How many pixels a frame measures by the header of `bytes`, where they are of a format that may move: GIF, PNG or an
/// extended WebP.
fn frame_pixels(bytes: &[u8]) -> Option<u64> {
    let at = |from: usize, len: usize| bytes.get(from..from + len);
    let little = |bytes: &[u8]| {
        bytes
            .iter()
            .rev()
            .fold(0, |value, byte| value << 8 | u64::from(*byte))
    };
    let big = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte))
    };
    if bytes.starts_with(b"GIF8") {
        Some(little(at(6, 2)?) * little(at(8, 2)?))
    } else if bytes.starts_with(b"\x89PNG") {
        Some(big(at(16, 4)?) * big(at(20, 4)?))
    } else if bytes.starts_with(b"RIFF") && at(12, 4)? == b"VP8X" {
        Some((little(at(24, 3)?) + 1) * (little(at(27, 3)?) + 1))
    } else {
        None
    }
}

/// Element keys of the lightbox: its backdrop and its image.
pub(crate) const LIGHTBOX_SCRIM_KEY: &str = "forge-media-scrim";
pub(crate) const LIGHTBOX_IMAGE_KEY: &str = "forge-media-image";

/// The image the lightbox stands on, and what it returns to. It holds the image whole for itself, so nothing the store
/// drops meanwhile takes it from under the reader.
struct Lightbox {
    media: ForgeMedia,
    name: String,
    whole: Image,
    /// Whether the window was drawn since `whole` finished decoding.
    reported: bool,
    /// What held the keys as it opened, where anything did.
    returns_to: Option<String>,
}

/// What the window holds of a Forge's images.
pub(crate) struct ForgeMediaStore {
    held: HeldImages<ForgeMedia, ForgeMediaRequest>,
    lightbox: Option<Lightbox>,
    zoom: ImageZoom,
    /// The images, with what each was called, that a test has the window show over its panes, until a surface of its
    /// own shows any.
    #[cfg(test)]
    pub(crate) posed: Vec<(ForgeMedia, &'static str)>,
}

impl Default for ForgeMediaStore {
    fn default() -> Self {
        Self {
            held: HeldImages::new(
                DEFAULT_PICTURE_CACHE_BYTES,
                Decoding::Previews {
                    side: PREVIEW_SIDE,
                    limits: LIMITS.with_first_frame_only(true),
                    budget: PREVIEWS_BUDGET,
                },
                ForgeMediaRequest::numbered,
            ),
            lightbox: None,
            zoom: ImageZoom::new(),
            #[cfg(test)]
            posed: Vec::new(),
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

    /// Lets go of what the run that ended was asked, and of the lightbox with the surface under it.
    pub(crate) fn end_run(&mut self) {
        self.held.end_run();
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

    /// Holds `bytes` as what `media`'s Server answered, with no run behind it.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose(
        &mut self,
        media: ForgeMedia,
        bytes: Vec<u8>,
        now: shaman_protocol::SessionTimestamp,
    ) {
        for (request, _) in self.held.show_only([media], now) {
            self.held.land(request, Ok(bytes.clone().into()));
        }
    }

    /// Stands `whole` in the open lightbox, as one still decoding, or that came to nothing, would stand.
    #[cfg(test)]
    pub(crate) fn pose_whole(&mut self, whole: Image) {
        let lightbox = self.lightbox.as_mut().expect("the lightbox is open");
        lightbox.reported = whole.is_ready();
        lightbox.whole = whole;
    }
}

impl Window {
    /// Takes `shown` as every image now in or near view, none once the surface showing them goes, and asks its Server
    /// for each not held, those among them that could not be fetched before and now may be.
    pub(crate) fn show_forge_media(&mut self, shown: impl IntoIterator<Item = ForgeMedia>) {
        // With no run to ask, what is in view is asked for as one begins.
        let now = self.session_clock.now();
        if self.replier.is_none() {
            self.forge_media.held.say_in_view(shown);
            return;
        }
        let wanted = self.forge_media.held.show_only(shown, now);
        self.fetch_forge_media(wanted);
    }

    fn fetch_forge_media(&mut self, wanted: Vec<(ForgeMediaRequest, ForgeMedia)>) {
        if wanted.is_empty() {
            return;
        }
        self.reply(
            wanted
                .into_iter()
                .map(|(request, media)| {
                    Ask::Runtime(RuntimeRequest::FetchForgeMedia { request, media })
                })
                .collect(),
        );
    }

    /// Lands what `request` came to.
    pub(crate) fn land_forge_media(
        &mut self,
        request: ForgeMediaRequest,
        result: Result<ForgeMediaBytes, ForgeMediaFailure>,
    ) {
        let now = self.session_clock.now();
        let held = &mut self.forge_media.held;
        let before = held
            .awaits(request)
            .map_or(0, |media| held.times_failed(media));
        held.land(
            request,
            result
                .map(|ForgeMediaBytes(bytes)| bytes)
                .map_err(|failure| failure.retry(now, before)),
        );
    }

    /// Opens the lightbox on `media`, called `name`, where there is something of it to show: whole, or as its preview
    /// where its bytes were dropped from under it.
    pub(crate) fn open_forge_media(&mut self, media: ForgeMedia, name: String, tx: &mut Tx) {
        let held = &self.forge_media.held;
        let whole = match (held.bytes_of(&media), held.state_of(&media)) {
            (Some(bytes), _) => {
                let limits = whole_limits(&bytes);
                held.cache().load_with_limits(bytes, limits)
            }
            (None, PictureState::Ready(preview)) => preview.clone(),
            (None, PictureState::Failed | PictureState::Loading) => return,
        };
        self.forge_media.zoom.reset();
        self.forge_media.lightbox = Some(Lightbox {
            media,
            name,
            reported: whole.is_ready(),
            whole,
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

    /// What moves of its own accord at the start of a frame: the lightbox's zoom, images that finished decoding, and
    /// those in view that may by now be asked for again, the window woken as the next of them may.
    pub(crate) fn poll_forge_media(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let store = &mut self.forge_media;
        let mut changed = false;
        if let Some(lightbox) = &mut store.lightbox {
            if store.zoom.gliding() {
                changed |= store.zoom.poll(clock, tx);
            }
            if !lightbox.reported && lightbox.whole.is_ready() {
                lightbox.reported = true;
                changed = true;
            }
        }
        changed |= store.held.poll_decoded();
        if self.replier.is_some() {
            let now = self.session_clock.now();
            let wanted = self.forge_media.held.show_again(now);
            self.fetch_forge_media(wanted);
            if let Some(at) = self.forge_media.held.next_retry(now) {
                tx.wake_after(Duration::from_millis(at.0 - now.0));
            }
        }
        changed
    }
}

/// How `media` is drawn as it now stands, for a drawing kept against it: on its way, in its place, or as a link.
pub(crate) fn standing(window: &Window, media: &ForgeMedia) -> (u8, Option<[u32; 2]>) {
    match window.forge_media.held.state_of(media) {
        PictureState::Loading => (0, None),
        PictureState::Ready(image) => (1, image.size()),
        PictureState::Failed => (2, None),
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
        PictureState::Failed => link(media, &name, kit).key(key),
    }
}

/// `name` as a link opening `media` in the browser, or said alone where no browser opens its address.
fn link(media: &ForgeMedia, name: &str, kit: &Kit) -> El {
    let Some(url) = media.link().map(str::to_owned) else {
        return text(name.to_owned())
            .font(kit.ty.small)
            .color(kit.c.text_muted)
            .truncate()
            .min_w(0.0);
    };
    Link::new(format!("{name} ↗"))
        .underline(LinkUnderline::Always)
        .truncate()
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.services.links.open(tx, &url);
        })
        .build(kit)
}

/// Pushes the lightbox into `layer` where one is open: on its image, on a spinner while that is decoded whole, or, where
/// it could not be, on what opens it in the browser.
pub(crate) fn view(window: &Window, kit: &Kit, reduced_motion: bool, layer: &mut Vec<El>) {
    let store = &window.forge_media;
    let Some(lightbox) = &store.lightbox else {
        return;
    };
    let whole = &lightbox.whole;
    let drawn = match whole.size() {
        Some(_) => el()
            .role("image")
            .label(lightbox.name.clone())
            .pixels(whole.pixels()),
        None if whole.is_ready() => viewer::not_drawn(
            &lightbox.name,
            link(&lightbox.media, &lightbox.name, kit),
            kit,
        ),
        None => viewer::loading(&lightbox.name, kit),
    };
    let [width, height] = whole.size().unwrap_or(viewer::NOTHING_DRAWN);
    FullWindow {
        scrim: LIGHTBOX_SCRIM_KEY,
        image: drawn.key(LIGHTBOX_IMAGE_KEY),
        natural: [width as f32, height as f32],
        zoom: |window| &mut window.forge_media.zoom,
        says: lightbox.name.clone(),
        on_key: |_: &mut Window, _: &KeyEvent, _: &mut Tx| false,
        dismissed: Window::close_forge_media,
    }
    .push(&store.zoom, window, kit, reduced_motion, layer);
}

/// The images a test has the window show ([`ForgeMediaStore::posed`]), over the panes and under everything that stands
/// over them, as a surface's body would show them.
#[cfg(test)]
pub(crate) fn posed(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if window.forge_media.posed.is_empty() {
        return;
    }
    let mut body = rune::col()
        .key("forge-media-posed")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .items_start();
    for (index, (media, alt)) in window.forge_media.posed.iter().enumerate() {
        body = body.child(image(
            window,
            media,
            alt,
            format!("body-{index}"),
            600.0,
            kit,
        ));
    }
    layer.push(body);
}

#[cfg(test)]
mod tests;
