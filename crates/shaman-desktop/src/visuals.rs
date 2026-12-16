//! Published visual still-preview store and full-window viewer (`#1223`, `#1211`).
//!
//! Each published visual's still PNG is fetched strictly on demand from its
//! owning Server (`GET /v1/sessions/{session_id}/visuals/{visual_id}/still` via
//! [`RuntimeRequest::FetchVisualStill`]) when the reader opens it, held in a
//! bounded in-memory byte cache ([`HeldImages`]), and decoded on the window's
//! waker-backed Rune [`ImageCache`]. Nothing here lives in a static.

use std::collections::{HashMap, HashSet};

use rune::{El, Icon, ImageCache, KeyEvent, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::forge_media::MediaRetry;
use shaman_client_model::pictures::DEFAULT_PICTURE_CACHE_BYTES;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::visuals::{VisualStillBytes, VisualStillFailure, VisualStillRequest};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{PublishVisualResult, SessionReference, SessionTimestamp, VisualId};

use crate::chords::is_mac_quit_or_close;
use crate::pictures::viewer;
use crate::pictures::{Decoding, HeldImages, PictureState};
use crate::run::Ask;
use crate::window::Window;

/// Minus glyph for the visual viewer's zoom-out control.
static ZOOM_OUT_ICON: Icon = Icon {
    name: "shaman-visual-zoom-out",
    view: 16.0,
    body: r#"<path d="M3.5 8H12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// Plus glyph for the visual viewer's zoom-in control.
static ZOOM_IN_ICON: Icon = Icon {
    name: "shaman-visual-zoom-in",
    view: 16.0,
    body: r#"<path d="M8 3.5V12.5M3.5 8H12.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// Key of the `"Open visual"` button beside a completed `publish_visual` row.
pub(crate) fn open_button_key(unit: &str) -> String {
    format!("{unit}-open-visual")
}

/// Element keys for the full-window visual still viewer.
pub(crate) const VIEWER_SCRIM_KEY: &str = "visual-viewer-scrim";
pub(crate) const VIEWER_HEADER_KEY: &str = "visual-viewer-header";
pub(crate) const VIEWER_TITLE_KEY: &str = "visual-viewer-title";
pub(crate) const VIEWER_DESCRIPTION_KEY: &str = "visual-viewer-description";
pub(crate) const VIEWER_IMAGE_KEY: &str = "visual-viewer-image";
pub(crate) const VIEWER_ERROR_KEY: &str = "visual-viewer-error";
pub(crate) const VIEWER_RETRY_KEY: &str = "visual-viewer-retry";
pub(crate) const VIEWER_CLOSE_KEY: &str = "visual-viewer-close";

/// Session-scoped identity for one cached published visual still.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct VisualKey {
    pub(crate) session: SessionReference,
    pub(crate) visual_id: VisualId,
}

/// Which published visual the full-window still viewer currently stands on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisualViewer {
    pub(crate) session: SessionReference,
    pub(crate) visual: PublishVisualResult,
    /// Element key to return keyboard focus to when the viewer closes.
    pub(crate) returns_to: Option<String>,
}

/// Window-owned published visual still cache, in-flight fetch tracking, and
/// full-window still viewer state.
pub(crate) struct VisualStore {
    held: HeldImages<VisualKey, VisualStillRequest>,
    failures: HashMap<VisualKey, String>,
    pub(crate) viewer: Option<VisualViewer>,
    pub(crate) viewer_zoom: ImageZoom,
    pending_open: Option<VisualViewer>,
}

impl Default for VisualStore {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualStore {
    pub(crate) fn new() -> Self {
        Self {
            held: HeldImages::new(
                DEFAULT_PICTURE_CACHE_BYTES,
                Decoding::Whole,
                VisualStillRequest::numbered,
            ),
            failures: HashMap::new(),
            viewer: None,
            viewer_zoom: ImageZoom::new(),
            pending_open: None,
        }
    }

    /// Attaches the window's waker-backed Rune [`ImageCache`] during
    /// `AppSpec::setup` and re-decodes any bytes already seeded (for example by
    /// a debug scene).
    pub(crate) fn attach_image_cache(&mut self, cache: ImageCache) {
        self.held.attach_cache(cache);
    }

    pub(crate) fn viewer_open(&self) -> bool {
        self.viewer.is_some()
    }

    /// Every in-flight visual still fetch the window still awaits, reported in
    /// `Wants::visual_stills` so the runtime keeps them alive and aborts
    /// cancelled ones.
    pub(crate) fn awaited(&self) -> HashSet<VisualStillRequest> {
        self.held.awaited()
    }

    pub(crate) fn state_of(&self, key: &VisualKey) -> PictureState<'_> {
        self.held.state_of(key)
    }

    pub(crate) fn failure_message(&self, key: &VisualKey) -> Option<&str> {
        self.failures.get(key).map(String::as_str)
    }

    /// Ensures `key` is cached or queued to fetch from its owning Server.
    pub(crate) fn ensure_fetched(&mut self, key: VisualKey) -> Option<Ask> {
        let request = self.held.want(&key, SessionTimestamp(0))?;
        Some(Ask::Runtime(RuntimeRequest::FetchVisualStill {
            request,
            session: key.session,
            visual_id: key.visual_id,
        }))
    }

    /// Clears any recorded failure for `key` and dispatches a fresh fetch.
    pub(crate) fn retry(&mut self, key: VisualKey) -> Option<Ask> {
        self.failures.remove(&key);
        self.held.forget(&key);
        self.ensure_fetched(key)
    }

    /// Lands a completed still fetch from [`RuntimeEvent::VisualStillFetched`].
    pub(crate) fn finish_fetch(
        &mut self,
        request: VisualStillRequest,
        result: Result<VisualStillBytes, VisualStillFailure>,
    ) -> bool {
        let Some(key) = self.held.awaits(request).cloned() else {
            return false;
        };
        match result {
            Ok(bytes) => {
                self.failures.remove(&key);
                self.held.land(request, Ok(bytes.0))
            }
            Err(failure) => {
                self.failures.insert(key, failure.message().to_owned());
                self.held.land(request, Err(MediaRetry::Never))
            }
        }
    }

    /// Checks background Rune decodes that completed since the last frame.
    pub(crate) fn poll_decoded(&mut self) -> bool {
        self.held.poll_decoded()
    }

    /// Clears in-flight fetches and closes any open viewer when a Server run ends.
    pub(crate) fn end_run(&mut self) {
        self.held.end_run();
        self.close_viewer_quietly();
    }

    pub(crate) fn close_viewer_quietly(&mut self) {
        if self.viewer.take().is_some() {
            self.viewer_zoom.reset();
        }
    }

    /// Re-keys cached stills, in-flight fetches, recorded failures, and viewer
    /// state when paired Remotes are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        self.held.rekey(|key| {
            renames.apply_reference(&mut key.session);
        });
        self.failures = self
            .failures
            .drain()
            .map(|(mut key, message)| {
                renames.apply_reference(&mut key.session);
                (key, message)
            })
            .collect();
        if let Some(viewer) = &mut self.viewer {
            renames.apply_reference(&mut viewer.session);
        }
        if let Some(pending) = &mut self.pending_open {
            renames.apply_reference(&mut pending.session);
        }
    }

    /// Seeds ready still PNG bytes for debug scenes (`--snap`) and headless tests.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_ready(
        &mut self,
        session: SessionReference,
        visual_id: VisualId,
        bytes: Vec<u8>,
    ) {
        let key = VisualKey { session, visual_id };
        self.failures.remove(&key);
        self.held.seed_ready(key, bytes);
    }

    #[cfg(test)]
    pub(crate) fn wait_all_decoded(&mut self) {
        self.held.wait_all_decoded();
    }
}

impl Window {
    pub(crate) fn visual_viewer_open(&self) -> bool {
        self.visuals.viewer_open()
    }

    /// Stages `visual` in `session` and dispatches [`SemanticCommandId::VisualOpen`]
    /// through [`Window::run_command`].
    pub(crate) fn dispatch_visual_open(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        returns_to: Option<String>,
        tx: &mut Tx,
    ) {
        self.visuals.pending_open = Some(VisualViewer {
            session,
            visual,
            returns_to,
        });
        let _ = self.run_command(SemanticCommandId::VisualOpen, tx);
    }

    /// Executes [`SemanticCommandId::VisualOpen`] against the staged visual
    /// target (or the currently selected transcript publication row, if any).
    pub(crate) fn run_visual_open_command(&mut self) -> bool {
        if let Some(target) = self.visuals.pending_open.take() {
            self.open_visual(target.session, target.visual, target.returns_to);
            return true;
        }
        false
    }

    /// Executes [`SemanticCommandId::VisualViewerClose`] if the visual viewer
    /// is open.
    pub(crate) fn run_visual_viewer_close_command(&mut self, tx: &mut Tx) -> bool {
        if !self.visual_viewer_open() {
            return false;
        }
        self.close_visual_viewer(tx);
        true
    }

    /// Opens the full-window still preview viewer for `visual` in `session`,
    /// fetching its still preview on demand if not already cached.
    pub(crate) fn open_visual(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        returns_to: Option<String>,
    ) {
        // Never stack competing media lightboxes.
        if self.pictures.viewer.take().is_some() {
            self.pictures.viewer_zoom.reset();
        }
        self.forge_media.close_lightbox_quietly();
        self.mermaid.close_viewer_quietly();

        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        self.visuals.viewer_zoom.reset();
        self.visuals.viewer = Some(VisualViewer {
            session,
            visual,
            returns_to,
        });
        if let Some(ask) = self.visuals.ensure_fetched(key) {
            self.reply(vec![ask]);
        }
    }

    /// Retries a failed still preview fetch for `(session, visual_id)`.
    pub(crate) fn retry_visual(&mut self, session: SessionReference, visual_id: VisualId) {
        if let Some(ask) = self.visuals.retry(VisualKey { session, visual_id }) {
            self.reply(vec![ask]);
        }
    }

    /// Lands a completed still preview fetch from the runtime.
    pub(crate) fn land_visual_still(
        &mut self,
        request: VisualStillRequest,
        result: Result<VisualStillBytes, VisualStillFailure>,
    ) {
        let _ = self.visuals.finish_fetch(request, result);
    }

    /// Closes the visual still viewer and restores keyboard focus to the
    /// triggering control (or main foot).
    pub(crate) fn close_visual_viewer(&mut self, tx: &mut Tx) {
        let Some(viewer) = self.visuals.viewer.take() else {
            return;
        };
        self.visuals.viewer_zoom.reset();
        if let Some(key) = viewer.returns_to {
            tx.focus(key, true);
        } else {
            self.focus_main_foot(tx);
        }
    }

    /// Advances background Rune image decodes and closes the viewer if the
    /// open Session changed underneath it.
    pub(crate) fn poll_visuals(&mut self) -> bool {
        let mut changed = self.visuals.poll_decoded();
        if let Some(viewer) = self.visuals.viewer.as_ref()
            && self.model.open().reference() != Some(&viewer.session)
        {
            self.visuals.close_viewer_quietly();
            changed = true;
        }
        changed
    }
}

/// Pushes the full-window published visual still viewer into `layer` when open.
pub(crate) fn view(window: &Window, kit: &Kit, reduced_motion: bool, layer: &mut Vec<El>) {
    let Some(viewer_state) = window.visuals.viewer.as_ref() else {
        return;
    };
    if window.model.open().reference() != Some(&viewer_state.session) {
        return;
    }
    let visual = &viewer_state.visual;
    let key = VisualKey {
        session: viewer_state.session.clone(),
        visual_id: visual.visual_id.clone(),
    };
    let accessible_image_label = format!("{} — {}", visual.title, visual.description);

    let (image_el, natural) = match window.visuals.state_of(&key) {
        PictureState::Ready(image) => {
            let dims = image.size().unwrap_or([
                visual.measurements.viewport_width.max(1),
                visual.measurements.captured_height.max(1),
            ]);
            (
                el().key(VIEWER_IMAGE_KEY)
                    .role("image")
                    .label(accessible_image_label)
                    .pixels(image.pixels()),
                [dims[0] as f32, dims[1] as f32],
            )
        }
        PictureState::Failed => {
            let reason = window
                .visuals
                .failure_message(&key)
                .unwrap_or("Could not load visual preview.")
                .to_owned();
            let retry_session = viewer_state.session.clone();
            let retry_id = visual.visual_id.clone();
            let retry = Button::new(crate::transcript::TRY_AGAIN)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(move |window: &mut Window| {
                    window.retry_visual(retry_session.clone(), retry_id.clone());
                })
                .build(kit)
                .key(VIEWER_RETRY_KEY);
            let error_box = col()
                .key(VIEWER_IMAGE_KEY)
                .center()
                .gap(8.0)
                .padding(20.0)
                .max_w(440.0)
                .radius(kit.radius.md)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .role("group")
                .label(visual.title.clone())
                .child(
                    text(reason)
                        .key(VIEWER_ERROR_KEY)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_base)
                        .wrap(),
                )
                .child(
                    text(visual.description.clone())
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .selectable(true)
                        .wrap(),
                )
                .child(retry);
            (
                error_box,
                [
                    viewer::NOTHING_DRAWN[0] as f32,
                    viewer::NOTHING_DRAWN[1] as f32,
                ],
            )
        }
        PictureState::Loading => (
            viewer::loading(&visual.title, kit).key(VIEWER_IMAGE_KEY),
            [
                visual.measurements.viewport_width.max(240) as f32,
                visual.measurements.captured_height.clamp(160, 800) as f32,
            ],
        ),
    };

    let preview = Preview::new(
        |w: &mut Window| &mut w.visuals.viewer_zoom,
        natural,
        image_el,
    )
    .icons(&ZOOM_OUT_ICON, &ZOOM_IN_ICON)
    .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
        if is_mac_quit_or_close(window.platform, ev) {
            if !tx.key_repeat() {
                window.quit(tx);
            }
            return true;
        }
        false
    });
    // Called via UFCS so `tests/source.rs` distinguishes `Preview::on_close`
    // from `App::on_close`, which remains forbidden everywhere.
    let preview = Preview::on_close(preview, |window: &mut Window, tx: &mut Tx| {
        let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
    });

    layer.push(
        el().key(VIEWER_SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(kit.c.scrim),
    );
    layer.push(
        preview
            .build(
                &window.visuals.viewer_zoom,
                kit,
                window.viewport,
                reduced_motion,
            )
            .child(header_card(visual, kit)),
    );
}

/// Prominent header card over the visual still preview showing the title,
/// meaningful description, dimensions, and close control.
fn header_card(visual: &PublishVisualResult, kit: &Kit) -> El {
    let dimensions = format!(
        "{}×{} px still",
        visual.measurements.viewport_width, visual.measurements.captured_height
    );
    let close = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label("Close visual")
        .on_press(|window: &mut Window, tx: &mut Tx| {
            let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
        })
        .build(kit)
        .key(VIEWER_CLOSE_KEY);
    let card = col()
        .key(VIEWER_HEADER_KEY)
        .max_w(680.0)
        .shrink()
        .gap(4.0)
        .px(14.0)
        .py(10.0)
        .radius(kit.radius.lg)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("region")
        .label(visual.title.clone())
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(visual.title.clone())
                        .key(VIEWER_TITLE_KEY)
                        .font(kit.ty.body_medium)
                        .color(kit.c.text_base)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(text(dimensions).font(kit.ty.small).color(kit.c.text_faint))
                .child(close),
        )
        .child(
            text(visual.description.clone())
                .key(VIEWER_DESCRIPTION_KEY)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    row()
        .pin(Some(12.0), Some(12.0), Some(12.0), None)
        .justify_center()
        .child(card)
}

#[cfg(test)]
mod tests;
