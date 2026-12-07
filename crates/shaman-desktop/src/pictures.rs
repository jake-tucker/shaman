//! Pictures in the Transcript and the full-window viewer (spec E9).
//!
//! - The app always draws pictures and ignores `transcript.imagePreviews`.
//! - It never reads its own disk for a picture and never fetches a URL (URLs
//!   stay clickable links).
//! - Kept Picture and Attachment bytes are fetched from their owning Server
//!   through `shaman-client-runtime`'s [`Ask::Thumbnail`] route as their rows
//!   near view (or as the viewer opens / steps), and held in memory alone up to
//!   64 MiB ([`PictureByteCache`]), least recently shown dropped first.
//! - Pictures exceeding 8,192 px on either side are never fetched and stand as
//!   a frame saying they are too tall or too wide to show.
//! - Decoded pixels are managed by Rune's [`ImageCache`] off the UI thread, and
//!   evicting an entry from the 64 MiB byte cache drops its [`Image`] handle so
//!   Rune releases the decoded pixels too.

#[cfg(any(debug_assertions, test))]
pub(crate) mod assets;
pub(crate) mod markdown;
pub(crate) mod tool_call;
pub(crate) mod viewer;

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use rune::{Image, ImageCache, Tx};
use rune_kit::ImageZoom;
use shaman_client_model::attachments::ThumbnailRequest;
use shaman_client_model::client::ClientModel;
use shaman_client_model::pictures::{
    GalleryPicture, PictureByteCache, PictureSource, message_tiles, readable_dimensions,
    session_gallery,
};
use shaman_client_model::transcript::{Opening, TranscriptUnit};
use shaman_protocol::{Activity, AttachmentId, MessageRole, Outlook, SessionReference};

use crate::run::Ask;
use crate::window::Window;

/// Width in points of a lone Attachment thumbnail or Message tile.
pub(crate) const TILE_ALONE_WIDTH: f32 = 220.0;
/// Height in points of a lone Attachment thumbnail or Message tile.
pub(crate) const TILE_ALONE_HEIGHT: f32 = 165.0;
/// Width and height in points of each Attachment thumbnail or Message tile when
/// two or more stand together.
pub(crate) const TILE_MULTI_SIZE: f32 = 116.0;

/// How many rows beyond the visible viewport range are prefetched so pictures
/// start arriving as a row nears view.
const PREFETCH_MARGIN_ROWS: usize = 4;

/// Key of the viewer's scrim backdrop.
pub(crate) const VIEWER_SCRIM_KEY: &str = "picture-viewer-scrim";
/// Key of the pill naming the current picture and its place in the gallery.
pub(crate) const VIEWER_PILL_KEY: &str = "picture-viewer-pill";
/// Key of the text inside the viewer's pill.
pub(crate) const VIEWER_PILL_TEXT_KEY: &str = "picture-viewer-pill-text";
/// Key of the picture (or loading/error frame) shown inside the viewer.
pub(crate) const VIEWER_IMAGE_KEY: &str = "picture-viewer-image";
/// Key of the `"Try again"` button inside the viewer when a fetch failed.
pub(crate) const VIEWER_RETRY_KEY: &str = "picture-viewer-retry";

/// Element key for the `index`th Attachment thumbnail in Prompt row `row`.
pub(crate) fn attachment_tile_key(row: &str, index: usize) -> String {
    format!("{row}-attachment-{index}")
}

/// Element key for the `occurrence`th inline Markdown image in Agent Message
/// row `row`.
pub(crate) fn inline_image_key(row: &str, occurrence: usize) -> String {
    format!("{row}-image-{occurrence}")
}

/// Element key for the `index`th link/code-span tile under Agent Message row
/// `row`.
pub(crate) fn message_tile_key(row: &str, index: usize) -> String {
    format!("{row}-tile-{index}")
}

/// Element key for the kept picture at `index` in a Tool Call's `pictures`
/// list under opened Tool Call unit `unit`.
pub(crate) fn tool_call_picture_key(unit: &str, index: usize) -> String {
    format!("{unit}-picture-{index}")
}

/// Element key for the `index`th grouped not-kept line of words under opened
/// Tool Call unit `unit`.
pub(crate) fn tool_call_not_kept_key(unit: &str, index: usize) -> String {
    format!("{unit}-pictures-not-kept-{index}")
}

/// Element key for the line counting non-text parts with no Picture entry
/// under opened Tool Call unit `unit`.
pub(crate) fn tool_call_omitted_parts_key(unit: &str) -> String {
    format!("{unit}-omitted-parts")
}

/// Element key for the `"Try again"` button inside the failed picture frame
/// keyed `picture_key`.
pub(crate) fn retry_key(picture_key: &str) -> String {
    format!("{picture_key}-retry")
}

/// What the view draws for a readable picture id right now.
pub(crate) enum PictureState<'a> {
    Ready(&'a Image),
    Failed,
    Loading,
}

struct DecodedPicture {
    image: Image,
    ready_reported: bool,
}

/// Window-owned picture cache, decode handles, in-flight fetch tracker, and
/// full-window viewer state. Nothing here lives in a static.
pub(crate) struct PictureStore {
    bytes: PictureByteCache,
    cache: ImageCache,
    /// Workaround for Rune: synchronously ready 1×1 transparent RGBA image
    /// returned from `Markdown::images` while a matched picture is loading,
    /// failed, oversize, or not kept, because `rune_kit::Markdown` skips
    /// `image_frame` whenever `images(src)` returns `None` or an unready/errored
    /// `Image`. Removed once `rune_kit::Markdown` invokes `image_frame` (or a
    /// missing/loading-image callback) in those states.
    sentinel: Image,
    decoded: HashMap<AttachmentId, DecodedPicture>,
    in_flight: HashSet<AttachmentId>,
    by_request: HashMap<ThumbnailRequest, AttachmentId>,
    failed: HashSet<AttachmentId>,
    next_request: u64,
    visible_rows: Option<(SessionReference, Range<usize>)>,
    revision: u64,
    pub(crate) viewer: Option<viewer::PictureViewer>,
    pub(crate) viewer_zoom: ImageZoom,
}

impl Default for PictureStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PictureStore {
    pub(crate) fn new() -> Self {
        Self::with_budget(shaman_client_model::pictures::DEFAULT_PICTURE_CACHE_BYTES)
    }

    pub(crate) fn with_budget(budget: usize) -> Self {
        let cache = ImageCache::new(Arc::new(|| {}));
        let sentinel = make_sentinel(&cache);
        Self {
            bytes: PictureByteCache::with_budget(budget),
            cache,
            sentinel,
            decoded: HashMap::new(),
            in_flight: HashSet::new(),
            by_request: HashMap::new(),
            failed: HashSet::new(),
            next_request: 1,
            visible_rows: None,
            revision: 0,
            viewer: None,
            viewer_zoom: ImageZoom::new(),
        }
    }

    /// Attaches the window's waker-backed Rune [`ImageCache`] during
    /// `AppSpec::setup` and re-decodes any bytes already seeded (for example by
    /// a debug scene).
    pub(crate) fn attach_image_cache(&mut self, cache: ImageCache) {
        self.sentinel = make_sentinel(&cache);
        self.cache = cache;
        let ids: Vec<AttachmentId> = self.decoded.keys().cloned().collect();
        for id in ids {
            if let Some(bytes) = self.bytes.peek(&id).cloned() {
                let was_ready = self
                    .decoded
                    .get(&id)
                    .is_some_and(|entry| entry.ready_reported);
                let image = self.cache.load(bytes);
                if was_ready {
                    let _ = image.wait();
                }
                let ready = image.is_ready();
                self.decoded.insert(
                    id,
                    DecodedPicture {
                        image,
                        ready_reported: ready,
                    },
                );
            }
        }
    }

    pub(crate) fn sentinel(&self) -> Image {
        self.sentinel.clone()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn viewer_open(&self) -> bool {
        self.viewer.is_some()
    }

    /// Every in-flight fetch request the window still awaits, reported in
    /// `Wants::thumbnails` so the runtime keeps them alive and aborts cancelled
    /// ones.
    pub(crate) fn awaited_requests(&self) -> HashSet<ThumbnailRequest> {
        self.by_request.keys().copied().collect()
    }

    pub(crate) fn state_of(&self, id: &AttachmentId) -> PictureState<'_> {
        if self.failed.contains(id) {
            return PictureState::Failed;
        }
        if let Some(entry) = self.decoded.get(id)
            && entry.image.is_ready()
        {
            if entry.image.error().is_some() {
                return PictureState::Failed;
            }
            return PictureState::Ready(&entry.image);
        }
        PictureState::Loading
    }

    /// Ensures `id` is cached or queued to fetch from `origin`. Returns an
    /// [`Ask::Thumbnail`] when a new fetch should be dispatched.
    pub(crate) fn ensure_fetched(&mut self, origin: Outlook, id: AttachmentId) -> Option<Ask> {
        if self.bytes.touch(&id) {
            if !self.decoded.contains_key(&id)
                && let Some(bytes) = self.bytes.peek(&id).cloned()
            {
                let image = self.cache.load(bytes);
                let ready = image.is_ready();
                self.decoded.insert(
                    id,
                    DecodedPicture {
                        image,
                        ready_reported: ready,
                    },
                );
                self.revision = self.revision.wrapping_add(1);
            }
            return None;
        }
        if self.in_flight.contains(&id) || self.failed.contains(&id) {
            return None;
        }
        let request = ThumbnailRequest::numbered(self.next_request);
        self.next_request = self.next_request.wrapping_add(1);
        self.in_flight.insert(id.clone());
        self.by_request.insert(request, id.clone());
        Some(Ask::Thumbnail {
            request,
            origin,
            attachment_id: id,
            at: (),
        })
    }

    /// Clears any failure for `id` and dispatches a fresh fetch.
    pub(crate) fn retry(&mut self, origin: Outlook, id: AttachmentId) -> Option<Ask> {
        self.failed.remove(&id);
        self.decoded.remove(&id);
        self.bytes.remove(&id);
        self.revision = self.revision.wrapping_add(1);
        self.ensure_fetched(origin, id)
    }

    /// Lands a completed fetch from `Event::Thumbnail`.
    pub(crate) fn finish_fetch(
        &mut self,
        request: ThumbnailRequest,
        id: AttachmentId,
        bytes: Option<Arc<[u8]>>,
    ) -> bool {
        if self.by_request.get(&request) != Some(&id) {
            return false;
        }
        self.by_request.remove(&request);
        self.in_flight.remove(&id);

        match bytes {
            Some(bytes) => {
                let evicted = self.bytes.insert(id.clone(), bytes.clone());
                for old in evicted {
                    self.decoded.remove(&old);
                }
                self.failed.remove(&id);
                if self.bytes.contains(&id) {
                    let image = self.cache.load(bytes);
                    let ready = image.is_ready();
                    if ready && image.error().is_some() {
                        self.bytes.remove(&id);
                        self.decoded.remove(&id);
                        self.failed.insert(id);
                    } else {
                        self.decoded.insert(
                            id,
                            DecodedPicture {
                                image,
                                ready_reported: ready,
                            },
                        );
                    }
                } else {
                    self.failed.insert(id);
                }
            }
            None => {
                self.failed.insert(id);
            }
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Checks background Rune decodes that completed since the last frame,
    /// bumping `revision` so affected Transcript rows redraw.
    pub(crate) fn poll_decoded(&mut self) -> bool {
        let mut changed = false;
        let mut newly_failed = Vec::new();
        for (id, entry) in &mut self.decoded {
            if !entry.ready_reported && entry.image.is_ready() {
                entry.ready_reported = true;
                if entry.image.error().is_some() {
                    newly_failed.push(id.clone());
                }
                changed = true;
            }
        }
        for id in newly_failed {
            self.bytes.remove(&id);
            self.decoded.remove(&id);
            self.failed.insert(id);
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    /// Clears in-flight fetch tracking when a Server run ends so a subsequent
    /// run can fetch visible pictures afresh.
    pub(crate) fn clear_in_flight(&mut self) {
        self.in_flight.clear();
        self.by_request.clear();
    }

    /// Re-keys the open viewer's Session and recorded visible Transcript row
    /// range when paired Remotes are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        if let Some((session, _)) = &mut self.visible_rows {
            renames.apply_reference(session);
        }
        if let Some(viewer) = &mut self.viewer {
            renames.apply_reference(&mut viewer.session);
        }
    }

    /// Starts decoding local pasted/dropped image `bytes` on the window's
    /// waker-backed [`ImageCache`] for immediate display in the composer tray
    /// while the upload is in flight.
    pub(crate) fn decode_preview(&self, bytes: Arc<[u8]>) -> Image {
        self.cache.load(bytes)
    }

    /// Decodes local image `bytes` synchronously for debug scenes (`--snap`)
    /// so uploading composer tray tiles render ready pixels on frame zero.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn decode_preview_ready(&self, bytes: Arc<[u8]>) -> Image {
        let image = self.cache.load(bytes);
        let _ = image.wait();
        image
    }

    /// Caches freshly uploaded Attachment `bytes` under `id` so the composer
    /// tray, Provisional Session Prompt bubble, and sent Transcript Prompt
    /// bubble display the thumbnail immediately without a round-trip fetch.
    pub(crate) fn cache_uploaded(
        &mut self,
        id: AttachmentId,
        bytes: Arc<[u8]>,
        existing_preview: Option<Image>,
    ) {
        let evicted = self.bytes.insert(id.clone(), bytes.clone());
        for old in evicted {
            self.decoded.remove(&old);
        }
        self.failed.remove(&id);
        if self.bytes.contains(&id) {
            let image = existing_preview.unwrap_or_else(|| self.cache.load(bytes));
            let ready = image.is_ready();
            if ready && image.error().is_some() {
                self.bytes.remove(&id);
                self.decoded.remove(&id);
                self.failed.insert(id);
            } else {
                self.decoded.insert(
                    id,
                    DecodedPicture {
                        image,
                        ready_reported: ready,
                    },
                );
            }
        }
        self.revision = self.revision.wrapping_add(1);
    }

    /// Seeds `bytes` into the cache and waits for Rune to finish decoding so
    /// debug scenes (`--snap`) and fixture tests draw ready pictures on frame
    /// zero without racing decoder threads.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_ready(&mut self, id: AttachmentId, bytes: Vec<u8>) {
        let bytes: Arc<[u8]> = Arc::from(bytes);
        let evicted = self.bytes.insert(id.clone(), bytes.clone());
        for old in evicted {
            self.decoded.remove(&old);
        }
        self.failed.remove(&id);
        let image = self.cache.load(bytes);
        let _ = image.wait();
        if image.error().is_some() {
            self.bytes.remove(&id);
            self.decoded.remove(&id);
            self.failed.insert(id);
        } else {
            self.decoded.insert(
                id,
                DecodedPicture {
                    image,
                    ready_reported: true,
                },
            );
        }
        self.revision = self.revision.wrapping_add(1);
    }

    /// Marks `id` as failed in debug scenes and tests (showing `"Try again"`).
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_failed(&mut self, id: AttachmentId) {
        self.decoded.remove(&id);
        self.failed.insert(id);
        self.revision = self.revision.wrapping_add(1);
    }

    #[cfg(test)]
    pub(crate) fn wait_all_decoded(&mut self) {
        let mut newly_failed = Vec::new();
        for (id, entry) in &mut self.decoded {
            let _ = entry.image.wait();
            entry.ready_reported = true;
            if entry.image.error().is_some() {
                newly_failed.push(id.clone());
            }
        }
        for id in newly_failed {
            self.bytes.remove(&id);
            self.decoded.remove(&id);
            self.failed.insert(id);
        }
        self.revision = self.revision.wrapping_add(1);
    }

    #[cfg(test)]
    pub(crate) fn set_cache_budget(&mut self, budget: usize) {
        self.bytes = PictureByteCache::with_budget(budget);
        self.decoded.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    #[cfg(test)]
    pub(crate) fn cache_bytes(&self) -> usize {
        self.bytes.total_bytes()
    }

    #[cfg(test)]
    pub(crate) fn is_cached(&self, id: &AttachmentId) -> bool {
        self.bytes.contains(id)
    }

    #[cfg(test)]
    pub(crate) fn image_for(&self, id: &AttachmentId) -> Option<&Image> {
        self.decoded.get(id).map(|entry| &entry.image)
    }
}

/// Workaround for Rune: builds the 1×1 transparent RGBA sentinel handed to
/// `Markdown::images` so `image_frame` runs for loading/failed/oversize/not-kept
/// pictures. Removed once `rune_kit::Markdown` invokes `image_frame` (or a
/// missing/loading-image callback) when `images(src)` returns `None` or an
/// unready/errored `Image`.
fn make_sentinel(cache: &ImageCache) -> Image {
    cache.rgba(1, 1, [0u8, 0, 0, 0])
}

impl Window {
    /// Whether the full-window picture viewer currently stands open.
    pub(crate) fn viewer_open(&self) -> bool {
        self.pictures.viewer_open()
    }

    /// Every readable picture of the open Session, in Transcript order.
    pub(crate) fn session_gallery(&self) -> Vec<GalleryPicture> {
        let Some(snapshot) = self.model.open().snapshot() else {
            return Vec::new();
        };
        session_gallery(snapshot, markdown::drawn_matched_images)
    }

    /// Opens the full-window viewer on `source` in the open Session, focusing
    /// the viewer and requesting its bytes if not cached.
    pub(crate) fn open_viewer(&mut self, source: PictureSource, tx: &mut Tx) {
        let Some(session) = self.model.open().reference().cloned() else {
            return;
        };
        let gallery = self.session_gallery();
        let Some(item) = gallery.iter().find(|item| item.source == source) else {
            return;
        };
        let attachment_id = item.attachment_id.clone();
        let origin = session.origin.clone();
        self.leave_aside();
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.pictures.viewer_zoom.reset();
        self.pictures.viewer = Some(viewer::PictureViewer {
            session,
            current: source,
        });
        tx.focus_when_shown(rune_kit::image_zoom::KEY, false);
        if let Some(ask) = self.pictures.ensure_fetched(origin, attachment_id) {
            self.reply(vec![ask]);
        }
    }

    /// Closes the full-window viewer and returns keyboard focus to the composer
    /// (or Subagent bar).
    pub(crate) fn close_viewer(&mut self, tx: &mut Tx) {
        if self.pictures.viewer.take().is_some() {
            self.pictures.viewer_zoom.reset();
            self.focus_main_foot(tx);
        }
    }

    /// Steps the open viewer by `delta` (`-1` for ←, `+1` for →) within the
    /// open Session's readable pictures, fetching the target picture's bytes
    /// if not cached.
    pub(crate) fn step_viewer(&mut self, delta: isize) {
        let Some(viewer) = self.pictures.viewer.as_ref() else {
            return;
        };
        if self.model.open().reference() != Some(&viewer.session) {
            return;
        }
        let gallery = self.session_gallery();
        let Some(current_index) = gallery
            .iter()
            .position(|item| item.source == viewer.current)
        else {
            return;
        };
        let next_index = current_index
            .saturating_add_signed(delta)
            .min(gallery.len().saturating_sub(1));
        if next_index == current_index {
            return;
        }
        let next = &gallery[next_index];
        let origin = viewer.session.origin.clone();
        let next_source = next.source.clone();
        let next_id = next.attachment_id.clone();
        self.pictures.viewer_zoom.reset();
        if let Some(viewer) = self.pictures.viewer.as_mut() {
            viewer.current = next_source;
        }
        if let Some(ask) = self.pictures.ensure_fetched(origin, next_id) {
            self.reply(vec![ask]);
        }
    }

    /// Retries a failed picture fetch (from a frame's `"Try again"` button).
    pub(crate) fn retry_picture(&mut self, origin: Outlook, id: AttachmentId) {
        if let Some(ask) = self.pictures.retry(origin, id) {
            self.reply(vec![ask]);
        }
    }

    /// Records the Transcript's currently visible row range (`on_visible_rows`)
    /// and dispatches lazy fetches for readable pictures in and near view.
    pub(crate) fn note_visible_rows(&mut self, range: Range<usize>) -> bool {
        let Some(session) = self.model.open().reference().cloned() else {
            return false;
        };
        let row_count = self.model.transcript_rows().map_or(0, |rows| rows.len());
        let clamped = range.start.min(row_count)..range.end.min(row_count);
        self.pictures.visible_rows = Some((session, clamped));
        let mut asks = Vec::new();
        self.collect_visible_picture_asks(&mut asks);
        if !asks.is_empty() {
            self.reply(asks);
        }
        false
    }

    /// Collects lazy [`Ask::Thumbnail`] fetches for every readable kept Picture
    /// or Attachment in or near the Transcript's visible rows (never fetching
    /// pictures past 8,192 px on either side).
    pub(crate) fn collect_visible_picture_asks(&mut self, asks: &mut Vec<Ask>) {
        if self.replier.is_none() {
            return;
        }
        let Some(session) = self.model.open().reference().cloned() else {
            return;
        };
        let row_count = self.model.transcript_rows().map_or(0, |rows| rows.len());
        if row_count == 0 {
            return;
        }
        let range = match self.pictures.visible_rows.as_ref() {
            Some((recorded, range)) if recorded == &session => {
                let start = range.start.saturating_sub(PREFETCH_MARGIN_ROWS);
                let end = range
                    .end
                    .saturating_add(PREFETCH_MARGIN_ROWS)
                    .min(row_count);
                start..end
            }
            _ => return,
        };
        let mut needed: Vec<AttachmentId> = Vec::new();
        for at in range {
            self.collect_row_readable_pictures(at, &mut needed);
        }
        for id in needed {
            if let Some(ask) = self.pictures.ensure_fetched(session.origin.clone(), id) {
                asks.push(ask);
            }
        }
    }

    /// Whether Transcript row `at` contains any Prompt Attachment, Agent
    /// Message picture, or opened Tool Call picture (so its `memo` key tracks
    /// `pictures.revision()`).
    pub(crate) fn row_has_pictures(&self, at: usize) -> bool {
        self.model
            .read_transcript_row(at, |units| {
                units
                    .iter()
                    .any(|unit| unit_has_pictures(&self.model, unit))
            })
            .unwrap_or(false)
    }

    /// Collects every readable picture/attachment id present in Transcript row
    /// `at` (skipping collapsed Tool Calls, not-kept entries, and anything
    /// past 8,192 px).
    fn collect_row_readable_pictures(&self, at: usize, out: &mut Vec<AttachmentId>) {
        let Some(snapshot) = self.model.open().snapshot() else {
            return;
        };
        let drafts = self.model.drafts();
        self.model.read_transcript_row(at, |units| {
            for unit in units {
                collect_unit_readable_pictures(unit, &self.model, snapshot, drafts, out);
            }
        });
    }

    /// Frame poll for pictures: keeps viewer zoom springs moving, closes the
    /// viewer if the open Session moved away or dropped the viewed picture, and
    /// refreshes rows whose background decodes just finished.
    pub(crate) fn poll_pictures(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        if let Some(viewer) = self.pictures.viewer.as_ref() {
            let stale = self.model.open().reference() != Some(&viewer.session)
                || (self.model.open().snapshot().is_some()
                    && !self
                        .session_gallery()
                        .iter()
                        .any(|item| item.source == viewer.current));
            if stale {
                self.pictures.viewer = None;
                self.pictures.viewer_zoom.reset();
                if !self.overlay_open() {
                    self.focus_main_foot(tx);
                }
                changed = true;
            }
        }
        if self.pictures.viewer.is_some() && self.pictures.viewer_zoom.gliding() {
            changed |= self.pictures.viewer_zoom.poll(clock, tx);
        }
        changed |= self.pictures.poll_decoded();
        changed
    }
}

fn tool_call_is_open(model: &ClientModel, activity: &Activity) -> bool {
    let Activity::ToolCall { .. } = activity else {
        return false;
    };
    let step = model.fold_step(activity);
    Opening::disclosure(activity, step).is_some() && Opening::of(activity, step) != Opening::Shut
}

fn unit_has_pictures(model: &ClientModel, unit: &TranscriptUnit<'_>) -> bool {
    match unit {
        TranscriptUnit::Message(message, _) => {
            !message.attachments.is_empty() || !message.pictures.is_empty()
        }
        TranscriptUnit::Provisional(pending) => !pending.prompt.attachments.is_empty(),
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            matches!(activity, Activity::ToolCall { pictures, .. } if !pictures.is_empty())
                && tool_call_is_open(model, activity)
        }
        TranscriptUnit::TurnMember(inner) => unit_has_pictures(model, inner),
        TranscriptUnit::Group { .. } | TranscriptUnit::TurnFold(_) => false,
    }
}

fn collect_unit_readable_pictures(
    unit: &TranscriptUnit<'_>,
    model: &ClientModel,
    snapshot: &shaman_protocol::SessionSnapshot,
    drafts: &shaman_client_model::draft::Drafts,
    out: &mut Vec<AttachmentId>,
) {
    match unit {
        TranscriptUnit::Message(message, _) if message.role == MessageRole::User => {
            for binding in &message.attachments {
                let descriptor = snapshot
                    .attachment(&binding.attachment_id)
                    .or_else(|| drafts.uploaded_attachment(&binding.attachment_id));
                if let Some(descriptor) = descriptor
                    && readable_dimensions(descriptor).is_some()
                {
                    out.push(descriptor.id.clone());
                }
            }
        }
        TranscriptUnit::Message(message, _) if message.role == MessageRole::Agent => {
            if message.pictures.is_empty() {
                return;
            }
            let drawn = markdown::drawn_matched_images(message);
            let drawn_names: HashSet<&str> = drawn.iter().map(|(src, _)| src.as_str()).collect();
            for (src, _) in &drawn {
                if let Some(entry) = message.pictures.iter().find(|entry| {
                    entry.named_as() == shaman_protocol::PictureNaming::Image
                        && entry.name() == src.as_str()
                }) && let Some(descriptor) = entry.kept()
                    && readable_dimensions(descriptor).is_some()
                {
                    out.push(descriptor.id.clone());
                }
            }
            for tile in message_tiles(&message.pictures, &drawn_names) {
                if readable_dimensions(tile.descriptor).is_some() {
                    out.push(tile.descriptor.id.clone());
                }
            }
        }
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            if let Activity::ToolCall { pictures, .. } = activity
                && !pictures.is_empty()
                && tool_call_is_open(model, activity)
            {
                for outcome in pictures {
                    if let Some(descriptor) = outcome.kept_picture()
                        && readable_dimensions(descriptor).is_some()
                    {
                        out.push(descriptor.id.clone());
                    }
                }
            }
        }
        TranscriptUnit::Provisional(pending) => {
            for binding in &pending.prompt.attachments {
                if let Some(descriptor) = drafts.uploaded_attachment(&binding.attachment_id)
                    && readable_dimensions(descriptor).is_some()
                {
                    out.push(descriptor.id.clone());
                }
            }
        }
        TranscriptUnit::TurnMember(inner) => {
            collect_unit_readable_pictures(inner, model, snapshot, drafts, out);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
