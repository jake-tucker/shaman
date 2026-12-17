//! Published visual still-preview store, reusable interactive hosting seam, and
//! full-window viewer (`#1223`, `#1228`, `#1211`).
//!
//! Each published visual's still PNG is fetched strictly on demand from its
//! owning Server (`GET /v1/sessions/{session_id}/visuals/{visual_id}/still` via
//! [`RuntimeRequest::FetchVisualStill`]), held in a bounded in-memory byte
//! cache ([`HeldImages`]), and decoded on the window's waker-backed Rune
//! [`ImageCache`]. When the platform [`crate::os::VisualHost`] is available and can
//! enforce isolation, visible inline visuals also fetch their immutable HTML
//! document and captured assets (`RuntimeRequest::FetchVisualDocument`), mount
//! into a window-scoped Rune [`NativeView`], receive live CSS theme variable
//! updates, and fall back cleanly to the stored still while loading or if
//! isolation fails. Nothing here lives in a static.

pub(crate) mod host;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod theme_css;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rune::{
    Cursor, El, Icon, ImageCache, KeyEvent, LiveRegion, NativeView, PointerPress, PopupAnchor,
    PopupItem, PopupMenu, ScrollSpec, Tx, Waker, col, el, rich, row, text,
};
use rune_kit::syntax::Highlighter;
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview,
    Spinner,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::forge_media::MediaRetry;
use shaman_client_model::pictures::DEFAULT_PICTURE_CACHE_BYTES;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::transcript::{TranscriptUnit, UnitKey};
use shaman_client_model::visuals::{
    MessageVisualSegmentKind, SessionVisuals, UnresolvedVisualReference, VisualDocumentBundle,
    VisualDocumentFailure, VisualDocumentRequest, VisualExportBytes, VisualExportFailure,
    VisualExportRequest, VisualStillBytes, VisualStillFailure, VisualStillRequest,
    is_shaman_visual_uri, may_mention_visual_uri, placed_visual_ids_in_message,
    segment_agent_message_visuals,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    MessageRole, PublishVisualResult, SessionReference, SessionTimestamp, VisualDisplayMode,
    VisualId, VisualMeasurements, suggested_visual_export_filename,
};

use self::theme_css::VisualThemeCss;
use crate::chords::is_mac_quit_or_close;
use crate::os::{
    HostedVisual, SaveFileRequest, SaveOutcome, VisualHost, VisualHostAvailability,
    VisualInstanceEvent, VisualMountRequest,
};
use crate::pictures::viewer;
use crate::pictures::{Decoding, HeldImages, PictureState};
use crate::run::Ask;
use crate::theme::{self, Form, Styles, Theme};
use crate::window::Window;

/// Maximum HTML bytes highlighted synchronously inside the source viewer.
const MAX_HIGHLIGHT_SOURCE_BYTES: usize = 128 * 1024;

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

/// Element key for the `"More"` frame-menu button on the `index`th visual card
/// in Transcript row `row_key`.
pub(crate) fn inline_more_key(card_key: &str) -> String {
    format!("{card_key}-more")
}

/// Element key for the still preview (or loading/error frame) inside visual
/// card `card_key`.
pub(crate) fn inline_preview_key(card_key: &str) -> String {
    format!("{card_key}-preview")
}

/// Element key for the live interactive native view container inside visual
/// card `card_key` once mounted and ready.
pub(crate) fn inline_live_key(card_key: &str) -> String {
    format!("{card_key}-live")
}

/// Element key for the `"Restart"` button inside a live interactive visual
/// card keyed `card_key`.
pub(crate) fn inline_restart_key(card_key: &str) -> String {
    format!("{card_key}-restart")
}

/// Element key for the `"Load interactive"` activation button inside an
/// on-demand visual card keyed `card_key`.
pub(crate) fn inline_activate_key(card_key: &str) -> String {
    format!("{card_key}-activate")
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

/// Whether `target_key` is a placed visual's inline control button (`"Expand"`,
/// `"More"`, `"Load interactive"`, `"Restart"`, or `"Try again"`) belonging to
/// Transcript row/unit `row_key`.
pub(crate) fn is_inline_control_key_for(row_key: &str, target_key: &str) -> bool {
    let Some(rest) = target_key
        .strip_prefix(row_key)
        .and_then(|rest| rest.strip_prefix("-visual-"))
    else {
        return false;
    };
    const SUFFIXES: &[&str] = &["-activate", "-expand", "-more", "-restart", "-retry"];
    SUFFIXES.iter().any(|suffix| {
        rest.strip_suffix(suffix)
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Reserves measured `[width, height]` space for one inline visual card,
/// respecting the transcript column width and fitting up to roughly one
/// viewport height so taller content scrolls internally without layout shift.
pub(crate) fn measured_inline_frame(
    measurements: &VisualMeasurements,
    viewport_height: f32,
) -> [f32; 2] {
    let transcript_max_w = (crate::transcript::COLUMN - 24.0).max(240.0);
    let natural_w = measurements.viewport_width.max(240) as f32;
    let natural_h = measurements
        .content_height
        .max(measurements.captured_height)
        .max(120) as f32;
    let width = natural_w.min(transcript_max_w);
    let scaled_h = natural_h * (width / natural_w);
    let viewport_cap_h = if viewport_height > 0.0 {
        (viewport_height - crate::window::BAND - 140.0).clamp(240.0, 960.0)
    } else {
        540.0
    };
    let height = scaled_h.clamp(120.0, viewport_cap_h);
    [width, height]
}

/// Element keys for the full-window visual still and source viewer.
pub(crate) const VIEWER_SCRIM_KEY: &str = "visual-viewer-scrim";
pub(crate) const VIEWER_HEADER_KEY: &str = "visual-viewer-header";
pub(crate) const VIEWER_TITLE_KEY: &str = "visual-viewer-title";
pub(crate) const VIEWER_DESCRIPTION_KEY: &str = "visual-viewer-description";
pub(crate) const VIEWER_IMAGE_KEY: &str = "visual-viewer-image";
pub(crate) const VIEWER_ERROR_KEY: &str = "visual-viewer-error";
pub(crate) const VIEWER_RETRY_KEY: &str = "visual-viewer-retry";
pub(crate) const VIEWER_CLOSE_KEY: &str = "visual-viewer-close";
pub(crate) const VIEWER_SAVE_HTML_KEY: &str = "visual-viewer-save-html";
pub(crate) const VIEWER_VIEW_SOURCE_KEY: &str = "visual-viewer-view-source";
pub(crate) const VIEWER_COPY_SOURCE_KEY: &str = "visual-viewer-copy-source";
pub(crate) const VIEWER_SOURCE_KEY: &str = "visual-viewer-source";
pub(crate) const VIEWER_SOURCE_ERROR_KEY: &str = "visual-viewer-source-error";
pub(crate) const VIEWER_SOURCE_RETRY_KEY: &str = "visual-viewer-source-retry";
pub(crate) const VIEWER_STATUS_KEY: &str = "visual-viewer-status";

/// Session-scoped identity for one cached published visual still.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct VisualKey {
    pub(crate) session: SessionReference,
    pub(crate) visual_id: VisualId,
}

/// Which published visual the full-window still/source viewer currently stands on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisualViewer {
    pub(crate) session: SessionReference,
    pub(crate) visual: PublishVisualResult,
    /// Whether the viewer currently shows the non-executing authored HTML
    /// source instead of the still preview.
    pub(crate) show_source: bool,
    /// Brief polite or assertive status feedback inside the viewer (e.g. save
    /// confirmation or error).
    pub(crate) status: Option<String>,
    /// Element key to return keyboard focus to when the viewer closes.
    pub(crate) returns_to: Option<String>,
}

/// Staged subject passed to [`SemanticCommandId::VisualSaveHtml`] or
/// [`SemanticCommandId::VisualViewSource`].
#[derive(Clone, Debug, Eq, PartialEq)]
struct VisualActionTarget {
    session: SessionReference,
    visual: PublishVisualResult,
    returns_to: Option<String>,
    in_viewer: bool,
}

/// Subject and placement metadata passed to [`Window::open_visual_menu`].
pub(crate) struct VisualMenuTarget {
    pub(crate) session: SessionReference,
    pub(crate) visual: PublishVisualResult,
    pub(crate) card_key: Option<String>,
    pub(crate) returns_to: Option<String>,
    pub(crate) in_viewer: bool,
}

/// Staged subject passed to [`SemanticCommandId::VisualActivate`].
#[derive(Clone, Debug, Eq, PartialEq)]
struct VisualActivateTarget {
    card_key: String,
    session: SessionReference,
    visual_id: VisualId,
}

/// On-demand authored HTML source projection for one `(session, visual_id)`,
/// backed by the shared immutable document bundle cache.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VisualSourceState {
    Loading,
    Ready(Arc<str>),
    Failed { message: String, transient: bool },
}

/// In-flight standalone HTML export request awaiting server bytes before
/// opening the viewing device's native Save dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingVisualExport {
    session: SessionReference,
    visual_id: VisualId,
    title: String,
    in_viewer: bool,
}

/// One visible inline visual placement discovered in the Transcript.
#[derive(Clone, Debug)]
struct VisibleVisualCard {
    card_key: String,
    key: VisualKey,
    title: String,
    initial_size: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
enum LiveVisualStatus {
    /// Rune's [`NativeView`] slot is placed inside the reserved card frame so
    /// its platform container attaches and receives its real measured non-zero
    /// size before [`VisualHost::mount`] constructs the web view.
    AwaitingContainer {
        title: String,
        initial_size: [f32; 2],
    },
    /// Native web view is mounted inside the sized container and hidden while
    /// initial navigation completes (stored still stays visible).
    Loading,
    /// Initial navigation finished and the live interactive web view is
    /// revealed over the card's reserved frame.
    Ready,
    /// Isolation or web content execution failed; native view is torn down and
    /// the card fails closed to its stored still preview.
    Failed(String),
}

struct LiveVisualInstance {
    key: VisualKey,
    slot: NativeView,
    hosted: Option<Box<dyn HostedVisual>>,
    status: LiveVisualStatus,
    #[cfg(any(debug_assertions, test))]
    scene_seeded: bool,
}

/// Window-owned published visual still cache, immutable document bundle cache,
/// live interactive web view instances, in-flight export tracking, and
/// full-window still/source viewer state.
pub(crate) struct VisualStore {
    held: HeldImages<VisualKey, VisualStillRequest>,
    failures: HashMap<VisualKey, (String, bool)>,
    waker: Option<Waker>,
    live_revision: u64,
    next_doc_request: u64,
    doc_in_flight: HashMap<VisualDocumentRequest, VisualKey>,
    doc_pending_keys: HashSet<VisualKey>,
    doc_bundles: HashMap<VisualKey, VisualDocumentBundle>,
    doc_failures: HashMap<VisualKey, (String, bool)>,
    pending_exports: HashMap<VisualExportRequest, PendingVisualExport>,
    next_export_request: u64,
    visible_cards: Vec<VisibleVisualCard>,
    display_mode: VisualDisplayMode,
    activated_cards: HashMap<String, VisualKey>,
    open_session_for_activations: Option<SessionReference>,
    live_instances: RefCell<HashMap<String, LiveVisualInstance>>,
    current_theme: RefCell<Option<VisualThemeCss>>,
    pub(crate) viewer: Option<VisualViewer>,
    pub(crate) viewer_zoom: ImageZoom,
    pending_open: Option<VisualViewer>,
    pending_activate: Option<VisualActivateTarget>,
    pending_restart: Option<String>,
    pending_action: Option<VisualActionTarget>,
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
            waker: None,
            live_revision: 0,
            next_doc_request: 1,
            doc_in_flight: HashMap::new(),
            doc_pending_keys: HashSet::new(),
            doc_bundles: HashMap::new(),
            doc_failures: HashMap::new(),
            pending_exports: HashMap::new(),
            next_export_request: 1,
            visible_cards: Vec::new(),
            display_mode: VisualDisplayMode::default(),
            activated_cards: HashMap::new(),
            open_session_for_activations: None,
            live_instances: RefCell::new(HashMap::new()),
            current_theme: RefCell::new(None),
            viewer: None,
            viewer_zoom: ImageZoom::new(),
            pending_open: None,
            pending_activate: None,
            pending_restart: None,
            pending_action: None,
        }
    }

    /// Attaches the window's waker-backed Rune [`ImageCache`] during
    /// `AppSpec::setup` and re-decodes any bytes already seeded (for example by
    /// a debug scene).
    pub(crate) fn attach_image_cache(&mut self, cache: ImageCache) {
        self.held.attach_cache(cache);
    }

    /// Attaches the window's Rune [`Waker`] during `AppSpec::setup` so async
    /// native web view readiness and failure callbacks wake the frame loop.
    pub(crate) fn attach_waker(&mut self, waker: Waker) {
        self.waker = Some(waker);
    }

    pub(crate) fn revision(&self) -> u64 {
        self.held.revision().wrapping_add(self.live_revision)
    }

    fn bump_live_revision(&mut self) {
        self.live_revision = self.live_revision.wrapping_add(1);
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

    /// Every in-flight visual document + asset fetch the window still awaits,
    /// reported in `Wants::visual_documents`.
    pub(crate) fn awaited_documents(&self) -> HashSet<VisualDocumentRequest> {
        self.doc_in_flight.keys().copied().collect()
    }

    /// Every in-flight standalone HTML export fetch the window still awaits.
    pub(crate) fn awaited_exports(&self) -> HashSet<VisualExportRequest> {
        self.pending_exports.keys().copied().collect()
    }

    /// Derives the View source state for `key` from the shared immutable
    /// document bundle cache.
    pub(crate) fn source_state(&self, key: &VisualKey) -> Option<VisualSourceState> {
        if let Some(bundle) = self.doc_bundles.get(key) {
            return Some(match std::str::from_utf8(&bundle.html) {
                Ok(text) => VisualSourceState::Ready(Arc::from(text)),
                Err(_) => VisualSourceState::Failed {
                    message: "This visual source is not valid UTF-8 HTML.".to_owned(),
                    transient: false,
                },
            });
        }
        if self.doc_pending_keys.contains(key) {
            return Some(VisualSourceState::Loading);
        }
        if let Some((message, transient)) = self.doc_failures.get(key) {
            return Some(VisualSourceState::Failed {
                message: message.clone(),
                transient: *transient,
            });
        }
        None
    }

    /// Ensures the authored HTML source for `key` is cached or queued to fetch
    /// on demand from its owning Server.
    pub(crate) fn ensure_source_fetched(&mut self, key: VisualKey) -> Option<Ask> {
        self.ensure_document_fetched(key)
    }

    /// Clears a failed authored HTML source fetch and dispatches a fresh fetch.
    pub(crate) fn retry_source(&mut self, key: VisualKey) -> Option<Ask> {
        self.doc_failures.remove(&key);
        self.ensure_document_fetched(key)
    }

    /// Begins fetching a standalone offline HTML export for `(session, visual_id)`
    /// to save on the viewing device.
    pub(crate) fn begin_export(
        &mut self,
        session: SessionReference,
        visual_id: VisualId,
        title: String,
        in_viewer: bool,
    ) -> Ask {
        let request = VisualExportRequest::numbered(self.next_export_request);
        self.next_export_request = self.next_export_request.wrapping_add(1).max(1);
        self.pending_exports.insert(
            request,
            PendingVisualExport {
                session: session.clone(),
                visual_id: visual_id.clone(),
                title,
                in_viewer,
            },
        );
        Ask::Runtime(RuntimeRequest::FetchVisualExport {
            request,
            session,
            visual_id,
        })
    }

    fn take_pending_export(&mut self, request: VisualExportRequest) -> Option<PendingVisualExport> {
        self.pending_exports.remove(&request)
    }

    /// Drops any in-flight standalone HTML exports whose Session is no longer
    /// open so the runtime aborts the transfer cleanly.
    pub(crate) fn cancel_exports_not_in(&mut self, open: Option<&SessionReference>) -> bool {
        let before = self.pending_exports.len();
        self.pending_exports
            .retain(|_, pending| open.is_some_and(|session| session == &pending.session));
        self.pending_exports.len() != before
    }

    pub(crate) fn state_of(&self, key: &VisualKey) -> PictureState<'_> {
        self.held.state_of(key)
    }

    pub(crate) fn failure_message(&self, key: &VisualKey) -> Option<&str> {
        self.failures.get(key).map(|(message, _)| message.as_str())
    }

    /// Returns the Rune [`NativeView`] slot for `card_key` and whether its
    /// isolated web view is ready to be revealed (`false` while awaiting the
    /// sized container or loading, `true` once ready; `None` if not mounted or
    /// failed closed).
    pub(crate) fn live_slot(&self, card_key: &str) -> Option<(NativeView, bool)> {
        let instances = self.live_instances.borrow();
        let instance = instances.get(card_key)?;
        match instance.status {
            LiveVisualStatus::AwaitingContainer { .. } | LiveVisualStatus::Loading => {
                Some((instance.slot.clone(), false))
            }
            LiveVisualStatus::Ready => Some((instance.slot.clone(), true)),
            LiveVisualStatus::Failed(_) => None,
        }
    }

    /// Whether `card_key` currently has a ready live interactive instance.
    pub(crate) fn has_live_instance(&self, card_key: &str) -> bool {
        let instances = self.live_instances.borrow();
        instances
            .get(card_key)
            .is_some_and(|instance| matches!(instance.status, LiveVisualStatus::Ready))
    }

    /// Whether `card_key` has been activated on demand or already has a live
    /// instance entry (including awaiting/loading/failed-closed).
    pub(crate) fn has_live_or_activated(&self, card_key: &str) -> bool {
        self.activated_cards.contains_key(card_key)
            || self.live_instances.borrow().contains_key(card_key)
    }

    /// Whether `card_key` should fetch its document and host a live interactive
    /// web view under `mode`.
    fn should_host_card(&self, mode: VisualDisplayMode, card_key: &str) -> bool {
        match mode {
            VisualDisplayMode::Interactive => true,
            VisualDisplayMode::OnDemand => self.activated_cards.contains_key(card_key),
            VisualDisplayMode::Static => false,
        }
    }

    /// Applies a live change to `visuals.display` immediately to open visuals.
    pub(crate) fn apply_display_mode(&mut self, mode: VisualDisplayMode) -> bool {
        if self.display_mode == mode {
            return false;
        }
        self.display_mode = mode;
        match mode {
            VisualDisplayMode::Interactive => {
                // Keep already-mounted live instances intact; newly eligible
                // visible cards fetch and mount on the next poll/collect pass.
                self.activated_cards.clear();
            }
            VisualDisplayMode::OnDemand | VisualDisplayMode::Static => {
                // Tear down open live instances immediately so On demand
                // returns to stills awaiting activation and Static runs no
                // page scripts.
                self.live_instances.borrow_mut().clear();
                self.activated_cards.clear();
                self.cancel_inline_document_fetches();
            }
        }
        self.bump_live_revision();
        true
    }

    /// Cancels in-flight document fetches that were only for inline live
    /// display, preserving any fetch backing an open `View source` viewer.
    fn cancel_inline_document_fetches(&mut self) {
        let source_viewer_key = self
            .viewer
            .as_ref()
            .filter(|viewer| viewer.show_source)
            .map(|viewer| VisualKey {
                session: viewer.session.clone(),
                visual_id: viewer.visual.visual_id.clone(),
            });
        self.doc_in_flight
            .retain(|_, key| source_viewer_key.as_ref() == Some(key));
        self.doc_pending_keys
            .retain(|key| source_viewer_key.as_ref() == Some(key));
    }

    /// Reconciles per-session activation state and live instances when the open
    /// Session changes or closes so reopening a Session in On demand mode
    /// always starts on stills awaiting activation.
    fn sync_open_session(&mut self, open_session: Option<&SessionReference>) -> bool {
        let mut changed = false;
        if self.open_session_for_activations.as_ref() != open_session {
            self.open_session_for_activations = open_session.cloned();
            if !self.activated_cards.is_empty() {
                self.activated_cards.clear();
                changed = true;
            }
        }
        let dropped_instances = {
            let mut instances = self.live_instances.borrow_mut();
            let before = instances.len();
            instances.retain(|_, instance| open_session == Some(&instance.key.session));
            instances.len() != before
        };
        if dropped_instances {
            changed = true;
        }
        if changed {
            self.bump_live_revision();
        }
        changed
    }

    /// Marks `card_key` activated for on-demand interactive display, clears any
    /// prior document fetch or mount failure so explicit retries succeed, and
    /// queues its immutable document bundle fetch if not already cached.
    fn activate_card(&mut self, card_key: String, key: VisualKey) -> Option<Ask> {
        self.doc_failures.remove(&key);
        {
            let mut instances = self.live_instances.borrow_mut();
            if instances
                .get(&card_key)
                .is_some_and(|instance| matches!(instance.status, LiveVisualStatus::Failed(_)))
            {
                instances.remove(&card_key);
            }
        }
        self.activated_cards.insert(card_key, key.clone());
        self.bump_live_revision();
        if let Some(waker) = &self.waker {
            waker();
        }
        self.ensure_document_fetched(key)
    }

    /// Synchronizes documented `--shaman-*` CSS variables to every mounted live
    /// interactive visual whenever the viewing window's theme or light/dark
    /// form changes, without reloading pages or losing interaction state.
    pub(crate) fn sync_theme(&self, styles: &Styles, theme: Theme, form: Form) {
        let unchanged = self.current_theme.borrow().as_ref().is_some_and(|current| {
            current.theme_identity == theme.identity() && current.form == form
        });
        if unchanged {
            return;
        }
        let next = VisualThemeCss::from_styles(styles, theme, form);
        *self.current_theme.borrow_mut() = Some(next.clone());
        let mut instances = self.live_instances.borrow_mut();
        for instance in instances.values_mut() {
            if let Some(hosted) = instance.hosted.as_mut() {
                hosted.apply_theme(&next);
            }
        }
    }

    fn current_or_build_theme(&self, theme: Theme, form: Form) -> VisualThemeCss {
        if let Some(current) = self.current_theme.borrow().as_ref() {
            return current.clone();
        }
        let styles = theme::styles(theme, form);
        let built = VisualThemeCss::from_styles(&styles, theme, form);
        *self.current_theme.borrow_mut() = Some(built.clone());
        built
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

    /// Ensures `key`'s immutable HTML document and bound captured assets are
    /// cached or queued to fetch from its owning Server.
    pub(crate) fn ensure_document_fetched(&mut self, key: VisualKey) -> Option<Ask> {
        if self.doc_bundles.contains_key(&key)
            || self.doc_pending_keys.contains(&key)
            || self.doc_failures.contains_key(&key)
        {
            return None;
        }
        let request = VisualDocumentRequest::numbered(self.next_doc_request);
        self.next_doc_request = self.next_doc_request.wrapping_add(1).max(1);
        self.doc_pending_keys.insert(key.clone());
        self.doc_in_flight.insert(request, key.clone());
        Some(Ask::Runtime(RuntimeRequest::FetchVisualDocument {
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

    /// Lands a completed document + asset bundle fetch from
    /// [`RuntimeEvent::VisualDocumentFetched`]. Returns whether store state
    /// changed and, if an explicitly activated on-demand card failed to fetch,
    /// the failure message to announce while restoring `"Load interactive"`.
    pub(crate) fn finish_document_fetch(
        &mut self,
        request: VisualDocumentRequest,
        result: Result<VisualDocumentBundle, VisualDocumentFailure>,
    ) -> (bool, Option<String>) {
        let Some(key) = self.doc_in_flight.remove(&request) else {
            return (false, None);
        };
        self.doc_pending_keys.remove(&key);
        let mut failed_activation = None;
        match result {
            Ok(bundle) => {
                self.doc_failures.remove(&key);
                self.doc_bundles.insert(key, bundle);
            }
            Err(failure) => {
                let transient = failure.is_transient();
                let message = failure.message().to_owned();
                let mut deactivated = false;
                self.activated_cards.retain(|_, activated_key| {
                    if *activated_key == key {
                        deactivated = true;
                        false
                    } else {
                        true
                    }
                });
                if deactivated {
                    failed_activation = Some(message.clone());
                }
                self.doc_failures.insert(key, (message, transient));
            }
        }
        self.bump_live_revision();
        (true, failed_activation)
    }

    /// Checks background Rune decodes that completed since the last frame.
    pub(crate) fn poll_decoded(&mut self) -> bool {
        self.held.poll_decoded()
    }

    /// Stages newly fetched visible cards into sized [`NativeView`] containers,
    /// mounts isolated web views once their platform containers are ready,
    /// drains lifecycle events, and tears down instances when the display mode,
    /// host availability, or open Session changes. Returns whether state
    /// changed along with any on-demand activation failure reasons to announce.
    pub(crate) fn poll_live(
        &mut self,
        open_session: Option<&SessionReference>,
        display_mode: VisualDisplayMode,
        host: &mut dyn VisualHost,
        theme: Theme,
        fallback_form: Form,
    ) -> (bool, Vec<String>) {
        let mut changed = self.sync_open_session(open_session);
        changed |= self.apply_display_mode(display_mode);
        let mut failed_activations = Vec::new();

        if display_mode == VisualDisplayMode::Static {
            let mut instances = self.live_instances.borrow_mut();
            if !instances.is_empty() {
                instances.clear();
                drop(instances);
                self.bump_live_revision();
                changed = true;
            }
            return (changed, failed_activations);
        }

        if host.availability() != VisualHostAvailability::Available {
            let mut instances = self.live_instances.borrow_mut();
            let before = instances.len();
            #[cfg(any(debug_assertions, test))]
            instances.retain(|_, instance| instance.scene_seeded);
            #[cfg(not(any(debug_assertions, test)))]
            instances.clear();
            if instances.len() != before {
                drop(instances);
                self.bump_live_revision();
                changed = true;
            }
            return (changed, failed_activations);
        }

        // First promote awaiting slots whose platform containers have been laid
        // out and attached to the window so `mount` sees non-zero measured bounds.
        let ready_to_mount: Vec<(
            String,
            VisualKey,
            String,
            [f32; 2],
            NativeView,
            VisualDocumentBundle,
        )> = {
            let instances = self.live_instances.borrow();
            instances
                .iter()
                .filter_map(|(card_key, instance)| {
                    if !self.should_host_card(display_mode, card_key) {
                        return None;
                    }
                    let LiveVisualStatus::AwaitingContainer {
                        title,
                        initial_size,
                    } = &instance.status
                    else {
                        return None;
                    };
                    if !host.ready_to_mount(&instance.slot) {
                        return None;
                    }
                    let bundle = self.doc_bundles.get(&instance.key)?.clone();
                    Some((
                        card_key.clone(),
                        instance.key.clone(),
                        title.clone(),
                        *initial_size,
                        instance.slot.clone(),
                        bundle,
                    ))
                })
                .collect()
        };

        if !ready_to_mount.is_empty() {
            let theme_css = self.current_or_build_theme(theme, fallback_form);
            for (card_key, key, title, initial_size, slot, bundle) in ready_to_mount {
                let wake: Arc<dyn Fn() + Send + Sync> =
                    self.waker.clone().unwrap_or_else(|| Arc::new(|| {}));
                let request = VisualMountRequest {
                    key,
                    title,
                    bundle,
                    theme: theme_css.clone(),
                    initial_size,
                };
                let mounted = host.mount(&slot, request, wake);
                let mut instances = self.live_instances.borrow_mut();
                match mounted {
                    Ok(hosted) => {
                        if let Some(instance) = instances.get_mut(&card_key) {
                            instance.hosted = Some(hosted);
                            instance.status = LiveVisualStatus::Loading;
                        }
                    }
                    Err(reason) => {
                        if display_mode == VisualDisplayMode::OnDemand {
                            // Restore the card to its unactivated still so
                            // "Load interactive" returns for clean retry.
                            instances.remove(&card_key);
                            self.activated_cards.remove(&card_key);
                            failed_activations.push(reason);
                        } else if let Some(instance) = instances.get_mut(&card_key) {
                            instance.hosted = None;
                            instance.status = LiveVisualStatus::Failed(reason);
                        }
                    }
                }
                drop(instances);
                self.bump_live_revision();
                changed = true;
            }
        }

        // Next stage newly ready eligible visible cards into `AwaitingContainer`
        // so Rune lays out and attaches their `NativeView` slot at its reserved
        // frame before `VisualHost::mount` runs on the following frame.
        let to_stage: Vec<VisibleVisualCard> = {
            let instances = self.live_instances.borrow();
            self.visible_cards
                .iter()
                .filter(|card| {
                    open_session == Some(&card.key.session)
                        && self.should_host_card(display_mode, &card.card_key)
                        && !instances.contains_key(&card.card_key)
                        && self.doc_bundles.contains_key(&card.key)
                })
                .cloned()
                .collect()
        };

        if !to_stage.is_empty() {
            {
                let mut instances = self.live_instances.borrow_mut();
                for card in to_stage {
                    instances.insert(
                        card.card_key,
                        LiveVisualInstance {
                            key: card.key,
                            slot: NativeView::new(),
                            hosted: None,
                            status: LiveVisualStatus::AwaitingContainer {
                                title: card.title,
                                initial_size: card.initial_size,
                            },
                            #[cfg(any(debug_assertions, test))]
                            scene_seeded: false,
                        },
                    );
                }
            }
            self.bump_live_revision();
            if let Some(waker) = &self.waker {
                waker();
            }
            changed = true;
        }

        // Drain readiness / failure events from mounted web views.
        let mut status_changed = false;
        let mut failed_on_demand_cards: Vec<(String, String)> = Vec::new();
        {
            let mut instances = self.live_instances.borrow_mut();
            for (card_key, instance) in instances.iter_mut() {
                let events = match instance.hosted.as_mut() {
                    Some(hosted) => hosted.poll_events(),
                    None => continue,
                };
                for event in events {
                    match event {
                        VisualInstanceEvent::Ready => {
                            if let Some(hosted) = instance.hosted.as_mut() {
                                hosted.set_revealed(true);
                            }
                            if !matches!(instance.status, LiveVisualStatus::Ready) {
                                instance.status = LiveVisualStatus::Ready;
                                status_changed = true;
                            }
                        }
                        VisualInstanceEvent::Failed(reason) => {
                            // Fail closed: tear down the native web view and fall back to the still.
                            instance.hosted = None;
                            if display_mode == VisualDisplayMode::OnDemand {
                                failed_on_demand_cards.push((card_key.clone(), reason));
                            } else {
                                instance.status = LiveVisualStatus::Failed(reason);
                            }
                            status_changed = true;
                        }
                    }
                }
            }
            for (card_key, reason) in failed_on_demand_cards {
                instances.remove(&card_key);
                self.activated_cards.remove(&card_key);
                failed_activations.push(reason);
            }
        }
        if status_changed {
            self.bump_live_revision();
            changed = true;
        }

        (changed, failed_activations)
    }

    /// Restarts the mounted live visual at `card_key`, hiding the native web
    /// view back behind the stored still until its reload finishes.
    pub(crate) fn restart_live(
        &mut self,
        card_key: &str,
        theme: Theme,
        fallback_form: Form,
    ) -> bool {
        let theme_css = self.current_or_build_theme(theme, fallback_form);
        let restarted = {
            let mut instances = self.live_instances.borrow_mut();
            if let Some(instance) = instances.get_mut(card_key)
                && let Some(hosted) = instance.hosted.as_mut()
            {
                hosted.set_revealed(false);
                hosted.restart(&theme_css);
                instance.status = LiveVisualStatus::Loading;
                true
            } else {
                false
            }
        };
        if restarted {
            self.bump_live_revision();
        }
        restarted
    }

    /// Clears in-flight fetches, transient failures, live interactive
    /// instances, and closes any open viewer when a Server run ends.
    pub(crate) fn end_run(&mut self) {
        self.held.end_run();
        self.failures.retain(|_, (_, transient)| !*transient);
        self.doc_in_flight.clear();
        self.doc_pending_keys.clear();
        self.doc_failures.retain(|_, (_, transient)| !*transient);
        self.pending_exports.clear();
        self.activated_cards.clear();
        self.open_session_for_activations = None;
        self.pending_activate = None;
        if !self.live_instances.borrow().is_empty() {
            self.live_instances.borrow_mut().clear();
            self.bump_live_revision();
        }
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
        self.doc_failures
            .retain(|key, (_, transient)| !(*transient && key.session == *session));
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
        self.doc_failures
            .retain(|key, (_, transient)| !(*transient && key.session.origin == *origin));
    }

    pub(crate) fn close_viewer_quietly(&mut self) {
        if self.viewer.take().is_some() {
            self.viewer_zoom.reset();
        }
    }

    /// Re-keys cached stills, document bundles, in-flight fetches, recorded
    /// failures, live instances, pending exports, and viewer state when paired
    /// Remotes are renamed.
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
        for key in self.doc_in_flight.values_mut() {
            renames.apply_reference(&mut key.session);
        }
        self.doc_pending_keys = self
            .doc_pending_keys
            .drain()
            .map(|mut key| {
                renames.apply_reference(&mut key.session);
                key
            })
            .collect();
        self.doc_bundles = self
            .doc_bundles
            .drain()
            .map(|(mut key, bundle)| {
                renames.apply_reference(&mut key.session);
                (key, bundle)
            })
            .collect();
        self.doc_failures = self
            .doc_failures
            .drain()
            .map(|(mut key, entry)| {
                renames.apply_reference(&mut key.session);
                (key, entry)
            })
            .collect();
        for card in &mut self.visible_cards {
            renames.apply_reference(&mut card.key.session);
        }
        for instance in self.live_instances.borrow_mut().values_mut() {
            renames.apply_reference(&mut instance.key.session);
        }
        for pending in self.pending_exports.values_mut() {
            renames.apply_reference(&mut pending.session);
        }
        for key in self.activated_cards.values_mut() {
            renames.apply_reference(&mut key.session);
        }
        if let Some(open) = &mut self.open_session_for_activations {
            renames.apply_reference(open);
        }
        if let Some(viewer) = &mut self.viewer {
            renames.apply_reference(&mut viewer.session);
        }
        if let Some(pending) = &mut self.pending_open {
            renames.apply_reference(&mut pending.session);
        }
        if let Some(pending) = &mut self.pending_activate {
            renames.apply_reference(&mut pending.session);
        }
        if let Some(action) = &mut self.pending_action {
            renames.apply_reference(&mut action.session);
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

    /// Seeds a ready immutable document + asset bundle for debug scenes and
    /// headless tests.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_document_ready(
        &mut self,
        session: SessionReference,
        visual_id: VisualId,
        bundle: VisualDocumentBundle,
    ) {
        let key = VisualKey { session, visual_id };
        self.doc_failures.remove(&key);
        self.doc_pending_keys.remove(&key);
        self.doc_bundles.insert(key, bundle);
        self.bump_live_revision();
    }

    /// Seeds a ready live interactive visual slot for debug scenes (`--snap`)
    /// and headless tests without launching a platform web view.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_live_scene(
        &mut self,
        card_key: String,
        session: SessionReference,
        visual_id: VisualId,
    ) {
        self.live_instances.borrow_mut().insert(
            card_key,
            LiveVisualInstance {
                key: VisualKey { session, visual_id },
                slot: NativeView::new(),
                hosted: None,
                status: LiveVisualStatus::Ready,
                scene_seeded: true,
            },
        );
        self.bump_live_revision();
    }

    /// Seeds ready authored HTML source for debug scenes (`--snap`) and headless tests.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn seed_ready_source(
        &mut self,
        session: SessionReference,
        visual_id: VisualId,
        source: impl Into<Arc<str>>,
    ) {
        let source: Arc<str> = source.into();
        self.seed_document_ready(
            session,
            visual_id,
            VisualDocumentBundle {
                html: Arc::from(source.as_bytes().to_vec()),
                assets: Arc::from(Vec::new()),
            },
        );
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

    /// Current client visual display setting (`visuals.display`), defaulting
    /// to [`VisualDisplayMode::Interactive`].
    pub(crate) fn visual_display_mode(&self) -> VisualDisplayMode {
        self.model.settings().visuals.display
    }

    /// Whether inline card `card_key` currently offers an on-demand activation
    /// action (mode is `OnDemand`, platform host is available, and the card is
    /// not yet activated or mounted).
    pub(crate) fn can_activate_visual_card(&self, card_key: &str) -> bool {
        self.services.visual_host.availability() == VisualHostAvailability::Available
            && self.visual_display_mode() == VisualDisplayMode::OnDemand
            && !self.visuals.has_live_or_activated(card_key)
    }

    /// Stages `card_key` and dispatches [`SemanticCommandId::VisualActivate`]
    /// through [`Window::run_command`].
    pub(crate) fn dispatch_visual_activate(
        &mut self,
        card_key: String,
        session: SessionReference,
        visual_id: VisualId,
        tx: &mut Tx,
    ) -> bool {
        self.visuals.pending_activate = Some(VisualActivateTarget {
            card_key,
            session,
            visual_id,
        });
        self.run_command(SemanticCommandId::VisualActivate, tx)
    }

    /// Executes [`SemanticCommandId::VisualActivate`] against the staged
    /// on-demand visual card.
    pub(crate) fn run_visual_activate_command(&mut self) -> bool {
        let Some(target) = self.visuals.pending_activate.take() else {
            return false;
        };
        if self.services.visual_host.availability() != VisualHostAvailability::Available
            || self.visual_display_mode() != VisualDisplayMode::OnDemand
            || self.model.open().reference() != Some(&target.session)
        {
            return false;
        }
        let key = VisualKey {
            session: target.session,
            visual_id: target.visual_id,
        };
        if let Some(ask) = self.visuals.activate_card(target.card_key, key) {
            self.reply(vec![ask]);
        }
        true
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
            show_source: false,
            status: None,
            returns_to,
        });
        let _ = self.run_command(SemanticCommandId::VisualOpen, tx);
    }

    /// Stages `visual` in `session` and dispatches
    /// [`SemanticCommandId::VisualSaveHtml`] through [`Window::run_command`].
    pub(crate) fn dispatch_visual_save_html(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        in_viewer: bool,
        tx: &mut Tx,
    ) {
        self.visuals.pending_action = Some(VisualActionTarget {
            session,
            visual,
            returns_to: None,
            in_viewer,
        });
        let _ = self.run_command(SemanticCommandId::VisualSaveHtml, tx);
    }

    /// Stages `visual` in `session` and dispatches
    /// [`SemanticCommandId::VisualViewSource`] through [`Window::run_command`].
    pub(crate) fn dispatch_visual_view_source(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        returns_to: Option<String>,
        in_viewer: bool,
        tx: &mut Tx,
    ) {
        self.visuals.pending_action = Some(VisualActionTarget {
            session,
            visual,
            returns_to,
            in_viewer,
        });
        let _ = self.run_command(SemanticCommandId::VisualViewSource, tx);
    }

    /// Opens the popup menu of visual actions (`Load interactive` when awaiting
    /// on-demand activation, `Expand`, `Save as HTML`, `View source`) from a
    /// card's frame menu button, context menu, or the expanded viewer.
    pub(crate) fn open_visual_menu(
        &mut self,
        tx: &mut Tx,
        anchor: impl Into<PopupAnchor>,
        target: VisualMenuTarget,
    ) {
        let VisualMenuTarget {
            session,
            visual,
            card_key,
            returns_to,
            in_viewer,
        } = target;
        let mut menu = PopupMenu::new();
        let activate_card = if !in_viewer {
            card_key.filter(|key| self.can_activate_visual_card(key))
        } else {
            None
        };
        if activate_card.is_some() {
            menu = menu.item(PopupItem::new(
                SemanticCommandId::VisualActivate.as_str(),
                "Load interactive",
            ));
        }
        if !in_viewer {
            menu = menu.item(PopupItem::new(
                SemanticCommandId::VisualOpen.as_str(),
                "Expand",
            ));
        }
        menu = menu.item(PopupItem::new(
            SemanticCommandId::VisualSaveHtml.as_str(),
            "Save as HTML",
        ));
        let source_label = if in_viewer
            && self
                .visuals
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.show_source)
        {
            "View preview"
        } else {
            "View source"
        };
        menu = menu.item(PopupItem::new(
            SemanticCommandId::VisualViewSource.as_str(),
            source_label,
        ));
        tx.popup_menu(menu, anchor, move |window: &mut Window, chosen, tx| {
            let Some(chosen) = chosen else {
                return;
            };
            match chosen {
                id if id == SemanticCommandId::VisualActivate.as_str() => {
                    if let Some(card_key) = activate_card.clone() {
                        window.dispatch_visual_activate(
                            card_key,
                            session.clone(),
                            visual.visual_id.clone(),
                            tx,
                        );
                    }
                }
                id if id == SemanticCommandId::VisualOpen.as_str() => {
                    window.dispatch_visual_open(
                        session.clone(),
                        visual.clone(),
                        returns_to.clone(),
                        tx,
                    );
                }
                id if id == SemanticCommandId::VisualSaveHtml.as_str() => {
                    window.dispatch_visual_save_html(
                        session.clone(),
                        visual.clone(),
                        in_viewer,
                        tx,
                    );
                }
                id if id == SemanticCommandId::VisualViewSource.as_str() => {
                    window.dispatch_visual_view_source(
                        session.clone(),
                        visual.clone(),
                        returns_to.clone(),
                        in_viewer,
                        tx,
                    );
                }
                _ => {}
            }
        });
    }

    /// Executes [`SemanticCommandId::VisualOpen`] against the staged visual
    /// target.
    pub(crate) fn run_visual_open_command(&mut self) -> bool {
        if let Some(target) = self.visuals.pending_open.take() {
            self.open_visual(
                target.session,
                target.visual,
                target.show_source,
                target.returns_to,
            );
            return true;
        }
        false
    }

    /// Executes [`SemanticCommandId::VisualSaveHtml`] against the staged visual
    /// target (or the open expanded viewer, or the latest published visual in
    /// the open Session).
    pub(crate) fn run_visual_save_html_command(&mut self, tx: &mut Tx) -> bool {
        let target = self.visuals.pending_action.take().or_else(|| {
            if let Some(viewer) = self.visuals.viewer.as_ref() {
                return Some(VisualActionTarget {
                    session: viewer.session.clone(),
                    visual: viewer.visual.clone(),
                    returns_to: viewer.returns_to.clone(),
                    in_viewer: true,
                });
            }
            let session = self.model.open().reference()?.clone();
            let snapshot = self.model.open().snapshot()?;
            let visual = SessionVisuals::of(snapshot)
                .entries()
                .last()?
                .visual
                .clone();
            Some(VisualActionTarget {
                session,
                visual,
                returns_to: None,
                in_viewer: false,
            })
        });
        let Some(target) = target else {
            return false;
        };
        let ask = self.visuals.begin_export(
            target.session,
            target.visual.visual_id,
            target.visual.title,
            target.in_viewer,
        );
        self.report_visual_feedback("Preparing standalone HTML…", target.in_viewer, false, tx);
        self.reply(vec![ask]);
        true
    }

    /// Handles `/export-visual` / `/export` submitted in the desktop composer.
    pub(crate) fn invoke_visual_save_html_slash(
        &mut self,
        text_arg: Option<String>,
        tx: &mut Tx,
    ) -> bool {
        let Some(session) = self.model.open().reference().cloned() else {
            return false;
        };
        let Some(snapshot) = self.model.open().snapshot() else {
            return false;
        };
        let visuals = SessionVisuals::of(snapshot);
        let visual = match visuals.select(text_arg.as_deref()) {
            Ok(entry) => entry.visual.clone(),
            Err(err) => {
                self.model.say(err.message());
                return false;
            }
        };
        self.dispatch_visual_save_html(session, visual, false, tx);
        true
    }

    /// Executes [`SemanticCommandId::VisualViewSource`] against the staged
    /// visual target (opening the viewer directly on source, or toggling source
    /// mode inside the currently open viewer).
    pub(crate) fn run_visual_view_source_command(&mut self) -> bool {
        let target = self.visuals.pending_action.take().or_else(|| {
            self.visuals
                .viewer
                .as_ref()
                .map(|viewer| VisualActionTarget {
                    session: viewer.session.clone(),
                    visual: viewer.visual.clone(),
                    returns_to: viewer.returns_to.clone(),
                    in_viewer: true,
                })
        });
        let Some(target) = target else {
            return false;
        };
        if target.in_viewer
            && let Some(viewer) = self.visuals.viewer.as_mut()
            && viewer.session == target.session
            && viewer.visual.visual_id == target.visual.visual_id
        {
            viewer.show_source = !viewer.show_source;
            viewer.status = None;
            let show_source = viewer.show_source;
            let key = VisualKey {
                session: target.session,
                visual_id: target.visual.visual_id,
            };
            if show_source {
                if let Some(ask) = self.visuals.ensure_source_fetched(key) {
                    self.reply(vec![ask]);
                }
            } else if let Some(ask) = self.visuals.ensure_fetched(key) {
                self.reply(vec![ask]);
            }
            return true;
        }
        self.open_visual(target.session, target.visual, true, target.returns_to);
        true
    }

    /// Executes [`SemanticCommandId::VisualCopySource`]: copies the currently
    /// viewed visual's loaded authored HTML source to the clipboard without
    /// ever executing it.
    pub(crate) fn run_visual_copy_source_command(&mut self, tx: &mut Tx) -> bool {
        let Some(viewer) = self.visuals.viewer.as_ref() else {
            return false;
        };
        let key = VisualKey {
            session: viewer.session.clone(),
            visual_id: viewer.visual.visual_id.clone(),
        };
        let Some(VisualSourceState::Ready(source)) = self.visuals.source_state(&key) else {
            return false;
        };
        let source_text = source.to_string();
        self.services.clipboard.copy(tx, source_text);
        self.report_visual_feedback("Copied source", true, false, tx);
        true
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

    /// Opens the full-window still/source viewer for `visual` in `session`,
    /// fetching its still preview or authored HTML source on demand.
    pub(crate) fn open_visual(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        show_source: bool,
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
            show_source,
            status: None,
            returns_to,
        });
        let ask = if show_source {
            self.visuals.ensure_source_fetched(key)
        } else {
            self.visuals.ensure_fetched(key)
        };
        if let Some(ask) = ask {
            self.reply(vec![ask]);
        }
    }

    /// Retries a failed still preview fetch for `(session, visual_id)`.
    pub(crate) fn retry_visual(&mut self, session: SessionReference, visual_id: VisualId) {
        if let Some(ask) = self.visuals.retry(VisualKey { session, visual_id }) {
            self.reply(vec![ask]);
        }
    }

    /// Retries a failed authored HTML source fetch for `(session, visual_id)`.
    pub(crate) fn retry_visual_source(&mut self, session: SessionReference, visual_id: VisualId) {
        if let Some(ask) = self.visuals.retry_source(VisualKey { session, visual_id }) {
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

    /// Lands a completed immutable document + asset bundle fetch from the
    /// runtime, announcing any failed on-demand activation so the reader knows
    /// why `"Load interactive"` returned for retry.
    pub(crate) fn land_visual_document(
        &mut self,
        request: VisualDocumentRequest,
        result: Result<VisualDocumentBundle, VisualDocumentFailure>,
        tx: &mut Tx,
    ) {
        let (_, failed_activation) = self.visuals.finish_document_fetch(request, result);
        if let Some(reason) = failed_activation {
            self.report_visual_feedback(
                format!("Could not load interactive visual: {reason}"),
                false,
                true,
                tx,
            );
        }
    }

    /// Stages `card_key` and dispatches [`SemanticCommandId::VisualRestart`]
    /// through [`Window::run_command`].
    pub(crate) fn dispatch_visual_restart(&mut self, card_key: String, tx: &mut Tx) {
        self.visuals.pending_restart = Some(card_key);
        let _ = self.run_command(SemanticCommandId::VisualRestart, tx);
    }

    /// Executes [`SemanticCommandId::VisualRestart`] against the staged inline
    /// visual card, reloading its published initial state and displaying the
    /// stored still until ready again.
    pub(crate) fn run_visual_restart_command(&mut self) -> bool {
        let Some(card_key) = self.visuals.pending_restart.take() else {
            return false;
        };
        let fallback_form = self.pinned().unwrap_or(Form::Light);
        self.visuals
            .restart_live(&card_key, self.theme, fallback_form)
    }

    /// Lands a completed standalone HTML export fetch from the runtime and
    /// opens the viewing device's native Save dialog (never auto-opening the
    /// saved file).
    pub(crate) fn land_visual_export(
        &mut self,
        request: VisualExportRequest,
        result: Result<VisualExportBytes, VisualExportFailure>,
        tx: &mut Tx,
    ) {
        let Some(pending) = self.visuals.take_pending_export(request) else {
            return;
        };
        if self.model.open().reference() != Some(&pending.session) {
            return;
        }
        match result {
            Ok(bytes) => {
                let save_request = SaveFileRequest {
                    title: "Save visual as HTML".to_owned(),
                    file_name: suggested_visual_export_filename(&pending.title),
                    filter_name: "HTML document".to_owned(),
                    extension: "html".to_owned(),
                };
                let in_viewer = pending.in_viewer;
                let immediate = self.services.save_file.save(
                    tx,
                    save_request,
                    bytes.0.to_vec(),
                    Box::new(move |window, outcome, tx| {
                        window.finish_visual_save(outcome, in_viewer, tx);
                    }),
                );
                if let Some(outcome) = immediate {
                    self.finish_visual_save(outcome, in_viewer, tx);
                }
            }
            Err(failure) => {
                self.report_visual_feedback(failure.message(), pending.in_viewer, true, tx);
            }
        }
    }

    fn finish_visual_save(&mut self, outcome: SaveOutcome, in_viewer: bool, tx: &mut Tx) {
        match outcome {
            SaveOutcome::Saved(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("visual.html");
                // Never auto-open the exported HTML file.
                self.report_visual_feedback(format!("Saved {name}"), in_viewer, false, tx);
            }
            SaveOutcome::Cancelled => {
                if in_viewer && let Some(viewer) = self.visuals.viewer.as_mut() {
                    viewer.status = None;
                }
            }
            SaveOutcome::Failed(err) => {
                self.report_visual_feedback(
                    format!("Could not save visual: {err}"),
                    in_viewer,
                    true,
                    tx,
                );
            }
        }
    }

    fn report_visual_feedback(
        &mut self,
        message: impl Into<String>,
        in_viewer: bool,
        assertive: bool,
        tx: &mut Tx,
    ) {
        let message = message.into();
        let live = if assertive {
            LiveRegion::Assertive
        } else {
            LiveRegion::Polite
        };
        if in_viewer && let Some(viewer) = self.visuals.viewer.as_mut() {
            viewer.status = Some(message.clone());
        } else {
            self.model.say(message.clone());
        }
        tx.announce(message, live);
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

    /// Advances background Rune image decodes, mounts ready interactive visual
    /// documents into [`NativeView`] slots, drains web view lifecycle events,
    /// closes the viewer and cancels pending exports if the open Session
    /// changed underneath them, and tears down instances when the host is
    /// unavailable.
    pub(crate) fn poll_visuals(&mut self, tx: &mut Tx) -> bool {
        let mut changed = self.visuals.poll_decoded();
        let open_session = self.model.open().reference().cloned();
        if let Some(viewer) = self.visuals.viewer.as_ref()
            && open_session.as_ref() != Some(&viewer.session)
        {
            self.visuals.close_viewer_quietly();
            changed = true;
        }
        if self.visuals.cancel_exports_not_in(open_session.as_ref()) {
            changed = true;
        }
        let fallback_form = self.pinned().unwrap_or(Form::Light);
        let display_mode = self.visual_display_mode();
        let (live_changed, failed_activations) = self.visuals.poll_live(
            open_session.as_ref(),
            display_mode,
            self.services.visual_host.as_mut(),
            self.theme,
            fallback_form,
        );
        changed |= live_changed;
        for reason in failed_activations {
            self.report_visual_feedback(
                format!("Could not load interactive visual: {reason}"),
                false,
                true,
                tx,
            );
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

    /// Collects lazy [`RuntimeRequest::FetchVisualStill`] (and, when the
    /// platform interactive visual host is available,
    /// [`RuntimeRequest::FetchVisualDocument`]) asks for every resolved placed
    /// visual or unplaced fallback visual in or near the Transcript's visible
    /// rows. Compact `publish_visual` Activity rows alone stay strictly
    /// on-demand until pressed.
    pub(crate) fn collect_visible_visual_asks(&mut self, asks: &mut Vec<Ask>) {
        let Some(session) = self.model.open().reference().cloned() else {
            self.visuals.visible_cards.clear();
            let _ = self.visuals.sync_open_session(None);
            return;
        };
        let _ = self.visuals.sync_open_session(Some(&session));
        let display_mode = self.visual_display_mode();
        let _ = self.visuals.apply_display_mode(display_mode);
        let Some(snapshot) = self.model.open().snapshot() else {
            self.visuals.visible_cards.clear();
            return;
        };
        let visuals = SessionVisuals::of(snapshot);
        if visuals.is_empty() {
            self.visuals.visible_cards.clear();
            return;
        }
        let row_count = self.model.transcript_rows().map_or(0, |rows| rows.len());
        let Some(range) = self.pictures.visible_row_range(&session, row_count) else {
            return;
        };
        let viewport_h = self.viewport[1];
        let mut discovered: Vec<VisibleVisualCard> = Vec::new();
        for at in range {
            self.model.read_transcript_row(at, |units| {
                for unit in units {
                    collect_unit_visible_visuals(
                        unit,
                        &session,
                        &visuals,
                        viewport_h,
                        &mut discovered,
                    );
                }
            });
        }
        self.visuals.visible_cards = discovered.clone();

        if self.replier.is_none() {
            return;
        }
        let host_available =
            self.services.visual_host.availability() == VisualHostAvailability::Available;
        for card in discovered {
            if let Some(ask) = self.visuals.ensure_fetched(card.key.clone()) {
                asks.push(ask);
            }
            if host_available
                && self.visuals.should_host_card(display_mode, &card.card_key)
                && let Some(ask) = self.visuals.ensure_document_fetched(card.key)
            {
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
    session: &SessionReference,
    visuals: &SessionVisuals,
    viewport_height: f32,
    out: &mut Vec<VisibleVisualCard>,
) {
    match unit {
        TranscriptUnit::UnplacedVisual {
            activity, visual, ..
        } => {
            let unit_key = UnitKey::UnplacedVisual(activity.id()).to_string();
            out.push(VisibleVisualCard {
                card_key: inline_card_key(&unit_key, 0),
                key: VisualKey {
                    session: session.clone(),
                    visual_id: visual.visual_id.clone(),
                },
                title: visual.title.clone(),
                initial_size: measured_inline_frame(&visual.measurements, viewport_height),
            });
        }
        TranscriptUnit::Message(message, _)
            if message.role == MessageRole::Agent && may_mention_visual_uri(&message.content) =>
        {
            let unit_key = UnitKey::Message(message.id).to_string();
            let mut visual_index = 0usize;
            for segment in segment_agent_message_visuals(&message.content, visuals) {
                if let MessageVisualSegmentKind::Visual(placed) = segment.kind {
                    let card_key = inline_card_key(&unit_key, visual_index);
                    visual_index += 1;
                    out.push(VisibleVisualCard {
                        card_key,
                        key: VisualKey {
                            session: session.clone(),
                            visual_id: placed.visual.visual_id,
                        },
                        title: placed.label,
                        initial_size: measured_inline_frame(
                            &placed.visual.measurements,
                            viewport_height,
                        ),
                    });
                }
            }
        }
        TranscriptUnit::TurnMember(inner) => {
            collect_unit_visible_visuals(inner, session, visuals, viewport_height, out);
        }
        _ => {}
    }
}

/// Renders one inline placed visual (between Agent Message paragraphs) or one
/// unplaced settled-Turn visual card with reserved measured dimensions, live
/// isolated [`NativeView`] once ready (falling back to the stored still while
/// loading or on unavailable/unsafe hosts), meaningful text alternative, and
/// accessible controls.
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
    let [max_w, preview_h] = measured_inline_frame(&visual.measurements, window.viewport[1]);
    let accessible_image_label = format!("{display_title} — {}", visual.description);
    let live_slot = window.visuals.live_slot(card_key);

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

    let more_key = inline_more_key(card_key);
    let more_session = session.clone();
    let more_visual = visual.clone();
    let more_card = card_key.to_owned();
    let more_return = more_key.clone();
    let more = Button::new("More")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.open_visual_menu(
                tx,
                more_return.clone(),
                VisualMenuTarget {
                    session: more_session.clone(),
                    visual: more_visual.clone(),
                    card_key: Some(more_card.clone()),
                    returns_to: Some(more_return.clone()),
                    in_viewer: false,
                },
            );
        })
        .build(kit)
        .key(more_key.clone())
        .label(format!("More actions for visual: {display_title}"))
        .tab_index(-1)
        .preserve_focus_on_press(true);

    let dimensions = format!(
        "{}×{} px",
        visual.measurements.viewport_width,
        visual
            .measurements
            .content_height
            .max(visual.measurements.captured_height)
    );
    let mut header = row()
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
        .child(text(dimensions).font(kit.ty.small).color(kit.c.text_faint));

    if window.can_activate_visual_card(card_key) {
        let activate_card = card_key.to_owned();
        let activate_session = session.clone();
        let activate_id = visual.visual_id.clone();
        let activate = Button::new("Load interactive")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_activate(
                    activate_card.clone(),
                    activate_session.clone(),
                    activate_id.clone(),
                    tx,
                );
            })
            .build(kit)
            .key(inline_activate_key(card_key))
            .label(format!("Load interactive visual: {display_title}"))
            .tab_index(-1)
            .preserve_focus_on_press(true);
        header = header.child(activate);
    } else if window.visuals.has_live_instance(card_key) {
        let restart_card = card_key.to_owned();
        let restart = Button::new("Restart")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_restart(restart_card.clone(), tx);
            })
            .build(kit)
            .key(inline_restart_key(card_key))
            .label(format!("Restart visual: {display_title}"))
            .tab_index(-1)
            .preserve_focus_on_press(true);
        header = header.child(restart);
    }
    header = header.child(expand).child(more);

    let body = if let Some((slot, true)) = live_slot {
        el().key(inline_live_key(card_key))
            .w_full()
            .max_w(max_w)
            .h(preview_h)
            .radius(kit.radius.md)
            .fill(kit.c.layer_02)
            .role("region")
            .label(accessible_image_label)
            .native_view(&slot)
    } else {
        let preview_key = inline_preview_key(card_key);
        let still_preview = match window.visuals.state_of(&key) {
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
        if let Some((slot, false)) = live_slot {
            // Keep the NativeView slot attached inside the reserved measured
            // frame while loading (inert for input/Tab; native web view hidden
            // via `set_revealed(false)`) so the web view loads at real non-zero
            // dimensions while the stored still remains visible and clickable.
            el().w_full()
                .max_w(max_w)
                .h(preview_h)
                .child(still_preview)
                .child(
                    el().key(inline_live_key(card_key))
                        .absolute(0.0, 0.0)
                        .w_full()
                        .h_full()
                        .radius(kit.radius.md)
                        .inert()
                        .native_view(&slot),
                )
        } else {
            still_preview
        }
    };

    let ctx_session = session.clone();
    let ctx_visual = visual.clone();
    let ctx_card = card_key.to_owned();
    let ctx_return = expand_key.to_owned();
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
        .on_secondary_press(
            move |window: &mut Window, press: PointerPress, tx: &mut Tx| {
                window.open_visual_menu(
                    tx,
                    press,
                    VisualMenuTarget {
                        session: ctx_session.clone(),
                        visual: ctx_visual.clone(),
                        card_key: Some(ctx_card.clone()),
                        returns_to: Some(ctx_return.clone()),
                        in_viewer: false,
                    },
                );
            },
        )
        .child(header)
        .child(body)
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

/// Pushes the full-window published visual still/source viewer into `layer`
/// when open.
pub(crate) fn view(window: &Window, styles: &Styles, reduced_motion: bool, layer: &mut Vec<El>) {
    let kit = &styles.kit;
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

    layer.push(
        el().key(VIEWER_SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(kit.c.scrim),
    );

    if viewer_state.show_source {
        let ready_source = match window.visuals.source_state(&key) {
            Some(VisualSourceState::Ready(src)) => Some(src),
            _ => None,
        };
        let body = match window.visuals.source_state(&key) {
            Some(VisualSourceState::Ready(source)) => {
                let code_el = if source.len() <= MAX_HIGHLIGHT_SOURCE_BYTES {
                    let highlights = Highlighter::builtin().highlight(Some("html"), &source);
                    let spans = styles.syntax.spans(&highlights, 0);
                    rich(source.to_string(), spans)
                        .font(kit.ty.mono)
                        .color(kit.c.text_base)
                        .selectable(true)
                } else {
                    text(source.to_string())
                        .font(kit.ty.mono)
                        .color(kit.c.text_base)
                        .selectable(true)
                };
                col()
                    .key(VIEWER_SOURCE_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .min_w(0.0)
                    .padding(14.0)
                    .radius(kit.radius.md)
                    .fill(kit.c.layer_01)
                    .border(1.0, kit.c.border_base)
                    .role("code")
                    .label(format!("HTML source: {}", visual.title))
                    .dir(rune::Direction::Ltr)
                    .scroll(ScrollSpec::default())
                    .child(col().w_full().min_w(0.0).scroll_x().child(code_el))
            }
            Some(VisualSourceState::Failed { message, .. }) => {
                let retry_session = viewer_state.session.clone();
                let retry_id = visual.visual_id.clone();
                let retry = Button::new(crate::transcript::TRY_AGAIN)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window| {
                        window.retry_visual_source(retry_session.clone(), retry_id.clone());
                    })
                    .build(kit)
                    .key(VIEWER_SOURCE_RETRY_KEY)
                    .label(format!("Try again, {}", visual.title));
                col()
                    .key(VIEWER_SOURCE_KEY)
                    .w_full()
                    .grow(1.0)
                    .center()
                    .gap(8.0)
                    .padding(20.0)
                    .radius(kit.radius.md)
                    .fill(kit.c.layer_01)
                    .border(1.0, kit.c.border_base)
                    .role("group")
                    .label(format!("HTML source: {}", visual.title))
                    .child(
                        text(message)
                            .key(VIEWER_SOURCE_ERROR_KEY)
                            .font(kit.ty.small_medium)
                            .color(kit.c.text_base)
                            .wrap(),
                    )
                    .child(retry)
            }
            Some(VisualSourceState::Loading) | None => col()
                .key(VIEWER_SOURCE_KEY)
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .padding(20.0)
                .radius(kit.radius.md)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .role("code")
                .label(format!("HTML source: {}", visual.title))
                .busy(true)
                .child(Spinner::new().size(18.0).color(kit.c.icon_muted).build(kit))
                .child(
                    text("Loading source…")
                        .font(kit.ty.small)
                        .color(kit.c.text_muted),
                ),
        };

        let ctx_session = viewer_state.session.clone();
        let ctx_visual = visual.clone();
        let ctx_return = viewer_state.returns_to.clone();
        let container = col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .gap(12.0)
            .items_center()
            .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                if is_mac_quit_or_close(window.platform, ev) {
                    if !tx.key_repeat() {
                        window.quit(tx);
                    }
                    return true;
                }
                if ev.key == rune::Key::Escape {
                    let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
                    return true;
                }
                false
            })
            .on_secondary_press(
                move |window: &mut Window, press: PointerPress, tx: &mut Tx| {
                    window.open_visual_menu(
                        tx,
                        press,
                        VisualMenuTarget {
                            session: ctx_session.clone(),
                            visual: ctx_visual.clone(),
                            card_key: None,
                            returns_to: ctx_return.clone(),
                            in_viewer: true,
                        },
                    );
                },
            )
            .child(header_card_inner(viewer_state, ready_source, kit))
            .child(
                col()
                    .w_full()
                    .max_w(960.0)
                    .grow(1.0)
                    .min_h(0.0)
                    .min_w(0.0)
                    .child(body),
            );
        layer.push(container);
        return;
    }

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

    let ctx_session = viewer_state.session.clone();
    let ctx_visual = visual.clone();
    let ctx_return = viewer_state.returns_to.clone();
    layer.push(
        preview
            .build(
                &window.visuals.viewer_zoom,
                kit,
                window.viewport,
                reduced_motion,
            )
            .on_secondary_press(
                move |window: &mut Window, press: PointerPress, tx: &mut Tx| {
                    window.open_visual_menu(
                        tx,
                        press,
                        VisualMenuTarget {
                            session: ctx_session.clone(),
                            visual: ctx_visual.clone(),
                            card_key: None,
                            returns_to: ctx_return.clone(),
                            in_viewer: true,
                        },
                    );
                },
            )
            .child(header_card(viewer_state, None, kit)),
    );
}

/// Prominent header card pinned over the visual still preview showing the
/// title, meaningful description, dimensions, Save as HTML, View source, and
/// close control.
fn header_card(viewer_state: &VisualViewer, ready_source: Option<Arc<str>>, kit: &Kit) -> El {
    row()
        .pin(Some(12.0), Some(12.0), Some(12.0), None)
        .justify_center()
        .child(header_card_inner(viewer_state, ready_source, kit))
}

fn header_card_inner(viewer_state: &VisualViewer, ready_source: Option<Arc<str>>, kit: &Kit) -> El {
    let visual = &viewer_state.visual;
    let dimensions = format!(
        "{}×{} px still",
        visual.measurements.viewport_width, visual.measurements.captured_height
    );
    let save_session = viewer_state.session.clone();
    let save_visual = visual.clone();
    let save_btn = Button::new("Save as HTML")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.dispatch_visual_save_html(save_session.clone(), save_visual.clone(), true, tx);
        })
        .build(kit)
        .key(VIEWER_SAVE_HTML_KEY)
        .label(format!("Save as HTML, {}", visual.title));

    let source_label = if viewer_state.show_source {
        "View preview"
    } else {
        "View source"
    };
    let source_session = viewer_state.session.clone();
    let source_visual = visual.clone();
    let source_return = viewer_state.returns_to.clone();
    let source_btn = Button::new(source_label)
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.dispatch_visual_view_source(
                source_session.clone(),
                source_visual.clone(),
                source_return.clone(),
                true,
                tx,
            );
        })
        .build(kit)
        .key(VIEWER_VIEW_SOURCE_KEY)
        .label(format!("{source_label}, {}", visual.title));

    let close = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label("Close visual")
        .on_press(|window: &mut Window, tx: &mut Tx| {
            let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
        })
        .build(kit)
        .key(VIEWER_CLOSE_KEY);

    let mut actions = row().gap(4.0).center_y().child(save_btn).child(source_btn);
    if ready_source.is_some() {
        let copy_btn = Button::new("Copy source")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|window: &mut Window, tx: &mut Tx| {
                let _ = window.run_command(SemanticCommandId::VisualCopySource, tx);
            })
            .build(kit)
            .key(VIEWER_COPY_SOURCE_KEY)
            .label(format!("Copy source, {}", visual.title));
        actions = actions.child(copy_btn);
    }
    actions = actions.child(close);

    let mut card = col()
        .key(VIEWER_HEADER_KEY)
        .w_full()
        .max_w(820.0)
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
                .child(actions),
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
    if let Some(status) = viewer_state.status.as_ref() {
        card = card.child(
            text(status.clone())
                .key(VIEWER_STATUS_KEY)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    card
}

#[cfg(test)]
mod tests;
