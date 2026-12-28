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
#[cfg(any(target_os = "linux", test))]
pub(crate) mod linux;
#[cfg(target_os = "macos")]
pub(crate) mod macos;
pub(crate) mod theme_css;
#[cfg(target_os = "windows")]
pub(crate) mod windows;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use rune::{
    Cursor, El, Icon, ImageCache, Key, KeyEvent, LiveRegion, Mods, NativeView, PointerPress,
    PopupAnchor, PopupItem, PopupMenu, ScrollSpec, Tx, Waker, col, el, rich, row, text,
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

use self::host::validate_png_bytes;
use self::theme_css::VisualThemeCss;
use crate::chords::is_mac_quit_or_close;
use crate::notice_strip::{NoticeAction, StripNotice, StripNoticeId, StripNoticeKind};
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

/// Element key for the `"More"` actions button inside a visual card keyed
/// `card_key`.
pub(crate) fn inline_more_key(card_key: &str) -> String {
    format!("{card_key}-more")
}

/// Element key for the hover/focus action bar inside a visual card keyed
/// `card_key`.
pub(crate) fn inline_actions_key(card_key: &str) -> String {
    format!("{card_key}-actions")
}

/// Element key for the `"Expand"` button belonging to visual card `card_key`.
pub(crate) fn inline_expand_key_for_card(card_key: &str) -> String {
    format!("{card_key}-expand")
}

/// Fallback placement key for a live visual opened directly from a compact
/// publication row or Markdown link when no inline card instance exists yet.
pub(crate) fn viewer_instance_key(visual_id: &VisualId) -> String {
    format!("viewer-{visual_id}")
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
    const SUFFIXES: &[&str] = &[
        "-activate",
        "-expand",
        "-more",
        "-restart",
        "-retry",
        "-live",
    ];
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

/// Maximum number of recently viewed offscreen live visual instances retained
/// (suspended where supported) per window across scrolling and session changes.
pub(crate) const MAX_RETAINED_OFFSCREEN_INSTANCES: usize = 3;

/// Element keys for the full-window visual viewer (live, still, or source).
pub(crate) const VIEWER_SCRIM_KEY: &str = "visual-viewer-scrim";
pub(crate) const VIEWER_DIALOG_KEY: &str = "visual-viewer-dialog";
pub(crate) const VIEWER_HEADER_KEY: &str = "visual-viewer-header";
pub(crate) const VIEWER_TITLE_KEY: &str = "visual-viewer-title";
pub(crate) const VIEWER_DESCRIPTION_KEY: &str = "visual-viewer-description";
pub(crate) const VIEWER_IMAGE_KEY: &str = "visual-viewer-image";
pub(crate) const VIEWER_LIVE_KEY: &str = "visual-viewer-live";
pub(crate) const VIEWER_ERROR_KEY: &str = "visual-viewer-error";
pub(crate) const VIEWER_RETRY_KEY: &str = "visual-viewer-retry";
pub(crate) const VIEWER_RESTART_KEY: &str = "visual-viewer-restart";
pub(crate) const VIEWER_MORE_KEY: &str = "visual-viewer-more";
pub(crate) const VIEWER_CLOSE_KEY: &str = "visual-viewer-close";
pub(crate) const VIEWER_SAVE_HTML_KEY: &str = "visual-viewer-save-html";
pub(crate) const VIEWER_COPY_IMAGE_KEY: &str = "visual-viewer-copy-image";
pub(crate) const VIEWER_SAVE_PNG_KEY: &str = "visual-viewer-save-png";
pub(crate) const VIEWER_VIEW_SOURCE_KEY: &str = "visual-viewer-view-source";
pub(crate) const VIEWER_COPY_SOURCE_KEY: &str = "visual-viewer-copy-source";
pub(crate) const VIEWER_SOURCE_KEY: &str = "visual-viewer-source";
pub(crate) const VIEWER_SOURCE_ERROR_KEY: &str = "visual-viewer-source-error";
pub(crate) const VIEWER_SOURCE_RETRY_KEY: &str = "visual-viewer-source-retry";
pub(crate) const VIEWER_STATUS_KEY: &str = "visual-viewer-status";
pub(crate) const VIEWER_STATUS_SAVE_HTML_KEY: &str = "visual-viewer-status-save-html";

/// Derives a cross-platform safe `.png` filename from a visual's title using
/// the same sanitization rules as standalone HTML export.
pub(crate) fn suggested_visual_png_filename(title: &str) -> String {
    let html = suggested_visual_export_filename(title);
    let stem = html.strip_suffix(".html").unwrap_or("visual");
    format!("{stem}.png")
}

/// Session-scoped identity for one cached published visual still.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct VisualKey {
    pub(crate) session: SessionReference,
    pub(crate) visual_id: VisualId,
}

/// Target metadata shared by inline card controls, context menus, staged
/// commands (`VisualSaveHtml`, `VisualViewSource`), and the expanded viewer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisualActionTarget {
    pub(crate) session: SessionReference,
    pub(crate) visual: PublishVisualResult,
    pub(crate) display_title: String,
    pub(crate) instance_key: String,
    pub(crate) returns_to: Option<String>,
    pub(crate) in_viewer: bool,
}

/// Which published visual the full-window viewer currently stands on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VisualViewer {
    pub(crate) session: SessionReference,
    pub(crate) visual: PublishVisualResult,
    pub(crate) display_title: String,
    /// Window-scoped live instance key resized in place for expansion/collapse.
    pub(crate) instance_key: String,
    /// Whether the viewer currently shows the non-executing authored HTML
    /// source instead of the live view / still preview.
    pub(crate) show_source: bool,
    /// Brief polite or assertive status feedback inside the viewer (e.g. save
    /// confirmation or error).
    pub(crate) status: Option<String>,
    /// When `true`, renders an explicit `"Save as HTML"` fallback button beside
    /// [`Self::status`] (used after a live PNG capture fails at runtime).
    pub(crate) status_offer_html: bool,
    /// Element key to return keyboard focus to when the viewer closes.
    pub(crate) returns_to: Option<String>,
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

/// Destination for a window-local live visual PNG snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VisualCaptureDestination {
    CopyImage,
    SavePng,
}

/// In-flight native live viewport PNG capture owned strictly by this window.
#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingVisualCapture {
    request_id: u64,
    session: SessionReference,
    visual: PublishVisualResult,
    instance_key: String,
    title: String,
    in_viewer: bool,
    destination: VisualCaptureDestination,
}

/// Estimates the initial live viewport dimensions when mounting directly inside
/// the expanded viewer.
fn expanded_viewer_frame(viewport: [f32; 2]) -> [f32; 2] {
    let w = (viewport[0] - 80.0).max(480.0);
    let h = (viewport[1] - 180.0).max(320.0);
    [w, h]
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
    /// Whether `slot` would hide the still beneath it while its page loads ([`VisualHost::slot_hides_still`]).
    slot_hides_still: bool,
    suspended: bool,
    input_capture: bool,
    last_visible_tick: u64,
    #[cfg(any(debug_assertions, test))]
    scene_seeded: bool,
}

pub(crate) struct PollLiveOutcome {
    pub(crate) changed: bool,
    pub(crate) escaped: Vec<String>,
    pub(crate) wheel_deltas: Vec<(String, f32, f32)>,
    pub(crate) failed_activations: Vec<String>,
    pub(crate) failed_instances: Vec<(String, String)>,
    pub(crate) captured: Vec<(String, u64, Result<Vec<u8>, String>)>,
    pub(crate) focus_expanded_live: bool,
}

/// Window-owned published visual still cache, immutable document bundle cache,
/// live interactive web view instances (with offscreen suspension and LRU
/// retention), in-flight export tracking, and full-window viewer state.
pub(crate) struct VisualStore {
    held: HeldImages<VisualKey, VisualStillRequest>,
    failures: HashMap<VisualKey, (String, bool)>,
    waker: Option<Waker>,
    live_revision: u64,
    next_doc_request: u64,
    next_visibility_tick: u64,
    doc_in_flight: HashMap<VisualDocumentRequest, VisualKey>,
    doc_pending_keys: HashSet<VisualKey>,
    doc_bundles: HashMap<VisualKey, VisualDocumentBundle>,
    doc_failures: HashMap<VisualKey, (String, bool)>,
    pending_exports: HashMap<VisualExportRequest, PendingVisualExport>,
    next_export_request: u64,
    pending_captures: HashMap<u64, PendingVisualCapture>,
    next_capture_request: u64,
    capture_failure_notices: u64,
    visible_cards: Vec<VisibleVisualCard>,
    display_mode: VisualDisplayMode,
    activated_cards: HashMap<String, VisualKey>,
    open_session_for_activations: Option<SessionReference>,
    live_instances: RefCell<HashMap<String, LiveVisualInstance>>,
    current_theme: RefCell<Option<VisualThemeCss>>,
    hovered_card: Option<String>,
    focused_card: Option<String>,
    interactive_focus: Option<String>,
    pub(crate) viewer: Option<VisualViewer>,
    pub(crate) viewer_zoom: ImageZoom,
    pending_open: Option<VisualViewer>,
    pending_activate: Option<VisualActivateTarget>,
    pending_restart: Option<String>,
    pending_action: Option<VisualActionTarget>,
    pending_focus: Option<String>,
    pending_copy_description: Option<String>,
    transcript_scroll: Rc<Cell<(f64, f64)>>,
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
            next_visibility_tick: 1,
            doc_in_flight: HashMap::new(),
            doc_pending_keys: HashSet::new(),
            doc_bundles: HashMap::new(),
            doc_failures: HashMap::new(),
            pending_exports: HashMap::new(),
            next_export_request: 1,
            pending_captures: HashMap::new(),
            next_capture_request: 1,
            capture_failure_notices: 0,
            visible_cards: Vec::new(),
            display_mode: VisualDisplayMode::default(),
            activated_cards: HashMap::new(),
            open_session_for_activations: None,
            live_instances: RefCell::new(HashMap::new()),
            current_theme: RefCell::new(None),
            hovered_card: None,
            focused_card: None,
            interactive_focus: None,
            viewer: None,
            viewer_zoom: ImageZoom::new(),
            pending_open: None,
            pending_activate: None,
            pending_restart: None,
            pending_action: None,
            pending_focus: None,
            pending_copy_description: None,
            transcript_scroll: Rc::new(Cell::new((0.0, 0.0))),
        }
    }

    /// Shared per-window observer updated by the Transcript viewport's
    /// `on_scroll_offset` hook so native [`VisualInstanceEvent::WheelDelta`]
    /// events forwarded from unfocused inline web views scroll the Transcript
    /// directly.
    pub(crate) fn transcript_scroll_observer(&self) -> Rc<Cell<(f64, f64)>> {
        Rc::clone(&self.transcript_scroll)
    }

    fn next_tick(&mut self) -> u64 {
        let tick = self.next_visibility_tick;
        self.next_visibility_tick = self.next_visibility_tick.wrapping_add(1).max(1);
        tick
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

    /// Drops any in-flight live viewport PNG captures whose Session is no
    /// longer open.
    fn cancel_captures_not_in(&mut self, open: Option<&SessionReference>) -> bool {
        let before = self.pending_captures.len();
        self.pending_captures
            .retain(|_, pending| open.is_some_and(|session| session == &pending.session));
        self.pending_captures.len() != before
    }

    /// Drops any in-flight live viewport PNG captures belonging to `instance_key`.
    fn cancel_captures_for_instance(&mut self, instance_key: &str) {
        self.pending_captures
            .retain(|_, pending| pending.instance_key != instance_key);
    }

    /// Drops any in-flight live viewport PNG captures initiated from the expanded viewer.
    fn cancel_viewer_captures(&mut self) {
        self.pending_captures
            .retain(|_, pending| !pending.in_viewer);
    }

    /// Removes and returns every in-flight live viewport PNG capture belonging
    /// to `instance_key` (used when an instance fails closed mid-capture).
    fn drain_captures_for_instance(&mut self, instance_key: &str) -> Vec<PendingVisualCapture> {
        let matching: Vec<u64> = self
            .pending_captures
            .iter()
            .filter(|(_, pending)| pending.instance_key == instance_key)
            .map(|(&id, _)| id)
            .collect();
        matching
            .into_iter()
            .filter_map(|id| self.pending_captures.remove(&id))
            .collect()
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

    /// The control that can hold the keys in place of the live page the element keyed `key` holds, on its card or in the
    /// viewer. `None` where that is no live page.
    pub(crate) fn control_beside_page(&self, key: &str) -> Option<String> {
        if key == VIEWER_LIVE_KEY {
            return Some(VIEWER_MORE_KEY.to_owned());
        }
        self.live_instances
            .borrow()
            .keys()
            .find(|card_key| inline_live_key(card_key) == key)
            .map(|card_key| inline_expand_key_for_card(card_key))
    }

    /// Whether `card_key`'s slot hides the still beneath it with nothing to show ([`VisualHost::slot_hides_still`]).
    fn slot_hides_still(&self, card_key: &str) -> bool {
        self.live_instances
            .borrow()
            .get(card_key)
            .is_some_and(|instance| instance.slot_hides_still)
    }

    /// Whether `card_key` currently has a ready live interactive instance.
    pub(crate) fn has_live_instance(&self, card_key: &str) -> bool {
        let instances = self.live_instances.borrow();
        instances
            .get(card_key)
            .is_some_and(|instance| matches!(instance.status, LiveVisualStatus::Ready))
    }

    /// Whether `card_key` currently has a ready, non-suspended live viewport
    /// that can be snapshotted without replaying JavaScript or substituting the
    /// stored still.
    pub(crate) fn has_live_capturable_instance(&self, card_key: &str) -> bool {
        let instances = self.live_instances.borrow();
        instances.get(card_key).is_some_and(|instance| {
            matches!(instance.status, LiveVisualStatus::Ready) && !instance.suspended
        })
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
                self.pending_captures.clear();
                self.interactive_focus = None;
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

    /// Reconciles per-session activation state when the open Session changes or
    /// closes so reopening a Session in On demand mode always starts on stills
    /// awaiting activation, while Interactive mode retains up to
    /// [`MAX_RETAINED_OFFSCREEN_INSTANCES`] suspended offscreen instances across
    /// Session changes.
    fn sync_open_session(&mut self, open_session: Option<&SessionReference>) -> bool {
        let mut changed = false;
        if self.open_session_for_activations.as_ref() != open_session {
            self.open_session_for_activations = open_session.cloned();
            if !self.activated_cards.is_empty() {
                self.activated_cards.clear();
                changed = true;
            }
        }
        if self.display_mode != VisualDisplayMode::Interactive {
            let dropped_instances = {
                let mut instances = self.live_instances.borrow_mut();
                let before = instances.len();
                instances.retain(|_, instance| open_session == Some(&instance.key.session));
                instances.len() != before
            };
            if dropped_instances {
                self.interactive_focus = None;
                changed = true;
            }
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

    /// Whether `card_key` is the live instance currently expanded in the
    /// full-window viewer (and not switched to source view).
    pub(crate) fn is_expanded_instance(&self, card_key: &str) -> bool {
        self.viewer
            .as_ref()
            .is_some_and(|viewer| !viewer.show_source && viewer.instance_key == card_key)
    }

    /// Whether `card_key` currently holds deliberate interactive focus
    /// (receiving wheel and keyboard input inline).
    pub(crate) fn is_interactively_focused(&self, card_key: &str) -> bool {
        self.interactive_focus.as_deref() == Some(card_key)
    }

    /// Whether any inline visual currently holds deliberate interactive focus.
    pub(crate) fn has_interactive_focus(&self) -> bool {
        self.interactive_focus.is_some()
    }

    /// Whether the hover/focus action bar for `card_key` is currently revealed.
    pub(crate) fn card_controls_revealed(&self, card_key: &str) -> bool {
        if self.hovered_card.as_deref() == Some(card_key)
            || self.focused_card.as_deref() == Some(card_key)
            || self.interactive_focus.as_deref() == Some(card_key)
        {
            return true;
        }
        #[cfg(any(debug_assertions, test))]
        if self
            .live_instances
            .borrow()
            .get(card_key)
            .is_some_and(|instance| instance.scene_seeded)
        {
            return true;
        }
        false
    }

    /// Tracks pointer hover over inline visual card `card_key`.
    pub(crate) fn set_hovered_card(&mut self, card_key: &str, hovered: bool) {
        let changed = if hovered {
            if self.hovered_card.as_deref() != Some(card_key) {
                self.hovered_card = Some(card_key.to_owned());
                true
            } else {
                false
            }
        } else if self.hovered_card.as_deref() == Some(card_key) {
            self.hovered_card = None;
            true
        } else {
            false
        };
        if changed {
            self.bump_live_revision();
        }
    }

    /// Tracks keyboard focus within inline visual card `card_key` (any control
    /// or its live interactive view).
    pub(crate) fn set_card_focus_within(&mut self, card_key: &str, within: bool) {
        let changed = if within {
            if self.focused_card.as_deref() != Some(card_key) {
                self.focused_card = Some(card_key.to_owned());
                true
            } else {
                false
            }
        } else if self.focused_card.as_deref() == Some(card_key) {
            self.focused_card = None;
            true
        } else {
            false
        };
        if changed {
            self.bump_live_revision();
        }
    }

    /// Updates deliberate interactive focus on inline visual `card_key` and
    /// immediately toggles native wheel/keyboard capture on its live view.
    pub(crate) fn set_interactive_focus(&mut self, card_key: &str, focused: bool) {
        let prev = self.interactive_focus.clone();
        let next = if focused {
            Some(card_key.to_owned())
        } else if prev.as_deref() == Some(card_key) {
            None
        } else {
            prev.clone()
        };
        if prev == next {
            return;
        }
        self.interactive_focus = next;
        {
            let mut instances = self.live_instances.borrow_mut();
            if let Some(old_key) = prev.as_deref()
                && old_key != card_key
                && !self.is_expanded_instance(old_key)
                && let Some(old_inst) = instances.get_mut(old_key)
            {
                old_inst.input_capture = false;
                if let Some(hosted) = old_inst.hosted.as_mut() {
                    hosted.set_input_capture(false);
                }
            }
            if !self.is_expanded_instance(card_key)
                && let Some(inst) = instances.get_mut(card_key)
            {
                inst.input_capture = focused;
                if let Some(hosted) = inst.hosted.as_mut() {
                    hosted.set_input_capture(focused);
                }
            }
        }
        self.bump_live_revision();
    }

    /// Finds an existing live instance key for `(session, visual_id)`, if any.
    fn existing_instance_key_for(&self, key: &VisualKey) -> Option<String> {
        let instances = self.live_instances.borrow();
        instances
            .iter()
            .find(|(_, inst)| {
                inst.key == *key && !matches!(inst.status, LiveVisualStatus::Failed(_))
            })
            .map(|(card_key, _)| card_key.clone())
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

    /// Reconciles visible vs offscreen window-scoped live visual instances,
    /// respecting `visuals.display` (`Interactive`, `OnDemand`, `Static`),
    /// suspending offscreen views where supported, retaining up to
    /// [`MAX_RETAINED_OFFSCREEN_INSTANCES`] recently viewed offscreen instances
    /// per window across scrolling and session changes, evicting offscreen
    /// instances under memory pressure, staging and mounting newly visible
    /// documents, and draining lifecycle events.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn poll_live(
        &mut self,
        open_session: Option<&SessionReference>,
        display_mode: VisualDisplayMode,
        awaiting_session_rows: bool,
        host: &mut dyn VisualHost,
        theme: Theme,
        fallback_form: Form,
        window_viewport: [f32; 2],
    ) -> PollLiveOutcome {
        let mut changed = self.apply_display_mode(display_mode);
        changed |= self.sync_open_session(open_session);
        let mut escaped = Vec::new();
        let mut failed_activations = Vec::new();
        let mut focus_expanded_live = false;

        if display_mode == VisualDisplayMode::Static {
            let mut instances = self.live_instances.borrow_mut();
            if !instances.is_empty() {
                instances.clear();
                drop(instances);
                self.interactive_focus = None;
                self.bump_live_revision();
                changed = true;
            }
            return PollLiveOutcome {
                changed,
                escaped,
                wheel_deltas: Vec::new(),
                failed_activations,
                failed_instances: Vec::new(),
                captured: Vec::new(),
                focus_expanded_live: false,
            };
        }

        if host.availability() != VisualHostAvailability::Available {
            let mut instances = self.live_instances.borrow_mut();
            let before = instances.len();
            #[cfg(any(debug_assertions, test))]
            instances.retain(|_, instance| {
                instance.scene_seeded && open_session == Some(&instance.key.session)
            });
            #[cfg(not(any(debug_assertions, test)))]
            instances.clear();
            let shrunk = instances.len() != before;
            let orphaned_keys: Vec<String> = self
                .pending_captures
                .values()
                .filter(|pending| !instances.contains_key(&pending.instance_key))
                .map(|pending| pending.instance_key.clone())
                .collect();
            drop(instances);
            let mut failed_instances = Vec::new();
            for card_key in orphaned_keys {
                if !failed_instances.iter().any(|(k, _)| k == &card_key) {
                    failed_instances.push((
                        card_key,
                        "The live visual became unavailable before capture finished.".to_owned(),
                    ));
                }
            }
            if shrunk {
                self.interactive_focus = None;
                self.bump_live_revision();
                changed = true;
            }
            return PollLiveOutcome {
                changed: changed || !failed_instances.is_empty(),
                escaped,
                wheel_deltas: Vec::new(),
                failed_activations,
                failed_instances,
                captured: Vec::new(),
                focus_expanded_live: false,
            };
        }

        // Build the exact set of currently visible/active live placement keys:
        // eligible onscreen inline cards in the open Session plus any open expanded viewer.
        let mut desired_cards: Vec<VisibleVisualCard> = self
            .visible_cards
            .iter()
            .filter(|card| {
                open_session == Some(&card.key.session)
                    && self.should_host_card(display_mode, &card.card_key)
            })
            .cloned()
            .collect();
        let expanded_key = self
            .viewer
            .as_ref()
            .filter(|viewer| {
                !viewer.show_source
                    && open_session == Some(&viewer.session)
                    && self.should_host_card(display_mode, &viewer.instance_key)
            })
            .map(|viewer| {
                if !desired_cards
                    .iter()
                    .any(|card| card.card_key == viewer.instance_key)
                {
                    desired_cards.push(VisibleVisualCard {
                        card_key: viewer.instance_key.clone(),
                        key: VisualKey {
                            session: viewer.session.clone(),
                            visual_id: viewer.visual.visual_id.clone(),
                        },
                        title: viewer.display_title.clone(),
                        initial_size: expanded_viewer_frame(window_viewport),
                    });
                }
                viewer.instance_key.clone()
            });
        let active_keys: HashSet<String> = desired_cards
            .iter()
            .map(|card| card.card_key.clone())
            .collect();

        // Under OS memory pressure, evict all offscreen cached instances while
        // keeping currently visible instances live.
        if host.poll_memory_pressure() {
            let mut instances = self.live_instances.borrow_mut();
            let before = instances.len();
            instances.retain(|card_key, _| active_keys.contains(card_key));
            if instances.len() != before {
                changed = true;
            }
        }

        // Reconcile visible vs offscreen suspension, focus capture, and prune
        // non-ready offscreen instances.
        let mut drop_offscreen_unready: Vec<String> = Vec::new();
        let mut to_clear_focus: Vec<String> = Vec::new();
        let mut newly_suspended_keys: Vec<String> = Vec::new();
        let mut newly_resumed_keys: Vec<String> = Vec::new();
        {
            let mut instances = self.live_instances.borrow_mut();
            let mut sorted_keys: Vec<String> = instances.keys().cloned().collect();
            sorted_keys.sort();
            for card_key in sorted_keys {
                let Some(instance) = instances.get_mut(&card_key) else {
                    continue;
                };
                if active_keys.contains(&card_key) {
                    if instance.suspended {
                        instance.suspended = false;
                        if let Some(hosted) = instance.hosted.as_mut() {
                            hosted.set_suspended(false);
                            if matches!(instance.status, LiveVisualStatus::Ready) {
                                hosted.set_revealed(true);
                            }
                        }
                        newly_resumed_keys.push(card_key.clone());
                        changed = true;
                    }
                    let want_capture = expanded_key.as_deref() == Some(card_key.as_str())
                        || self.interactive_focus.as_deref() == Some(card_key.as_str());
                    if instance.input_capture != want_capture {
                        instance.input_capture = want_capture;
                        if let Some(hosted) = instance.hosted.as_mut() {
                            hosted.set_input_capture(want_capture);
                        }
                        changed = true;
                    }
                } else {
                    #[cfg(any(debug_assertions, test))]
                    if instance.scene_seeded {
                        if open_session != Some(&instance.key.session) {
                            drop_offscreen_unready.push(card_key.clone());
                        }
                        continue;
                    }
                    if !matches!(instance.status, LiveVisualStatus::Ready) {
                        drop_offscreen_unready.push(card_key.clone());
                        to_clear_focus.push(card_key.clone());
                        continue;
                    }
                    if !instance.suspended {
                        instance.suspended = true;
                        instance.input_capture = false;
                        if let Some(hosted) = instance.hosted.as_mut() {
                            hosted.set_input_capture(false);
                            hosted.set_revealed(false);
                            hosted.set_suspended(true);
                        }
                        newly_suspended_keys.push(card_key.clone());
                        to_clear_focus.push(card_key.clone());
                        changed = true;
                    }
                }
            }
            for key in &drop_offscreen_unready {
                if instances.remove(key).is_some() {
                    changed = true;
                }
            }
        }
        for card_key in newly_resumed_keys {
            let tick = self.next_tick();
            if let Some(instance) = self.live_instances.borrow_mut().get_mut(&card_key) {
                instance.last_visible_tick = tick;
            }
        }
        for card_key in newly_suspended_keys {
            let tick = self.next_tick();
            if let Some(instance) = self.live_instances.borrow_mut().get_mut(&card_key) {
                instance.last_visible_tick = tick;
            }
        }
        for card_key in to_clear_focus {
            if self.interactive_focus.as_deref() == Some(card_key.as_str()) {
                self.interactive_focus = None;
            }
            if self.hovered_card.as_deref() == Some(card_key.as_str()) {
                self.hovered_card = None;
            }
            if self.focused_card.as_deref() == Some(card_key.as_str()) {
                self.focused_card = None;
            }
        }

        // Enforce the per-window cap of recently viewed offscreen instances (LRU),
        // deferring during the transitional attach/first-layout frames of a Session
        // switch so a cached visual belonging to the target Session is never evicted
        // right before it becomes visible again.
        if !awaiting_session_rows {
            let mut instances = self.live_instances.borrow_mut();
            let mut offscreen: Vec<(u64, String)> = instances
                .iter()
                .filter(|(card_key, instance)| {
                    if active_keys.contains(*card_key) {
                        return false;
                    }
                    #[cfg(any(debug_assertions, test))]
                    if instance.scene_seeded {
                        return false;
                    }
                    let _ = instance;
                    true
                })
                .map(|(card_key, instance)| (instance.last_visible_tick, card_key.clone()))
                .collect();
            if offscreen.len() > MAX_RETAINED_OFFSCREEN_INSTANCES {
                offscreen.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let to_evict = offscreen.len() - MAX_RETAINED_OFFSCREEN_INSTANCES;
                for (_, evict_key) in offscreen.into_iter().take(to_evict) {
                    if instances.remove(&evict_key).is_some() {
                        changed = true;
                    }
                }
            }
        }

        // Promote awaiting slots whose platform containers have been laid out
        // and attached to the window so `mount` sees non-zero measured bounds.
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
                    if !active_keys.contains(card_key)
                        || !self.should_host_card(display_mode, card_key)
                    {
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
                let want_capture = expanded_key.as_deref() == Some(card_key.as_str())
                    || self.interactive_focus.as_deref() == Some(card_key.as_str());
                let mut instances = self.live_instances.borrow_mut();
                match mounted {
                    Ok(mut hosted) => {
                        if let Some(instance) = instances.get_mut(&card_key) {
                            instance.input_capture = want_capture;
                            if want_capture {
                                hosted.set_input_capture(true);
                            }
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

        // Stage newly desired eligible visible cards into `AwaitingContainer` so
        // Rune lays out and attaches their `NativeView` slot at its reserved
        // frame before `VisualHost::mount` runs on the following frame.
        let to_stage: Vec<VisibleVisualCard> = {
            let instances = self.live_instances.borrow();
            desired_cards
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
            for card in to_stage {
                let tick = self.next_tick();
                let want_capture = expanded_key.as_deref() == Some(card.card_key.as_str())
                    || self.interactive_focus.as_deref() == Some(card.card_key.as_str());
                self.live_instances.borrow_mut().insert(
                    card.card_key,
                    LiveVisualInstance {
                        key: card.key,
                        slot: NativeView::new(),
                        hosted: None,
                        status: LiveVisualStatus::AwaitingContainer {
                            title: card.title,
                            initial_size: card.initial_size,
                        },
                        slot_hides_still: host.slot_hides_still(),
                        suspended: false,
                        input_capture: want_capture,
                        last_visible_tick: tick,
                        #[cfg(any(debug_assertions, test))]
                        scene_seeded: false,
                    },
                );
            }
            self.bump_live_revision();
            if let Some(waker) = &self.waker {
                waker();
            }
            changed = true;
        }

        // Drain readiness / escape / wheel / capture / failure events from mounted web views.
        let mut status_changed = false;
        let mut failed_on_demand_cards: Vec<(String, String)> = Vec::new();
        let mut failed_instances: Vec<(String, String)> = Vec::new();
        let mut failed_keys: Vec<String> = Vec::new();
        let mut wheel_deltas: Vec<(String, f32, f32)> = Vec::new();
        let mut captured: Vec<(String, u64, Result<Vec<u8>, String>)> = Vec::new();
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
                            let is_expanded = expanded_key.as_deref() == Some(card_key.as_str());
                            if is_expanded {
                                instance.input_capture = true;
                            }
                            if let Some(hosted) = instance.hosted.as_mut() {
                                if instance.suspended {
                                    hosted.set_revealed(false);
                                    hosted.set_suspended(true);
                                } else {
                                    hosted.set_input_capture(instance.input_capture);
                                    hosted.set_revealed(true);
                                }
                            }
                            if !matches!(instance.status, LiveVisualStatus::Ready) {
                                instance.status = LiveVisualStatus::Ready;
                                status_changed = true;
                                if is_expanded && !instance.suspended {
                                    focus_expanded_live = true;
                                }
                            }
                        }
                        VisualInstanceEvent::EscapePressed => {
                            escaped.push(card_key.clone());
                        }
                        VisualInstanceEvent::WheelDelta { dx, dy } => {
                            wheel_deltas.push((card_key.clone(), dx, dy));
                        }
                        VisualInstanceEvent::Captured { request_id, result } => {
                            captured.push((card_key.clone(), request_id, result));
                        }
                        VisualInstanceEvent::Failed(reason) => {
                            // Fail closed: tear down the native web view and fall back to the still.
                            instance.hosted = None;
                            failed_instances.push((card_key.clone(), reason.clone()));
                            if display_mode == VisualDisplayMode::OnDemand {
                                failed_on_demand_cards.push((card_key.clone(), reason));
                            } else {
                                instance.status = LiveVisualStatus::Failed(reason);
                            }
                            instance.suspended = false;
                            instance.input_capture = false;
                            failed_keys.push(card_key.clone());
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
        for key in failed_keys {
            if self.interactive_focus.as_deref() == Some(key.as_str()) {
                self.interactive_focus = None;
            }
        }
        // Fail any in-flight capture whose live instance was evicted (e.g. LRU
        // or OS memory pressure) or suspended mid-capture rather than hanging.
        {
            let instances = self.live_instances.borrow();
            let mut seen: HashSet<String> = failed_instances
                .iter()
                .map(|(card_key, _)| card_key.clone())
                .collect();
            for pending in self.pending_captures.values() {
                if seen.contains(&pending.instance_key) {
                    continue;
                }
                let still_capturable = instances.get(&pending.instance_key).is_some_and(|inst| {
                    matches!(inst.status, LiveVisualStatus::Ready) && !inst.suspended
                });
                if !still_capturable {
                    seen.insert(pending.instance_key.clone());
                    failed_instances.push((
                        pending.instance_key.clone(),
                        "The live visual was unloaded before capture finished.".to_owned(),
                    ));
                    status_changed = true;
                }
            }
        }
        if changed || status_changed {
            self.bump_live_revision();
            changed = true;
        }

        PollLiveOutcome {
            changed,
            escaped,
            wheel_deltas,
            failed_activations,
            failed_instances,
            captured,
            focus_expanded_live,
        }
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
        let expanded = self.is_expanded_instance(card_key);
        let restarted = {
            let mut instances = self.live_instances.borrow_mut();
            if let Some(instance) = instances.get_mut(card_key)
                && let Some(hosted) = instance.hosted.as_mut()
            {
                if instance.suspended {
                    hosted.set_suspended(false);
                    instance.suspended = false;
                }
                instance.input_capture = expanded;
                hosted.set_input_capture(expanded);
                hosted.set_revealed(false);
                hosted.restart(&theme_css);
                instance.status = LiveVisualStatus::Loading;
                true
            } else {
                false
            }
        };
        if restarted {
            self.cancel_captures_for_instance(card_key);
            if !expanded && self.interactive_focus.as_deref() == Some(card_key) {
                self.interactive_focus = None;
            }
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
        self.pending_captures.clear();
        self.activated_cards.clear();
        self.open_session_for_activations = None;
        self.pending_activate = None;
        self.hovered_card = None;
        self.focused_card = None;
        self.interactive_focus = None;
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
    pub(crate) fn clear_transient_failures_for_origin(&mut self, origin: &shaman_protocol::Origin) {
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
        if let Some(viewer) = self.viewer.take() {
            self.cancel_viewer_captures();
            self.viewer_zoom.reset();
            if let Some(instance) = self
                .live_instances
                .borrow_mut()
                .get_mut(&viewer.instance_key)
            {
                instance.input_capture = false;
                if let Some(hosted) = instance.hosted.as_mut() {
                    hosted.set_input_capture(false);
                }
            }
            self.bump_live_revision();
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
        for pending in self.pending_captures.values_mut() {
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
        let tick = self.next_tick();
        self.live_instances.borrow_mut().insert(
            card_key,
            LiveVisualInstance {
                key: VisualKey { session, visual_id },
                slot: NativeView::new(),
                hosted: None,
                status: LiveVisualStatus::Ready,
                slot_hides_still: false,
                suspended: false,
                input_capture: false,
                last_visible_tick: tick,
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

    /// Whether `instance_key` currently has a live, visible, non-suspended
    /// viewport whose native host reliably captures live PNG snapshots.
    pub(crate) fn can_capture_live_visual(&self, instance_key: &str) -> bool {
        self.services.visual_host.availability() == VisualHostAvailability::Available
            && self.services.visual_host.supports_live_capture()
            && self.visual_display_mode() != VisualDisplayMode::Static
            && self.visuals.has_live_capturable_instance(instance_key)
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
    /// through [`Window::run_command`], reusing any existing live instance for
    /// that visual in this window when opened from a compact publication row or
    /// Markdown link.
    pub(crate) fn dispatch_visual_open(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        returns_to: Option<String>,
        tx: &mut Tx,
    ) {
        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        let instance_key = self
            .visuals
            .existing_instance_key_for(&key)
            .unwrap_or_else(|| viewer_instance_key(&visual.visual_id));
        let display_title = visual.title.clone();
        self.dispatch_visual_open_instance(
            session,
            visual,
            display_title,
            instance_key,
            returns_to,
            tx,
        );
    }

    /// Stages a specific window-scoped placement (`instance_key`) and dispatches
    /// [`SemanticCommandId::VisualOpen`] through [`Window::run_command`] so
    /// expansion and collapse resize the exact same live web view.
    pub(crate) fn dispatch_visual_open_instance(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        display_title: String,
        instance_key: String,
        returns_to: Option<String>,
        tx: &mut Tx,
    ) {
        self.visuals.pending_open = Some(VisualViewer {
            session,
            visual,
            display_title,
            instance_key,
            show_source: false,
            status: None,
            status_offer_html: false,
            returns_to,
        });
        let _ = self.run_command(SemanticCommandId::VisualOpen, tx);
    }

    /// Stages `target` and dispatches [`SemanticCommandId::VisualCopyImage`]
    /// through [`Window::run_command`].
    pub(crate) fn dispatch_visual_copy_image(&mut self, target: VisualActionTarget, tx: &mut Tx) {
        self.visuals.pending_action = Some(target);
        let _ = self.run_command(SemanticCommandId::VisualCopyImage, tx);
    }

    /// Stages `target` and dispatches [`SemanticCommandId::VisualSavePng`]
    /// through [`Window::run_command`].
    pub(crate) fn dispatch_visual_save_png(&mut self, target: VisualActionTarget, tx: &mut Tx) {
        self.visuals.pending_action = Some(target);
        let _ = self.run_command(SemanticCommandId::VisualSavePng, tx);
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
        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        let instance_key = self
            .visuals
            .existing_instance_key_for(&key)
            .unwrap_or_else(|| viewer_instance_key(&visual.visual_id));
        let display_title = visual.title.clone();
        self.visuals.pending_action = Some(VisualActionTarget {
            session,
            visual,
            display_title,
            instance_key,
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
        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        let instance_key = self
            .visuals
            .existing_instance_key_for(&key)
            .unwrap_or_else(|| viewer_instance_key(&visual.visual_id));
        let display_title = visual.title.clone();
        self.visuals.pending_action = Some(VisualActionTarget {
            session,
            visual,
            display_title,
            instance_key,
            returns_to,
            in_viewer,
        });
        let _ = self.run_command(SemanticCommandId::VisualViewSource, tx);
    }

    /// Opens the popup menu of visual actions (`Load interactive` when awaiting
    /// on-demand activation, `Expand`, `Restart`, `Save as HTML`, `View source`,
    /// `Focus visual`, `Copy description`) from a compact publication row or
    /// viewer.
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
        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        let instance_key = card_key.unwrap_or_else(|| {
            self.visuals
                .existing_instance_key_for(&key)
                .unwrap_or_else(|| viewer_instance_key(&visual.visual_id))
        });
        let display_title = visual.title.clone();
        let action_target = VisualActionTarget {
            session,
            visual,
            display_title,
            instance_key,
            returns_to,
            in_viewer,
        };
        self.open_visual_context_menu(anchor, action_target, in_viewer, tx);
    }

    /// Executes [`SemanticCommandId::VisualOpen`] against the staged visual
    /// target.
    pub(crate) fn run_visual_open_command(&mut self, tx: &mut Tx) -> bool {
        if let Some(target) = self.visuals.pending_open.take() {
            self.open_visual_instance(
                target.session,
                target.visual,
                target.display_title,
                target.instance_key,
                target.show_source,
                target.returns_to,
                Some(tx),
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
                    display_title: viewer.display_title.clone(),
                    instance_key: viewer.instance_key.clone(),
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
            let instance_key = viewer_instance_key(&visual.visual_id);
            let display_title = visual.title.clone();
            Some(VisualActionTarget {
                session,
                visual,
                display_title,
                instance_key,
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
                    display_title: viewer.display_title.clone(),
                    instance_key: viewer.instance_key.clone(),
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
            viewer.status_offer_html = false;
            let show_source = viewer.show_source;
            if show_source {
                self.visuals.cancel_viewer_captures();
            }
            let key = VisualKey {
                session: target.session,
                visual_id: target.visual.visual_id,
            };
            self.visuals.bump_live_revision();
            if show_source {
                if let Some(ask) = self.visuals.ensure_source_fetched(key) {
                    self.reply(vec![ask]);
                }
            } else if let Some(ask) = self.visuals.ensure_fetched(key) {
                self.reply(vec![ask]);
            }
            return true;
        }
        self.open_visual_instance(
            target.session,
            target.visual,
            target.display_title,
            target.instance_key,
            true,
            target.returns_to,
            None,
        );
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

    /// Executes [`SemanticCommandId::VisualCopyImage`]: captures the current
    /// live viewport of the staged (or expanded) interactive visual as a PNG
    /// image and writes it to this machine's clipboard. Never substitutes the
    /// published still.
    pub(crate) fn run_visual_copy_image_command(&mut self, tx: &mut Tx) -> bool {
        self.run_visual_capture_command(VisualCaptureDestination::CopyImage, tx)
    }

    /// Executes [`SemanticCommandId::VisualSavePng`]: captures the current live
    /// viewport of the staged (or expanded) interactive visual as a PNG image
    /// and saves it on this viewing device via the native Save dialog. Never
    /// substitutes the published still.
    pub(crate) fn run_visual_save_png_command(&mut self, tx: &mut Tx) -> bool {
        self.run_visual_capture_command(VisualCaptureDestination::SavePng, tx)
    }

    fn run_visual_capture_command(
        &mut self,
        destination: VisualCaptureDestination,
        tx: &mut Tx,
    ) -> bool {
        let target = self.visuals.pending_action.take().or_else(|| {
            self.visuals
                .viewer
                .as_ref()
                .filter(|viewer| !viewer.show_source)
                .map(|viewer| VisualActionTarget {
                    session: viewer.session.clone(),
                    visual: viewer.visual.clone(),
                    display_title: viewer.display_title.clone(),
                    instance_key: viewer.instance_key.clone(),
                    returns_to: viewer.returns_to.clone(),
                    in_viewer: true,
                })
        });
        let Some(target) = target else {
            return false;
        };
        if self.model.open().reference() != Some(&target.session) {
            return false;
        }
        if target.in_viewer
            && self.visuals.viewer.as_ref().is_none_or(|viewer| {
                viewer.show_source || viewer.instance_key != target.instance_key
            })
        {
            return false;
        }
        if !self.can_capture_live_visual(&target.instance_key) {
            return false;
        }

        let request_id = self.visuals.next_capture_request;
        self.visuals.next_capture_request =
            self.visuals.next_capture_request.wrapping_add(1).max(1);
        let pending = PendingVisualCapture {
            request_id,
            session: target.session.clone(),
            visual: target.visual.clone(),
            instance_key: target.instance_key.clone(),
            title: target.visual.title.clone(),
            in_viewer: target.in_viewer,
            destination,
        };

        let start_result = {
            let mut instances = self.visuals.live_instances.borrow_mut();
            match instances.get_mut(&target.instance_key) {
                Some(instance)
                    if matches!(instance.status, LiveVisualStatus::Ready)
                        && !instance.suspended =>
                {
                    match instance.hosted.as_mut() {
                        Some(hosted) => hosted.capture_png(request_id),
                        None => Err("Live visual capture is unavailable on this host.".to_owned()),
                    }
                }
                _ => Err("The live visual is not currently visible to capture.".to_owned()),
            }
        };

        match start_result {
            Ok(()) => {
                self.notices
                    .withdraw_kind(&StripNoticeKind::VisualCaptureFailure);
                if target.in_viewer
                    && let Some(viewer) = self.visuals.viewer.as_mut()
                {
                    viewer.status_offer_html = false;
                }
                self.visuals.pending_captures.insert(request_id, pending);
                true
            }
            Err(err) => {
                self.handle_visual_capture_failure(&pending, err, tx);
                true
            }
        }
    }

    fn finish_live_visual_capture(
        &mut self,
        card_key: &str,
        request_id: u64,
        result: Result<Vec<u8>, String>,
        tx: &mut Tx,
    ) {
        let Some(pending) = self.visuals.pending_captures.remove(&request_id) else {
            return;
        };
        if pending.instance_key != card_key
            || self.model.open().reference() != Some(&pending.session)
        {
            return;
        }
        if pending.in_viewer
            && self.visuals.viewer.as_ref().is_none_or(|viewer| {
                viewer.show_source
                    || viewer.session != pending.session
                    || viewer.instance_key != pending.instance_key
            })
        {
            return;
        }
        let png = match result.and_then(|bytes| validate_png_bytes(&bytes).map(|_| bytes)) {
            Ok(png) => png,
            Err(err) => {
                self.handle_visual_capture_failure(&pending, err, tx);
                return;
            }
        };

        self.notices
            .withdraw_kind(&StripNoticeKind::VisualCaptureFailure);
        if pending.in_viewer
            && let Some(viewer) = self.visuals.viewer.as_mut()
        {
            viewer.status_offer_html = false;
        }

        match pending.destination {
            VisualCaptureDestination::CopyImage => {
                self.services.clipboard.copy_image(tx, png);
                let msg = if pending.in_viewer {
                    "Copied image"
                } else {
                    "Copied visual image"
                };
                self.report_visual_feedback(msg, pending.in_viewer, false, tx);
            }
            VisualCaptureDestination::SavePng => {
                let save_request = SaveFileRequest {
                    title: "Save visual as PNG".to_owned(),
                    file_name: suggested_visual_png_filename(&pending.title),
                    filter_name: "PNG image".to_owned(),
                    extension: "png".to_owned(),
                };
                let in_viewer = pending.in_viewer;
                let immediate = self.services.save_file.save(
                    tx,
                    save_request,
                    png,
                    Box::new(move |window, outcome, tx| {
                        window.finish_visual_png_save(outcome, in_viewer, tx);
                    }),
                );
                if let Some(outcome) = immediate {
                    self.finish_visual_png_save(outcome, in_viewer, tx);
                }
            }
        }
    }

    fn finish_visual_png_save(&mut self, outcome: SaveOutcome, in_viewer: bool, tx: &mut Tx) {
        match outcome {
            SaveOutcome::Saved(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("visual.png");
                self.report_visual_feedback(format!("Saved {name}"), in_viewer, false, tx);
            }
            SaveOutcome::Cancelled => {
                if in_viewer && let Some(viewer) = self.visuals.viewer.as_mut() {
                    viewer.status = None;
                    viewer.status_offer_html = false;
                }
            }
            SaveOutcome::Failed(err) => {
                self.report_visual_feedback(
                    format!("Could not save visual PNG: {err}"),
                    in_viewer,
                    true,
                    tx,
                );
            }
        }
    }

    fn handle_visual_capture_failure(
        &mut self,
        pending: &PendingVisualCapture,
        err: String,
        tx: &mut Tx,
    ) {
        let trimmed = err.trim();
        let punctuated = if trimmed.ends_with(['.', '!', '?']) {
            trimmed.to_owned()
        } else if trimmed.is_empty() {
            "Snapshot failed.".to_owned()
        } else {
            format!("{trimmed}.")
        };
        let message =
            format!("Could not capture live visual: {punctuated} Save as standalone HTML instead.");
        if pending.in_viewer
            && let Some(viewer) = self.visuals.viewer.as_mut()
            && viewer.session == pending.session
            && viewer.instance_key == pending.instance_key
        {
            viewer.status = Some(message.clone());
            viewer.status_offer_html = true;
            self.visuals.bump_live_revision();
            tx.announce(message, LiveRegion::Assertive);
            return;
        }
        self.visuals.capture_failure_notices =
            self.visuals.capture_failure_notices.saturating_add(1);
        let id = self.visuals.capture_failure_notices;
        self.notices.raise(StripNotice {
            kind: StripNoticeKind::VisualCaptureFailure,
            id: StripNoticeId::VisualCaptureFailure(id),
            severity: shaman_client_model::notice::NoticeSeverity::Warning,
            text: message.clone(),
            action: Some(NoticeAction::SaveVisualHtml {
                session: pending.session.clone(),
                visual: Box::new(pending.visual.clone()),
            }),
        });
        tx.announce(message, LiveRegion::Assertive);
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

    /// Opens the full-window viewer (live, still, or non-executing source) for
    /// `visual` in `session`, fetching its still preview, document, or source
    /// on demand if not already cached.
    pub(crate) fn open_visual(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        show_source: bool,
        returns_to: Option<String>,
    ) {
        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        let display_title = visual.title.clone();
        let instance_key = self
            .visuals
            .existing_instance_key_for(&key)
            .unwrap_or_else(|| viewer_instance_key(&visual.visual_id));
        self.open_visual_instance(
            session,
            visual,
            display_title,
            instance_key,
            show_source,
            returns_to,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_visual_instance(
        &mut self,
        session: SessionReference,
        visual: PublishVisualResult,
        display_title: String,
        instance_key: String,
        show_source: bool,
        returns_to: Option<String>,
        tx: Option<&mut Tx>,
    ) {
        // Never stack competing media lightboxes.
        if self.pictures.viewer.take().is_some() {
            self.pictures.viewer_zoom.reset();
        }
        self.forge_media.close_lightbox_quietly();
        self.mermaid.close_viewer_quietly();

        // Release any inline interactive focus before handing focus immediately
        // to the expanded view.
        if let Some(prev_focus) = self.visuals.interactive_focus.take()
            && (show_source || prev_focus != instance_key)
            && let Some(prev_inst) = self
                .visuals
                .live_instances
                .borrow_mut()
                .get_mut(&prev_focus)
        {
            prev_inst.input_capture = false;
            if let Some(hosted) = prev_inst.hosted.as_mut() {
                hosted.set_input_capture(false);
            }
        }

        let key = VisualKey {
            session: session.clone(),
            visual_id: visual.visual_id.clone(),
        };
        let display_mode = self.visual_display_mode();
        let should_host =
            !show_source && self.visuals.should_host_card(display_mode, &instance_key);
        let has_live_slot = if !should_host {
            false
        } else {
            let mut instances = self.visuals.live_instances.borrow_mut();
            if let Some(inst) = instances.get_mut(&instance_key) {
                if inst.suspended {
                    inst.suspended = false;
                    if let Some(hosted) = inst.hosted.as_mut() {
                        hosted.set_suspended(false);
                        if matches!(inst.status, LiveVisualStatus::Ready) {
                            hosted.set_revealed(true);
                        }
                    }
                }
                inst.input_capture = true;
                if let Some(hosted) = inst.hosted.as_mut() {
                    hosted.set_input_capture(true);
                }
                !matches!(inst.status, LiveVisualStatus::Failed(_))
            } else {
                false
            }
        };

        let is_live_ready = self.visuals.has_live_instance(&instance_key);
        self.visuals.viewer_zoom.reset();
        self.visuals.viewer = Some(VisualViewer {
            session,
            visual,
            display_title,
            instance_key,
            show_source,
            status: None,
            status_offer_html: false,
            returns_to,
        });
        self.visuals.bump_live_revision();

        let mut asks = Vec::new();
        if show_source {
            if let Some(ask) = self.visuals.ensure_source_fetched(key) {
                asks.push(ask);
            }
        } else {
            if let Some(ask) = self.visuals.ensure_fetched(key.clone()) {
                asks.push(ask);
            }
            if should_host
                && self.services.visual_host.availability() == VisualHostAvailability::Available
                && let Some(ask) = self.visuals.ensure_document_fetched(key)
            {
                asks.push(ask);
            }
        }
        if !asks.is_empty() {
            self.reply(asks);
        }

        if let Some(tx) = tx
            && has_live_slot
            && is_live_ready
        {
            // Expanded views receive input immediately without requiring a click-in.
            self.composer.focused = false;
            self.queue.focused = false;
            self.sidebar.search.focused = false;
            tx.focus_when_shown(VIEWER_LIVE_KEY, false);
        }
    }

    /// Stages `card_key` and dispatches [`SemanticCommandId::VisualFocus`]
    /// through [`Window::run_command`].
    pub(crate) fn dispatch_visual_focus(&mut self, card_key: String, tx: &mut Tx) {
        self.visuals.pending_focus = Some(card_key);
        let _ = self.run_command(SemanticCommandId::VisualFocus, tx);
    }

    /// Executes [`SemanticCommandId::VisualFocus`], deliberately focusing the
    /// staged inline interactive visual so wheel and keyboard input route to it
    /// until `Escape` releases focus.
    pub(crate) fn run_visual_focus_command(&mut self, tx: &mut Tx) -> bool {
        let Some(card_key) = self.visuals.pending_focus.take() else {
            return false;
        };
        if !self.visuals.has_live_instance(&card_key) {
            return false;
        }
        self.queue.focused = false;
        self.surface_entered_from_view(shaman_client_model::keys::FocusedSurface::Transcript);
        self.visuals.set_interactive_focus(&card_key, true);
        tx.focus_when_shown(inline_live_key(&card_key), false);
        true
    }

    /// Executes [`SemanticCommandId::VisualFocusRelease`], releasing deliberate
    /// interactive focus from the active inline visual and returning wheel
    /// scrolling to the Transcript and keyboard focus back to the visual card's
    /// controls in Rune.
    pub(crate) fn run_visual_focus_release_command(&mut self, tx: &mut Tx) -> bool {
        let Some(card_key) = self.visuals.interactive_focus.take() else {
            return false;
        };
        {
            let mut instances = self.visuals.live_instances.borrow_mut();
            if let Some(inst) = instances.get_mut(&card_key)
                && !self.visuals.is_expanded_instance(&card_key)
            {
                inst.input_capture = false;
                if let Some(hosted) = inst.hosted.as_mut() {
                    hosted.set_input_capture(false);
                }
            }
        }
        self.queue.focused = false;
        self.surface_entered_from_view(shaman_client_model::keys::FocusedSurface::Transcript);
        self.visuals.bump_live_revision();
        tx.focus_when_shown(inline_expand_key_for_card(&card_key), true);
        true
    }

    /// Stages `description` and dispatches
    /// [`SemanticCommandId::VisualCopyDescription`] through
    /// [`Window::run_command`].
    pub(crate) fn dispatch_visual_copy_description(&mut self, description: String, tx: &mut Tx) {
        self.visuals.pending_copy_description = Some(description);
        let _ = self.run_command(SemanticCommandId::VisualCopyDescription, tx);
    }

    /// Executes [`SemanticCommandId::VisualCopyDescription`], copying the
    /// staged visual description to the clipboard.
    pub(crate) fn run_visual_copy_description_command(&mut self, tx: &mut Tx) -> bool {
        let Some(description) = self.visuals.pending_copy_description.take() else {
            return false;
        };
        self.services.clipboard.copy(tx, description);
        tx.announce("Copied visual description", LiveRegion::Polite);
        true
    }

    /// Opens the visual context / More actions menu anchored to a secondary
    /// press or button key, using semantic command IDs for every action.
    pub(crate) fn open_visual_context_menu(
        &mut self,
        anchor: impl Into<PopupAnchor>,
        target: VisualActionTarget,
        in_viewer: bool,
        tx: &mut Tx,
    ) {
        let selected = tx
            .text_selection()
            .map(|selection| self.copy_selection_text(selection))
            .filter(|selected| !selected.is_empty());
        let has_live = self.visuals.has_live_instance(&target.instance_key);
        let is_focused = self.visuals.is_interactively_focused(&target.instance_key);
        let can_activate = !in_viewer
            && !target.instance_key.starts_with("viewer-")
            && self.can_activate_visual_card(&target.instance_key);
        let showing_source = in_viewer
            && self
                .visuals
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.show_source);
        let can_capture = !showing_source && self.can_capture_live_visual(&target.instance_key);
        let source_label = if showing_source {
            "View preview"
        } else {
            "View source"
        };

        let mut menu = PopupMenu::new();
        if selected.is_some() {
            menu = menu
                .item(PopupItem::new(
                    crate::transcript::COPY.0,
                    crate::transcript::COPY.1,
                ))
                .separator();
        }
        if can_activate {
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
        if has_live {
            menu = menu.item(PopupItem::new(
                SemanticCommandId::VisualRestart.as_str(),
                "Restart",
            ));
        }
        if can_capture {
            menu = menu
                .item(PopupItem::new(
                    SemanticCommandId::VisualCopyImage.as_str(),
                    "Copy image",
                ))
                .item(PopupItem::new(
                    SemanticCommandId::VisualSavePng.as_str(),
                    "Save as PNG",
                ));
        }
        menu = menu
            .item(PopupItem::new(
                SemanticCommandId::VisualSaveHtml.as_str(),
                "Save as HTML",
            ))
            .item(PopupItem::new(
                SemanticCommandId::VisualViewSource.as_str(),
                source_label,
            ));
        if !in_viewer && has_live {
            menu = menu.separator().item(if is_focused {
                PopupItem::new(
                    SemanticCommandId::VisualFocusRelease.as_str(),
                    "Release visual focus",
                )
            } else {
                PopupItem::new(SemanticCommandId::VisualFocus.as_str(), "Focus visual")
            });
        }
        menu = menu.separator().item(PopupItem::new(
            SemanticCommandId::VisualCopyDescription.as_str(),
            "Copy description",
        ));
        if in_viewer {
            menu = menu.separator().item(PopupItem::new(
                SemanticCommandId::VisualViewerClose.as_str(),
                "Close",
            ));
        }

        tx.popup_menu(menu, anchor, move |window: &mut Window, picked, tx| {
            let Some(id) = picked else {
                return;
            };
            if id == crate::transcript::COPY.0 {
                if let Some(copied) = selected.clone() {
                    window.services.clipboard.copy(tx, copied);
                }
                return;
            }
            if id == SemanticCommandId::VisualActivate.as_str() {
                window.dispatch_visual_activate(
                    target.instance_key.clone(),
                    target.session.clone(),
                    target.visual.visual_id.clone(),
                    tx,
                );
            } else if id == SemanticCommandId::VisualOpen.as_str() {
                window.dispatch_visual_open_instance(
                    target.session.clone(),
                    target.visual.clone(),
                    target.display_title.clone(),
                    target.instance_key.clone(),
                    target.returns_to.clone(),
                    tx,
                );
            } else if id == SemanticCommandId::VisualRestart.as_str() {
                window.dispatch_visual_restart(target.instance_key.clone(), tx);
            } else if id == SemanticCommandId::VisualCopyImage.as_str() {
                window.dispatch_visual_copy_image(target.clone(), tx);
            } else if id == SemanticCommandId::VisualSavePng.as_str() {
                window.dispatch_visual_save_png(target.clone(), tx);
            } else if id == SemanticCommandId::VisualSaveHtml.as_str() {
                window.dispatch_visual_save_html(
                    target.session.clone(),
                    target.visual.clone(),
                    in_viewer,
                    tx,
                );
            } else if id == SemanticCommandId::VisualViewSource.as_str() {
                window.dispatch_visual_view_source(
                    target.session.clone(),
                    target.visual.clone(),
                    target.returns_to.clone(),
                    in_viewer,
                    tx,
                );
            } else if id == SemanticCommandId::VisualViewerClose.as_str() {
                let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
            } else if id == SemanticCommandId::VisualFocus.as_str() {
                window.dispatch_visual_focus(target.instance_key.clone(), tx);
            } else if id == SemanticCommandId::VisualFocusRelease.as_str() {
                let _ = window.run_command(SemanticCommandId::VisualFocusRelease, tx);
            } else if id == SemanticCommandId::VisualCopyDescription.as_str() {
                window.dispatch_visual_copy_description(target.visual.description.clone(), tx);
            }
        });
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
                    viewer.status_offer_html = false;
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
            viewer.status_offer_html = false;
        } else {
            self.model.say(message.clone());
        }
        tx.announce(message, live);
    }

    /// Closes the visual viewer (collapsing any live view back into its inline
    /// card without reloading) and restores keyboard focus to the triggering
    /// control (or main foot).
    pub(crate) fn close_visual_viewer(&mut self, tx: &mut Tx) {
        let Some(viewer) = self.visuals.viewer.take() else {
            return;
        };
        self.visuals.cancel_viewer_captures();
        self.visuals.viewer_zoom.reset();
        if let Some(instance) = self
            .visuals
            .live_instances
            .borrow_mut()
            .get_mut(&viewer.instance_key)
        {
            instance.input_capture = false;
            if let Some(hosted) = instance.hosted.as_mut() {
                hosted.set_input_capture(false);
            }
        }
        self.visuals.bump_live_revision();
        if let Some(key) = viewer.returns_to {
            self.queue.focused = false;
            self.surface_entered_from_view(shaman_client_model::keys::FocusedSurface::Transcript);
            tx.focus_when_shown(key, true);
        } else {
            self.focus_main_foot(tx);
        }
    }

    /// Advances background Rune image decodes, reconciles window-scoped live
    /// visual visibility / display mode / offscreen suspension / LRU retention /
    /// memory pressure eviction, mounts ready documents into [`NativeView`]
    /// slots, drains web view lifecycle events (including bare `Escape`),
    /// cancels pending exports if the open Session changed, and closes any
    /// stale viewer.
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
        if self.visuals.cancel_captures_not_in(open_session.as_ref()) {
            changed = true;
        }
        self.notices
            .withdraw_visual_capture_not_in(open_session.as_ref());
        let fallback_form = self.pinned().unwrap_or(Form::Light);
        let display_mode = self.visual_display_mode();
        let row_count = self.model.transcript_rows().map_or(0, |rows| rows.len());
        let awaiting_session_rows = open_session.as_ref().is_some_and(|session| {
            self.model.open().snapshot().is_none()
                || self
                    .pictures
                    .exact_visible_row_range(session, row_count)
                    .is_none()
        });
        let outcome = self.visuals.poll_live(
            open_session.as_ref(),
            display_mode,
            awaiting_session_rows,
            self.services.visual_host.as_mut(),
            self.theme,
            fallback_form,
            self.viewport,
        );
        changed |= outcome.changed;
        for (card_key, reason) in outcome.failed_instances {
            for pending in self.visuals.drain_captures_for_instance(&card_key) {
                self.handle_visual_capture_failure(&pending, reason.clone(), tx);
                changed = true;
            }
        }
        for (card_key, request_id, result) in outcome.captured {
            self.finish_live_visual_capture(&card_key, request_id, result, tx);
            changed = true;
        }
        for reason in outcome.failed_activations {
            self.report_visual_feedback(
                format!("Could not load interactive visual: {reason}"),
                false,
                true,
                tx,
            );
        }
        if outcome.focus_expanded_live {
            self.composer.focused = false;
            self.queue.focused = false;
            self.sidebar.search.focused = false;
            tx.focus_when_shown(VIEWER_LIVE_KEY, false);
        }
        if !self.visuals.viewer_open()
            && let Some(session) = open_session.as_ref()
        {
            let mut total_dy = 0.0_f64;
            for (card_key, _dx, dy) in outcome.wheel_deltas {
                if !self.visuals.is_expanded_instance(&card_key)
                    && !self.visuals.is_interactively_focused(&card_key)
                {
                    total_dy += f64::from(dy);
                }
            }
            if total_dy != 0.0 {
                let (cur_y, max_y) = self.visuals.transcript_scroll.get();
                let next_y = (cur_y - total_dy).clamp(0.0, max_y);
                self.visuals.transcript_scroll.set((next_y, max_y));
                let vp = crate::transcript::viewport_key(session);
                if total_dy > 0.0 {
                    tx.release_stick_bottom(vp.clone());
                }
                tx.scroll_to_y_f64(vp, next_y);
                changed = true;
            }
        }
        for escaped_key in outcome.escaped {
            if self
                .visuals
                .viewer
                .as_ref()
                .is_some_and(|viewer| viewer.instance_key == escaped_key)
            {
                let _ = self.run_command(SemanticCommandId::VisualViewerClose, tx);
                changed = true;
            } else if self.visuals.interactive_focus.as_deref() == Some(escaped_key.as_str()) {
                let _ = self.run_command(SemanticCommandId::VisualFocusRelease, tx);
                changed = true;
            }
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
    /// visual or unplaced fallback visual in the Transcript's visible rows.
    /// Compact `publish_visual` Activity rows alone stay strictly on-demand
    /// until pressed. Returns `true` when the set of visible inline cards
    /// changed so offscreen suspension and remounts reconcile immediately.
    pub(crate) fn collect_visible_visual_asks(&mut self, asks: &mut Vec<Ask>) -> bool {
        let prev_keys: Vec<String> = self
            .visuals
            .visible_cards
            .iter()
            .map(|c| c.card_key.clone())
            .collect();
        let Some(session) = self.model.open().reference().cloned() else {
            self.visuals.visible_cards.clear();
            let _ = self.visuals.sync_open_session(None);
            return !prev_keys.is_empty();
        };
        let _ = self.visuals.sync_open_session(Some(&session));
        let display_mode = self.visual_display_mode();
        let _ = self.visuals.apply_display_mode(display_mode);
        let Some(snapshot) = self.model.open().snapshot() else {
            self.visuals.visible_cards.clear();
            return !prev_keys.is_empty();
        };
        let visuals = SessionVisuals::of(snapshot);
        if visuals.is_empty() {
            self.visuals.visible_cards.clear();
            return !prev_keys.is_empty();
        }
        let row_count = self.model.transcript_rows().map_or(0, |rows| rows.len());
        let Some(exact_range) = self.pictures.exact_visible_row_range(&session, row_count) else {
            return false;
        };
        let viewport_h = self.viewport[1];
        let mut visible_now: Vec<VisibleVisualCard> = Vec::new();
        for at in exact_range {
            self.model.read_transcript_row(at, |units| {
                for unit in units {
                    collect_unit_visible_visuals(
                        unit,
                        &session,
                        &visuals,
                        viewport_h,
                        &mut visible_now,
                    );
                }
            });
        }
        let new_keys: Vec<String> = visible_now.iter().map(|c| c.card_key.clone()).collect();
        let visible_changed = prev_keys != new_keys;
        self.visuals.visible_cards = visible_now.clone();

        if self.replier.is_none() {
            return visible_changed;
        }
        let host_available =
            self.services.visual_host.availability() == VisualHostAvailability::Available;
        for card in visible_now {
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
        // Also prefetch still previews (not live web views) for rows in the
        // near-viewport margin so fast scrolling always shows the still first.
        if let Some(prefetch_range) = self.pictures.visible_row_range(&session, row_count) {
            let mut nearby: Vec<VisibleVisualCard> = Vec::new();
            for at in prefetch_range {
                self.model.read_transcript_row(at, |units| {
                    for unit in units {
                        collect_unit_visible_visuals(
                            unit,
                            &session,
                            &visuals,
                            viewport_h,
                            &mut nearby,
                        );
                    }
                });
            }
            for card in nearby {
                if let Some(ask) = self.visuals.ensure_fetched(card.key) {
                    asks.push(ask);
                }
            }
        }
        visible_changed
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

/// Handles inline visual keyboard shortcuts when focus rests on one of a card's
/// action buttons (`e` Expand, `r` Restart).
fn handle_inline_visual_action_key(
    window: &mut Window,
    ev: &KeyEvent,
    target: &VisualActionTarget,
    tx: &mut Tx,
) -> bool {
    if window.overlay_open() || ev.mods != Mods::default() {
        return false;
    }
    match &ev.key {
        Key::Text(ch) if ch == "e" || ch == "E" => {
            if !tx.key_repeat() {
                window.dispatch_visual_open_instance(
                    target.session.clone(),
                    target.visual.clone(),
                    target.display_title.clone(),
                    target.instance_key.clone(),
                    target.returns_to.clone(),
                    tx,
                );
            }
            true
        }
        Key::Text(ch)
            if (ch == "r" || ch == "R")
                && window.visuals.has_live_instance(&target.instance_key) =>
        {
            if !tx.key_repeat() {
                window.dispatch_visual_restart(target.instance_key.clone(), tx);
            }
            true
        }
        _ => false,
    }
}

/// Remembers the button `key` as the Transcript's stop once it takes the keys, so leaving the palette comes back to it.
fn noting_focus(
    session: &SessionReference,
    key: &str,
) -> impl Fn(&mut Window, bool, &mut Tx) + 'static {
    let session = session.clone();
    let key = key.to_owned();
    move |window, focused, _| {
        if focused {
            window
                .transcript_focus
                .note_focused(session.clone(), key.clone());
        }
    }
}

/// `still` in `frame` with the slot its page loads in, at the still's full size and out of reach of the pointer and
/// keyboard. The slot lies over the still, or beneath it where it would hide it: Rune shows none of a slot that
/// something is drawn over, and attaches and sizes it all the same.
fn with_loading_slot(
    frame: El,
    still: El,
    window: &Window,
    card_key: &str,
    slot: &NativeView,
    key: String,
    kit: &Kit,
) -> El {
    let slot = el()
        .key(key)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .radius(kit.radius.md)
        .inert()
        .native_view(slot);
    if window.visuals.slot_hides_still(card_key) {
        frame.child(slot).child(still)
    } else {
        frame.child(still).child(slot)
    }
}

/// `live`, which holds the slot of a page that is ready, with the still beneath a slot that would hide it. The still is
/// what then shows where such a slot is not drawn yet, or is hidden behind a menu.
fn over_its_still(live: El, window: &Window, card_key: &str, key: &VisualKey) -> El {
    match window.visuals.state_of(key) {
        PictureState::Ready(image) if window.visuals.slot_hides_still(card_key) => {
            live.pixels(image.pixels())
        }
        _ => live,
    }
}

/// Renders one inline placed visual (between Agent Message paragraphs) or one
/// unplaced settled-Turn visual card with reserved measured dimensions, live
/// isolated [`NativeView`] once ready (falling back to the stored still while
/// loading or on unavailable/unsafe hosts), hover/focus/context-menu actions
/// (`Expand`, `Restart`, `More`), scroll-priority gating until deliberate
/// focus, and meaningful text alternative.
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
    let is_expanded = window.visuals.is_expanded_instance(card_key);
    let live_slot = if is_expanded {
        None
    } else {
        window.visuals.live_slot(card_key)
    };
    let controls_revealed = window.visuals.card_controls_revealed(card_key);
    let interactively_focused = window.visuals.is_interactively_focused(card_key);
    let action_target = VisualActionTarget {
        session: session.clone(),
        visual: visual.clone(),
        display_title: display_title.to_owned(),
        instance_key: card_key.to_owned(),
        returns_to: Some(expand_key.to_owned()),
        in_viewer: false,
    };

    let open_target = action_target.clone();
    let expand_key_target = action_target.clone();
    let expand = Button::new("Expand")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.dispatch_visual_open_instance(
                open_target.session.clone(),
                open_target.visual.clone(),
                open_target.display_title.clone(),
                open_target.instance_key.clone(),
                open_target.returns_to.clone(),
                tx,
            );
        })
        .build(kit)
        .key(expand_key.to_owned())
        .label(format!("Expand visual: {display_title}"))
        .tab_index(-1)
        .preserve_focus_on_press(true)
        .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            handle_inline_visual_action_key(window, ev, &expand_key_target, tx)
        })
        .on_focus_change(noting_focus(session, expand_key));

    let more_key = inline_more_key(card_key);
    let more_anchor = more_key.clone();
    let more_target = action_target.clone();
    let more_key_target = action_target.clone();
    let more = Button::new("More")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.open_visual_context_menu(more_anchor.clone(), more_target.clone(), false, tx);
        })
        .build(kit)
        .key(more_key.clone())
        .label(format!("More actions for visual: {display_title}"))
        .tab_index(-1)
        .preserve_focus_on_press(true)
        .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            handle_inline_visual_action_key(window, ev, &more_key_target, tx)
        })
        .on_focus_change(noting_focus(session, &more_key));

    let dimensions = format!(
        "{}×{} px",
        visual.measurements.viewport_width,
        visual
            .measurements
            .content_height
            .max(visual.measurements.captured_height)
    );
    let mut actions = row().key(inline_actions_key(card_key)).gap(4.0).center_y();
    if !controls_revealed {
        actions = actions.group_opacity(0.0, 1.0);
    }
    if window.visuals.has_live_instance(card_key) {
        let restart_card = card_key.to_owned();
        let restart_key_target = action_target.clone();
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
            .preserve_focus_on_press(true)
            .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                handle_inline_visual_action_key(window, ev, &restart_key_target, tx)
            });
        actions = actions.child(restart);
    }
    actions = actions.child(expand).child(more);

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
    }
    header = header.child(actions);

    let body = if let Some((slot, true)) = live_slot {
        let focus_card = card_key.to_owned();
        let wheel_card = card_key.to_owned();
        let key_card = card_key.to_owned();
        let mut live = el()
            .key(inline_live_key(card_key))
            .w_full()
            .max_w(max_w)
            .h(preview_h)
            .radius(kit.radius.md)
            .fill(kit.c.layer_02)
            .role("region")
            .label(accessible_image_label)
            .focusable(true)
            .focus_on_press()
            .on_focus_change(move |window: &mut Window, focused: bool, _| {
                window.visuals.set_interactive_focus(&focus_card, focused);
            })
            .on_wheel(move |window: &mut Window, _, _| {
                // Prioritize transcript scrolling until deliberate focus gives
                // wheel input to the visual.
                window.visuals.is_interactively_focused(&wheel_card)
            })
            .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                if !window.visuals.is_interactively_focused(&key_card) {
                    return false;
                }
                if ev.key == Key::Escape && ev.mods == Mods::default() {
                    if !tx.key_repeat() {
                        let _ = window.run_command(SemanticCommandId::VisualFocusRelease, tx);
                    }
                    return true;
                }
                if ev.key == Key::Tab {
                    return false;
                }
                true
            })
            .native_view(&slot);
        if interactively_focused {
            live = live.border(1.5, kit.c.border_focus);
        }
        over_its_still(live, window, card_key, &key)
    } else {
        let preview_key = inline_preview_key(card_key);
        let still_preview = match window.visuals.state_of(&key) {
            PictureState::Ready(image) => {
                let press_target = action_target.clone();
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
                        window.dispatch_visual_open_instance(
                            press_target.session.clone(),
                            press_target.visual.clone(),
                            press_target.display_title.clone(),
                            press_target.instance_key.clone(),
                            press_target.returns_to.clone(),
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
                let press_target = action_target.clone();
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
                        window.dispatch_visual_open_instance(
                            press_target.session.clone(),
                            press_target.visual.clone(),
                            press_target.display_title.clone(),
                            press_target.instance_key.clone(),
                            press_target.returns_to.clone(),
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
            with_loading_slot(
                el().w_full().max_w(max_w).h(preview_h),
                still_preview,
                window,
                card_key,
                &slot,
                inline_live_key(card_key),
                kit,
            )
        } else {
            still_preview
        }
    };

    let hover_card = card_key.to_owned();
    let within_card = card_key.to_owned();
    let ctx_target = action_target;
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
        .hover_group()
        .on_hover_change(move |window: &mut Window, over: bool, _| {
            window.visuals.set_hovered_card(&hover_card, over);
        })
        .on_focus_within_change(move |window: &mut Window, within: bool, _| {
            window.visuals.set_card_focus_within(&within_card, within);
        })
        .on_secondary_press(move |window: &mut Window, press, tx| {
            window.open_visual_context_menu(press, ctx_target.clone(), false, tx);
        })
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

/// Pushes the full-window published visual viewer (live interactive, zoomable
/// still fallback, or non-executing HTML source) into `layer` when open.
///
/// When not viewing source and a live interactive instance exists for
/// `viewer.instance_key`, mounts that **exact same** [`NativeView`] resized into
/// the expanded modal so JS state, filters, camera position, and animations
/// survive expansion and collapse intact while receiving input immediately.
pub(crate) fn view(window: &Window, styles: &Styles, reduced_motion: bool, layer: &mut Vec<El>) {
    let kit = &styles.kit;
    let Some(viewer_state) = window.visuals.viewer.as_ref() else {
        return;
    };
    if window.model.open().reference() != Some(&viewer_state.session) {
        return;
    }
    let visual = &viewer_state.visual;
    let display_title = &viewer_state.display_title;
    let key = VisualKey {
        session: viewer_state.session.clone(),
        visual_id: visual.visual_id.clone(),
    };
    let accessible_image_label = format!("{display_title} — {}", visual.description);
    let viewer_target = VisualActionTarget {
        session: viewer_state.session.clone(),
        visual: visual.clone(),
        display_title: display_title.clone(),
        instance_key: viewer_state.instance_key.clone(),
        returns_to: viewer_state.returns_to.clone(),
        in_viewer: true,
    };

    if !viewer_state.show_source
        && let Some((slot, ready)) = window.visuals.live_slot(&viewer_state.instance_key)
    {
        let can_capture = ready && window.can_capture_live_visual(&viewer_state.instance_key);
        let header = live_viewer_header(viewer_state, ready, can_capture, &viewer_target, kit);
        let body = if ready {
            let live = el()
                .key(VIEWER_LIVE_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .radius(kit.radius.md)
                .fill(kit.c.layer_02)
                .role("region")
                .label(accessible_image_label)
                .focusable(true)
                .focus_on_press()
                .on_wheel(|_: &mut Window, _, _| true)
                .native_view(&slot);
            over_its_still(live, window, &viewer_state.instance_key, &key)
        } else {
            let still_backdrop = match window.visuals.state_of(&key) {
                PictureState::Ready(image) => el()
                    .key(VIEWER_IMAGE_KEY)
                    .w_full()
                    .h_full()
                    .radius(kit.radius.md)
                    .fill(kit.c.layer_02)
                    .role("image")
                    .label(accessible_image_label)
                    .pixels(image.pixels()),
                PictureState::Loading | PictureState::Failed => col()
                    .key(VIEWER_IMAGE_KEY)
                    .w_full()
                    .h_full()
                    .center()
                    .radius(kit.radius.md)
                    .fill(kit.c.layer_02)
                    .role("image")
                    .label(accessible_image_label)
                    .busy(true)
                    .child(Spinner::new().size(20.0).color(kit.c.icon_muted).build(kit)),
            };
            with_loading_slot(
                el().w_full().grow(1.0).min_h(0.0),
                still_backdrop,
                window,
                &viewer_state.instance_key,
                &slot,
                VIEWER_LIVE_KEY.to_owned(),
                kit,
            )
        };

        let ctx_target = viewer_target;
        let dialog = col()
            .key(VIEWER_DIALOG_KEY)
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .gap(10.0)
            .padding(14.0)
            .radius(kit.radius.lg)
            .fill(kit.c.bg_base)
            .border(1.0, kit.c.border_base)
            .role("dialog")
            .label(display_title.clone())
            .modal_tx(true, |window: &mut Window, tx: &mut Tx| {
                let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
            })
            .on_secondary_press(move |window: &mut Window, press, tx| {
                window.open_visual_context_menu(press, ctx_target.clone(), true, tx);
            })
            .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                if is_mac_quit_or_close(window.platform, ev) {
                    if !tx.key_repeat() {
                        window.quit(tx);
                    }
                    return true;
                }
                if ev.key == Key::Escape && ev.mods == Mods::default() {
                    if !tx.key_repeat() {
                        let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
                    }
                    return true;
                }
                false
            })
            .child(header)
            .child(body);

        layer.push(
            el().key(VIEWER_SCRIM_KEY)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(kit.c.scrim)
                .on_press(|window: &mut Window, tx: &mut Tx| {
                    let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
                }),
        );
        layer.push(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(20.0)
                .child(dialog),
        );
        return;
    }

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

        let ctx_target = viewer_target.clone();
        let container = col()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .gap(12.0)
            .items_center()
            .modal_tx(true, |window: &mut Window, tx: &mut Tx| {
                let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
            })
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
                    window.open_visual_context_menu(press, ctx_target.clone(), true, tx);
                },
            )
            .child(header_card_inner(
                viewer_state,
                ready_source,
                &viewer_target,
                kit,
            ))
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
                .label(display_title.clone())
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
            viewer::loading(display_title, kit).key(VIEWER_IMAGE_KEY),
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

    let ctx_target = viewer_target.clone();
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
                    window.open_visual_context_menu(press, ctx_target.clone(), true, tx);
                },
            )
            .child(header_card(viewer_state, None, &viewer_target, kit)),
    );
}

/// Prominent header inside the expanded live interactive viewer showing title,
/// description, dimensions, Restart, optional Copy image & Save as PNG (only
/// when the native host reliably captures the current viewport), Save as HTML,
/// View source, More, and Close.
fn live_viewer_header(
    viewer_state: &VisualViewer,
    ready: bool,
    can_capture: bool,
    target: &VisualActionTarget,
    kit: &Kit,
) -> El {
    let visual = &viewer_state.visual;
    let display_title = &viewer_state.display_title;
    let dimensions = format!(
        "{}×{} px",
        visual.measurements.viewport_width,
        visual
            .measurements
            .content_height
            .max(visual.measurements.captured_height)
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
        .label(format!("Save as HTML, {display_title}"));

    let source_session = viewer_state.session.clone();
    let source_visual = visual.clone();
    let source_return = viewer_state.returns_to.clone();
    let source_btn = Button::new("View source")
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
        .label(format!("View source, {display_title}"));

    let more_target = target.clone();
    let more = Button::new("More")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.open_visual_context_menu(VIEWER_MORE_KEY, more_target.clone(), true, tx);
        })
        .build(kit)
        .key(VIEWER_MORE_KEY)
        .label(format!("More actions for visual: {display_title}"))
        .preserve_focus_on_press(true);
    let close = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label("Close visual")
        .on_press(|window: &mut Window, tx: &mut Tx| {
            let _ = window.run_command(SemanticCommandId::VisualViewerClose, tx);
        })
        .build(kit)
        .key(VIEWER_CLOSE_KEY);

    let mut top = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(display_title.clone())
                .key(VIEWER_TITLE_KEY)
                .font(kit.ty.body_medium)
                .color(kit.c.text_base)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(text(dimensions).font(kit.ty.small).color(kit.c.text_faint));

    if ready {
        let restart_key = viewer_state.instance_key.clone();
        let restart = Button::new("Restart")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_restart(restart_key.clone(), tx);
            })
            .build(kit)
            .key(VIEWER_RESTART_KEY)
            .label(format!("Restart visual: {display_title}"));
        top = top.child(restart);
    }
    if can_capture {
        let copy_target = target.clone();
        let copy_img = Button::new("Copy image")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_copy_image(copy_target.clone(), tx);
            })
            .build(kit)
            .key(VIEWER_COPY_IMAGE_KEY)
            .label(format!("Copy image, {display_title}"));

        let save_png_target = target.clone();
        let save_png = Button::new("Save as PNG")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_save_png(save_png_target.clone(), tx);
            })
            .build(kit)
            .key(VIEWER_SAVE_PNG_KEY)
            .label(format!("Save as PNG, {display_title}"));

        top = top.child(copy_img).child(save_png);
    }
    top = top
        .child(save_btn)
        .child(source_btn)
        .child(more)
        .child(close);

    let mut card = col()
        .key(VIEWER_HEADER_KEY)
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .radius(kit.radius.md)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .role("region")
        .label(display_title.clone())
        .child(top)
        .child(
            text(visual.description.clone())
                .key(VIEWER_DESCRIPTION_KEY)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    if let Some(status_row) = viewer_status_row(viewer_state, kit) {
        card = card.child(status_row);
    }
    card
}

fn viewer_status_row(viewer_state: &VisualViewer, kit: &Kit) -> Option<El> {
    let status = viewer_state.status.as_ref()?;
    if viewer_state.status_offer_html {
        let save_session = viewer_state.session.clone();
        let save_visual = viewer_state.visual.clone();
        let display_title = &viewer_state.display_title;
        let offer_btn = Button::new("Save as HTML")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_save_html(
                    save_session.clone(),
                    save_visual.clone(),
                    true,
                    tx,
                );
            })
            .build(kit)
            .key(VIEWER_STATUS_SAVE_HTML_KEY)
            .label(format!("Save as HTML instead, {display_title}"));
        Some(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(status.clone())
                        .key(VIEWER_STATUS_KEY)
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(offer_btn),
        )
    } else {
        Some(
            text(status.clone())
                .key(VIEWER_STATUS_KEY)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        )
    }
}

/// Prominent header card pinned over the visual still preview showing the
/// title, meaningful description, dimensions, Save as HTML, View source, More,
/// and close control.
fn header_card(
    viewer_state: &VisualViewer,
    ready_source: Option<Arc<str>>,
    target: &VisualActionTarget,
    kit: &Kit,
) -> El {
    row()
        .pin(Some(12.0), Some(12.0), Some(12.0), None)
        .justify_center()
        .child(header_card_inner(viewer_state, ready_source, target, kit))
}

fn header_card_inner(
    viewer_state: &VisualViewer,
    ready_source: Option<Arc<str>>,
    target: &VisualActionTarget,
    kit: &Kit,
) -> El {
    let visual = &viewer_state.visual;
    let display_title = &viewer_state.display_title;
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
        .label(format!("Save as HTML, {display_title}"));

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
        .label(format!("{source_label}, {display_title}"));

    let more_target = target.clone();
    let more = Button::new("More")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.open_visual_context_menu(VIEWER_MORE_KEY, more_target.clone(), true, tx);
        })
        .build(kit)
        .key(VIEWER_MORE_KEY)
        .label(format!("More actions for visual: {display_title}"));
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
            .label(format!("Copy source, {display_title}"));
        actions = actions.child(copy_btn);
    }
    actions = actions.child(more).child(close);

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
        .label(display_title.to_owned())
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(display_title.to_owned())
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
    if let Some(status_row) = viewer_status_row(viewer_state, kit) {
        card = card.child(status_row);
    }
    card
}

#[cfg(test)]
mod tests;
