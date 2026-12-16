//! Published visual still-preview store and full-window viewer (`#1223`, `#1211`).
//!
//! Each published visual's still PNG is fetched strictly on demand from its
//! owning Server (`GET /v1/sessions/{session_id}/visuals/{visual_id}/still` via
//! [`RuntimeRequest::FetchVisualStill`]) when the reader opens it, held in a
//! bounded in-memory byte cache ([`HeldImages`]), and decoded on the window's
//! waker-backed Rune [`ImageCache`]. Nothing here lives in a static.

use std::collections::{HashMap, HashSet};

use rune::{Cursor, El, Icon, ImageCache, KeyEvent, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview,
    Spinner,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::forge_media::MediaRetry;
use shaman_client_model::pictures::DEFAULT_PICTURE_CACHE_BYTES;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::transcript::TranscriptUnit;
use shaman_client_model::visuals::{
    SessionVisuals, UnresolvedVisualReference, VisualStillBytes, VisualStillFailure,
    VisualStillRequest, is_shaman_visual_uri, may_mention_visual_uri, placed_visual_ids_in_message,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    MessageRole, PublishVisualResult, SessionReference, SessionTimestamp, VisualId,
};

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

/// Element key for the `index`th placed (or unplaced) visual preview card in
/// Transcript row `row_key`.
pub(crate) fn inline_card_key(row_key: &str, index: usize) -> String {
    format!("{row_key}-visual-{index}")
}

/// Element key for the `"Expand"` button on the `index`th visual card in
/// Transcript row `row_key`.
pub(crate) fn inline_expand_key(row_key: &str, index: usize) -> String {
    format!("{row_key}-visual-{index}-expand")
}

/// Element key for the still preview (or loading/error frame) inside visual
/// card `card_key`.
pub(crate) fn inline_preview_key(card_key: &str) -> String {
    format!("{card_key}-preview")
}

/// Element key for the `"Try again"` button inside a failed inline visual card
/// keyed `card_key`.
pub(crate) fn inline_retry_key(card_key: &str) -> String {
    format!("{card_key}-retry")
}

/// Element key for the title text inside visual card `card_key`.
pub(crate) fn inline_title_key(card_key: &str) -> String {
    format!("{card_key}-title")
}

/// Element key for the description text inside visual card `card_key`.
pub(crate) fn inline_description_key(card_key: &str) -> String {
    format!("{card_key}-description")
}

/// Element key for the `index`th standalone unresolved `shaman-visual` label
/// card in Transcript row `row_key`.
pub(crate) fn unresolved_card_key(row_key: &str, index: usize) -> String {
    format!("{row_key}-unresolved-visual-{index}")
}

/// Element key for the `seg_idx`th segment container inside a visual-segmented
/// Agent Message keyed `row_key`.
pub(crate) fn segment_key(row_key: &str, seg_idx: usize) -> String {
    format!("{row_key}-s{seg_idx}")
}

/// Parses the segment index from a segment key created by [`segment_key`] for
/// `unit_key`.
pub(crate) fn parse_segment_index(segment: &str, unit_key: &str) -> Option<usize> {
    let digits = segment.strip_prefix(unit_key)?.strip_prefix("-s")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse::<usize>().ok())
        .flatten()
}

/// Whether `target_key` is a placed visual's `"Expand"` button belonging to
/// Transcript row/unit `row_key`.
pub(crate) fn is_inline_control_key_for(row_key: &str, target_key: &str) -> bool {
    let Some(rest) = target_key
        .strip_prefix(row_key)
        .and_then(|rest| rest.strip_prefix("-visual-"))
        .and_then(|rest| rest.strip_suffix("-expand"))
    else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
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
    failures: HashMap<VisualKey, (String, bool)>,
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

    pub(crate) fn revision(&self) -> u64 {
        self.held.revision()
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
        self.failures.get(key).map(|(message, _)| message.as_str())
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
                let transient = failure.is_transient();
                self.failures
                    .insert(key, (failure.message().to_owned(), transient));
                let retry = if transient {
                    MediaRetry::From(SessionTimestamp(u64::MAX))
                } else {
                    MediaRetry::Never
                };
                self.held.land(request, Err(retry))
            }
        }
    }

    /// Checks background Rune decodes that completed since the last frame.
    pub(crate) fn poll_decoded(&mut self) -> bool {
        self.held.poll_decoded()
    }

    /// Clears in-flight fetches, transient failures, and closes any open viewer
    /// when a Server run ends.
    pub(crate) fn end_run(&mut self) {
        self.held.end_run();
        self.failures.retain(|_, (_, transient)| !*transient);
        self.close_viewer_quietly();
    }

    /// Clears transient (`Unanswered`) failures for `session` (for example
    /// after its owning Server reconnects and streams a fresh snapshot) so
    /// visible visual cards retry automatically.
    pub(crate) fn clear_transient_failures_for(&mut self, session: &SessionReference) {
        let retry_keys: Vec<VisualKey> = self
            .failures
            .iter()
            .filter(|(key, (_, transient))| *transient && key.session == *session)
            .map(|(key, _)| key.clone())
            .collect();
        for key in retry_keys {
            self.failures.remove(&key);
            self.held.forget(&key);
        }
    }

    /// Clears transient (`Unanswered`) failures for every Session owned by
    /// `origin` once that Remote recovers.
    pub(crate) fn clear_transient_failures_for_origin(
        &mut self,
        origin: &shaman_protocol::Outlook,
    ) {
        let retry_keys: Vec<VisualKey> = self
            .failures
            .iter()
            .filter(|(key, (_, transient))| *transient && key.session.origin == *origin)
            .map(|(key, _)| key.clone())
            .collect();
        for key in retry_keys {
            self.failures.remove(&key);
            self.held.forget(&key);
        }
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
            .map(|(mut key, entry)| {
                renames.apply_reference(&mut key.session);
                (key, entry)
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

    /// Handles a Markdown link press inside an Agent Message: resolves
    /// `shaman-visual:` URIs strictly against the currently open Session's
    /// published visuals and never hands `shaman-visual:` URIs to the OS
    /// browser.
    pub(crate) fn open_markdown_link(&mut self, url: &str, tx: &mut Tx) {
        if is_shaman_visual_uri(url) {
            let Some(session) = self.model.open().reference().cloned() else {
                return;
            };
            let Some(snapshot) = self.model.open().snapshot() else {
                return;
            };
            if let Some(entry) = SessionVisuals::of(snapshot).get_by_uri(url) {
                self.dispatch_visual_open(session, entry.visual.clone(), None, tx);
            }
            return;
        }
        self.services.links.open(tx, url);
    }

    /// Whether Transcript row `at` displays any inline placed visual or
    /// unplaced fallback visual (so its `memo` key tracks `visuals.revision()`).
    pub(crate) fn row_has_visuals(&self, at: usize) -> bool {
        let Some(snapshot) = self.model.open().snapshot() else {
            return false;
        };
        let visuals = SessionVisuals::of(snapshot);
        if visuals.is_empty() {
            return false;
        }
        self.model
            .read_transcript_row(at, |units| {
                units.iter().any(|unit| unit_has_visuals(unit, &visuals))
            })
            .unwrap_or(false)
    }

    /// Collects lazy [`RuntimeRequest::FetchVisualStill`] asks for every
    /// resolved placed visual or unplaced fallback visual in or near the
    /// Transcript's visible rows. Compact `publish_visual` Activity rows alone
    /// stay strictly on-demand until pressed.
    pub(crate) fn collect_visible_visual_asks(&mut self, asks: &mut Vec<Ask>) {
        if self.replier.is_none() {
            return;
        }
        let Some(session) = self.model.open().reference().cloned() else {
            return;
        };
        let Some(snapshot) = self.model.open().snapshot() else {
            return;
        };
        let visuals = SessionVisuals::of(snapshot);
        if visuals.is_empty() {
            return;
        }
        let row_count = self.model.transcript_rows().map_or(0, |rows| rows.len());
        let Some(range) = self.pictures.visible_row_range(&session, row_count) else {
            return;
        };
        let mut needed: Vec<VisualId> = Vec::new();
        for at in range {
            self.model.read_transcript_row(at, |units| {
                for unit in units {
                    collect_unit_visible_visuals(unit, &visuals, &mut needed);
                }
            });
        }
        for visual_id in needed {
            let key = VisualKey {
                session: session.clone(),
                visual_id,
            };
            if let Some(ask) = self.visuals.ensure_fetched(key) {
                asks.push(ask);
            }
        }
    }
}

fn unit_has_visuals(unit: &TranscriptUnit<'_>, visuals: &SessionVisuals) -> bool {
    match unit {
        TranscriptUnit::UnplacedVisual { .. } => true,
        TranscriptUnit::Message(message, _)
            if message.role == MessageRole::Agent && may_mention_visual_uri(&message.content) =>
        {
            !placed_visual_ids_in_message(&message.content, visuals).is_empty()
        }
        TranscriptUnit::TurnMember(inner) => unit_has_visuals(inner, visuals),
        _ => false,
    }
}

fn collect_unit_visible_visuals(
    unit: &TranscriptUnit<'_>,
    visuals: &SessionVisuals,
    out: &mut Vec<VisualId>,
) {
    match unit {
        TranscriptUnit::UnplacedVisual { visual, .. } => {
            out.push(visual.visual_id.clone());
        }
        TranscriptUnit::Message(message, _)
            if message.role == MessageRole::Agent && may_mention_visual_uri(&message.content) =>
        {
            for id in placed_visual_ids_in_message(&message.content, visuals) {
                out.push(id);
            }
        }
        TranscriptUnit::TurnMember(inner) => {
            collect_unit_visible_visuals(inner, visuals, out);
        }
        _ => {}
    }
}

/// Renders one inline placed visual (between Agent Message paragraphs) or one
/// unplaced settled-Turn visual card with reserved measured dimensions, still
/// preview, meaningful text alternative, and accessible `"Expand"` control.
pub(crate) fn inline_card(
    card_key: &str,
    expand_key: &str,
    session: &SessionReference,
    visual: &PublishVisualResult,
    display_title: &str,
    kit: &Kit,
    window: &Window,
) -> El {
    let key = VisualKey {
        session: session.clone(),
        visual_id: visual.visual_id.clone(),
    };
    let natural_w = visual.measurements.viewport_width.max(240) as f32;
    let natural_h = visual.measurements.captured_height.max(120) as f32;
    let max_w = natural_w.min(crate::transcript::COLUMN - 24.0);
    let preview_h = (natural_h * (max_w / natural_w)).clamp(120.0, 480.0);
    let accessible_image_label = format!("{display_title} — {}", visual.description);

    let open_session = session.clone();
    let open_visual = visual.clone();
    let open_return = expand_key.to_owned();
    let expand = Button::new("Expand")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.dispatch_visual_open(
                open_session.clone(),
                open_visual.clone(),
                Some(open_return.clone()),
                tx,
            );
        })
        .build(kit)
        .key(expand_key.to_owned())
        .label(format!("Expand visual: {display_title}"))
        .tab_index(-1)
        .preserve_focus_on_press(true);

    let dimensions = format!(
        "{}×{} px",
        visual.measurements.viewport_width, visual.measurements.captured_height
    );
    let header = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(display_title.to_owned())
                .key(inline_title_key(card_key))
                .font(kit.ty.small_medium)
                .color(kit.c.text_base)
                .selectable(true)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(text(dimensions).font(kit.ty.small).color(kit.c.text_faint))
        .child(expand);

    let preview_key = inline_preview_key(card_key);
    let preview = match window.visuals.state_of(&key) {
        PictureState::Ready(image) => {
            let press_session = session.clone();
            let press_visual = visual.clone();
            let press_return = expand_key.to_owned();
            el().key(preview_key)
                .w_full()
                .max_w(max_w)
                .h(preview_h)
                .radius(kit.radius.md)
                .fill(kit.c.layer_02)
                .pixels(image.pixels())
                .role("image")
                .label(accessible_image_label)
                .cursor(Cursor::ZoomIn)
                .preserve_focus_on_press(true)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.dispatch_visual_open(
                        press_session.clone(),
                        press_visual.clone(),
                        Some(press_return.clone()),
                        tx,
                    );
                })
        }
        PictureState::Failed => {
            let reason = window
                .visuals
                .failure_message(&key)
                .unwrap_or("Could not load visual preview.")
                .to_owned();
            let retry_session = session.clone();
            let retry_id = visual.visual_id.clone();
            let retry = Button::new(crate::transcript::TRY_AGAIN)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(move |window: &mut Window| {
                    window.retry_visual(retry_session.clone(), retry_id.clone());
                })
                .build(kit)
                .key(inline_retry_key(card_key))
                .tab_index(-1)
                .preserve_focus_on_press(true);
            col()
                .key(preview_key)
                .w_full()
                .max_w(max_w)
                .h(preview_h)
                .center()
                .gap(8.0)
                .padding(12.0)
                .radius(kit.radius.md)
                .fill(kit.c.layer_02)
                .role("group")
                .label(accessible_image_label)
                .child(
                    text(reason)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_base)
                        .wrap(),
                )
                .child(retry)
        }
        PictureState::Loading => {
            let press_session = session.clone();
            let press_visual = visual.clone();
            let press_return = expand_key.to_owned();
            col()
                .key(preview_key)
                .w_full()
                .max_w(max_w)
                .h(preview_h)
                .center()
                .radius(kit.radius.md)
                .fill(kit.c.layer_02)
                .role("image")
                .label(accessible_image_label)
                .busy(true)
                .cursor(Cursor::ZoomIn)
                .preserve_focus_on_press(true)
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.dispatch_visual_open(
                        press_session.clone(),
                        press_visual.clone(),
                        Some(press_return.clone()),
                        tx,
                    );
                })
                .child(Spinner::new().size(16.0).color(kit.c.icon_muted).build(kit))
        }
    };

    col()
        .key(card_key.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .padding(12.0)
        .radius(kit.radius.lg)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("region")
        .label(display_title.to_owned())
        .child(header)
        .child(preview)
        .child(
            text(visual.description.clone())
                .key(inline_description_key(card_key))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        )
}

/// Renders a standalone unresolved `shaman-visual` reference (foreign Session,
/// unknown ID, or malformed URI) as a quiet readable label without ever
/// fetching bytes or opening an external link.
pub(crate) fn unresolved_card(
    card_key: &str,
    unresolved: &UnresolvedVisualReference,
    kit: &Kit,
) -> El {
    row()
        .key(card_key.to_owned())
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
        .role("group")
        .label(format!("{}: visual unavailable", unresolved.label))
        .child(
            text(unresolved.label.clone())
                .key(inline_title_key(card_key))
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted)
                .selectable(true)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text("Visual unavailable")
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        )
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
