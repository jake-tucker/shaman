//! Isolated server-side inline HTML visual previewing (`preview_visual`).
//!
//! Renders untrusted inline HTML documents privately on the owning Server
//! inside sandboxed Chrome Headless Shell — even when no Client is connected —
//! returning a session-scoped preview ID, an actual PNG screenshot, measured
//! layout dimensions, and bounded diagnostics.
//!
//! Architecture:
//! - [`validation`]: enforces the 512 KiB inline HTML limit, 240–1,600 px
//!   viewport bounds, and static rejection of CSS viewport-height feedback
//!   loops.
//! - [`store`]: keeps unpublished previews privately in memory scoped to the
//!   owning Session, discards them at Turn settlement or Session deletion, and
//!   expires abandoned previews against the Server's injectable [`ServerClock`].
//! - [`cdp`]: runs the production sandboxed Chrome Headless Shell over
//!   loopback Chrome DevTools Protocol with multi-layer isolation.
//! - [`VisualPreviewRunner`]: injectable rendering seam so ordinary Broker and
//!   service tests exercise every limit, concurrency cap, timeout, and
//!   lifecycle path deterministically without fetching or launching a browser.

pub mod cdp;
mod document;
pub mod export;
pub mod libraries;
mod store;
mod validation;

use std::{
    fmt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use tokio::sync::{Semaphore, watch};

pub use cdp::{RealVisualPreviewRunner, isolated_preview_args};
pub(crate) use document::compact_file_basename;
pub use document::{
    CAPTURED_ASSET_PREFIX, MAX_EMBEDDED_IMAGE_BYTES, MAX_HTML_FILE_BYTES,
    MAX_LOCAL_IMAGE_REFERENCES, PreparedPreviewDocument, PreviewFileScope, PreviewInput,
    prepare_preview_document, prepare_preview_document_with_catalog,
};
pub use export::{
    BuiltStandaloneExport, STANDALONE_EXPORT_CSP, StandaloneExportAsset, StandaloneExportError,
    StandaloneExportInput, build_standalone_html,
};
pub(crate) use export::{StandaloneExportBuildError, build_standalone_export_from_storage};
pub use libraries::{
    BUNDLED_LIB_PREFIX, BUNDLED_LICENSE_MIME_TYPE, BundledAssetKind, BundledAssetSpec,
    BundledAssetUsage, BundledLibraryCatalog, BundledLibraryLicense, BundledLibraryManifest,
    BundledLibrarySpec, BundledLibraryUpstream, CatalogError, LibraryResolveError,
    ResolvedBundledLibrary, SHAMAN_LIB_SCHEME, sha256_hex,
};
pub use store::{CapturedAssetKind, CapturedVisualAsset, StoredPreview};
pub(crate) use validation::{VIEWPORT_HEIGHT_UNITS_DISPLAY, document_references_shaman_ready};

use crate::{
    attachments::describe_picture,
    clock::ServerClock,
    preview_browser::{
        DownloadError, FALLBACK_NOTE, InstallError, InstallOptions, InstallProgress,
        InstalledState, NetworkPolicy, NetworkPolicyProbe, PreviewBrowserManager,
    },
    protocol::{
        AttachmentKind, ExportVisualResult, MAX_PUBLISHED_VISUAL_BYTES,
        MAX_VISUAL_DESCRIPTION_CHARS, MAX_VISUAL_TITLE_CHARS, MIN_VISUAL_DESCRIPTION_CHARS,
        PreviewAppearance, PreviewBrowserMode, PreviewConsoleEntry, PreviewId, PreviewReadiness,
        PreviewReadinessKind, PreviewResourceIssue, PreviewScriptException,
        PreviewViewportDiagnostics, PreviewVisualDiagnostics, PublishVisualResult, SessionId,
        SettingsSnapshot, TurnId, VisualAssetBinding, VisualId, VisualMeasurements,
        format_viewport_screenshot_label, session_visual_export_path,
    },
    runtime::protect_current_user_file,
    sessions::SessionStore,
    storage::{NewPublishedVisual, NewVisualAsset, StorageRepository},
};

/// Default viewport width in CSS pixels: Shaman's desktop transcript column width.
pub const DEFAULT_VIEWPORT_WIDTH_PX: u32 = 760;

/// Minimum supported viewport width in CSS pixels.
pub const MIN_VIEWPORT_WIDTH_PX: u32 = 240;

/// Maximum supported viewport width in CSS pixels.
pub const MAX_VIEWPORT_WIDTH_PX: u32 = 1_600;

/// Maximum number of viewports checked in a single `preview_visual` call.
pub const MAX_PREVIEW_VIEWPORTS: usize = 6;

/// Maximum length in Unicode scalar values of a caller-supplied viewport label.
pub const MAX_VIEWPORT_LABEL_CHARS: usize = 48;

/// Maximum inline HTML payload size in bytes (512 KiB).
pub const MAX_INLINE_HTML_BYTES: usize = 512 * 1024;

/// Maximum screenshot capture height in CSS pixels.
pub const MAX_CAPTURE_HEIGHT_PX: u32 = 4_000;

/// Default execution timeout per preview call (20 seconds).
pub const DEFAULT_PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);

/// Default bounded readiness deadline per viewport (3 seconds).
pub const DEFAULT_READINESS_TIMEOUT: Duration = Duration::from_secs(3);

/// Default bounded settle window for continuously animated pages (350 ms).
pub const DEFAULT_AUTO_ANIMATION_SETTLE: Duration = Duration::from_millis(350);

/// Default maximum encoded base64 size for any single screenshot returned in an
/// MCP tool result (3 MiB base64 ≈ 2.25 MiB raw PNG, safely below provider
/// per-image limits).
pub const DEFAULT_MAX_TOOL_IMAGE_BYTES: usize = 3 * 1024 * 1024;

/// Default maximum total encoded MCP tool result payload across diagnostics
/// JSON, screenshot labels, and base64 PNG image blocks (4 MiB).
pub const DEFAULT_MAX_TOOL_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Default overall timeout for automatic preview browser preparation
/// (600 seconds — below the 900-second harness ceiling so calls stay pending
/// within provider timeouts without polling loops).
pub const DEFAULT_PREVIEW_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);

/// Default heartbeat interval for MCP progress notifications during preview
/// browser installation (15 seconds — well inside Claude's 60s and Copilot's
/// 180s idle windows).
pub const DEFAULT_PREVIEW_PROGRESS_INTERVAL: Duration = Duration::from_secs(15);

/// Default maximum concurrent previews allowed per Server.
pub const DEFAULT_MAX_CONCURRENT_PREVIEWS: usize = 2;

/// Default expiration lifetime for abandoned unpublished previews (30 minutes).
pub const DEFAULT_PREVIEW_TTL: Duration = Duration::from_secs(30 * 60);

/// Default periodic sweep cadence for expiring abandoned unpublished previews.
pub const DEFAULT_PREVIEW_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Diagnostic bounds kept on every preview result so verbose pages cannot blow
/// up Broker payloads or tool details.
pub const MAX_CONSOLE_ENTRIES: usize = 50;
pub const MAX_CONSOLE_ENTRY_CHARS: usize = 500;
pub const MAX_CONSOLE_TOTAL_CHARS: usize = 8 * 1024;
pub const MAX_EXCEPTION_ENTRIES: usize = 20;
pub const MAX_EXCEPTION_CHARS: usize = 500;
pub const MAX_RESOURCE_ISSUES: usize = 30;
pub const MAX_RESOURCE_URL_CHARS: usize = 300;

/// PNG file signature verified on every returned screenshot.
pub const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// Caller-supplied viewport request before label normalization and validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewViewportInput {
    pub label: Option<String>,
    pub width: u32,
    pub appearance: Option<PreviewAppearance>,
}

/// Validated, normalized viewport specification passed to a [`VisualPreviewRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewViewportSpec {
    pub label: String,
    pub width: u32,
    pub appearance: PreviewAppearance,
}

impl PreviewViewportSpec {
    /// Default desktop transcript viewport (`760 px`, light appearance).
    pub fn default_desktop() -> Self {
        Self {
            label: "desktop".to_owned(),
            width: DEFAULT_VIEWPORT_WIDTH_PX,
            appearance: PreviewAppearance::Light,
        }
    }
}

/// Parameters passed to a [`VisualPreviewRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewRequest {
    pub html: String,
    pub viewports: Vec<PreviewViewportSpec>,
    pub assets: Vec<CapturedVisualAsset>,
    pub readiness_timeout: Duration,
    pub auto_animation_settle: Duration,
}

impl PreviewRequest {
    /// Convenience constructor for a single-viewport preview request with
    /// default readiness timings.
    pub fn single(
        html: String,
        viewport_width: u32,
        appearance: PreviewAppearance,
        assets: Vec<CapturedVisualAsset>,
    ) -> Self {
        let label = match (viewport_width, appearance) {
            (DEFAULT_VIEWPORT_WIDTH_PX, PreviewAppearance::Light) => "desktop".to_owned(),
            (DEFAULT_VIEWPORT_WIDTH_PX, PreviewAppearance::Dark) => "desktop-dark".to_owned(),
            (width, PreviewAppearance::Light) => format!("{width}px"),
            (width, PreviewAppearance::Dark) => format!("{width}px-dark"),
        };
        Self {
            html,
            viewports: vec![PreviewViewportSpec {
                label,
                width: viewport_width,
                appearance,
            }],
            assets,
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            auto_animation_settle: DEFAULT_AUTO_ANIMATION_SETTLE,
        }
    }

    /// Primary viewport width (first viewport, defaulting to desktop width).
    pub fn primary_viewport_width(&self) -> u32 {
        self.viewports
            .first()
            .map_or(DEFAULT_VIEWPORT_WIDTH_PX, |vp| vp.width)
    }
}

/// Raw capture and diagnostics for one rendered viewport produced by a
/// [`VisualPreviewRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewViewportRenderOutput {
    pub label: String,
    pub viewport_width: u32,
    pub appearance: PreviewAppearance,
    pub png: Vec<u8>,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub readiness: PreviewReadiness,
    pub console: Vec<PreviewConsoleEntry>,
    pub console_truncated: bool,
    pub exceptions: Vec<PreviewScriptException>,
    pub exceptions_truncated: bool,
    pub blocked_resources: Vec<PreviewResourceIssue>,
    pub blocked_resources_truncated: bool,
    pub missing_resources: Vec<PreviewResourceIssue>,
    pub missing_resources_truncated: bool,
}

/// Raw captures and diagnostics across all requested viewports produced by a
/// [`VisualPreviewRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewRenderOutput {
    pub viewports: Vec<PreviewViewportRenderOutput>,
}

impl PreviewRenderOutput {
    pub fn single(viewport: PreviewViewportRenderOutput) -> Self {
        Self {
            viewports: vec![viewport],
        }
    }
}

/// Actionable failure returned when a visual preview cannot be produced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewError {
    InvalidInput(String),
    HtmlTooLarge {
        bytes: usize,
        limit: usize,
    },
    HtmlFileTooLarge {
        bytes: usize,
        limit: usize,
    },
    ImageTooLarge {
        reference: String,
        bytes: usize,
        limit: usize,
    },
    DocumentTooLarge {
        bytes: usize,
        limit: usize,
    },
    ScopeUnavailable {
        detail: String,
    },
    PathOutsideScope {
        reference: String,
        detail: String,
    },
    MissingFile {
        reference: String,
        detail: String,
    },
    InaccessibleFile {
        reference: String,
        detail: String,
    },
    DisallowedReference {
        reference: String,
        detail: String,
    },
    UnknownBundledLibrary {
        reference: String,
        detail: String,
    },
    UnverifiedDependency {
        reference: String,
        detail: String,
    },
    UnsupportedLocalAsset {
        reference: String,
        detail: String,
    },
    ViewportHeightFeedbackLoop {
        detail: String,
    },
    AuthoringDisabled,
    BrowserUnavailable {
        reason: String,
        remedy: String,
    },
    BrowserInstallTimedOut(Duration),
    TimedOut(Duration),
    ConcurrencyBusy(Duration),
    ExecutionFailed(String),
    InvalidScreenshot(String),
    PayloadTooLarge {
        bytes: usize,
        limit: usize,
        viewport_count: usize,
    },
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "{reason}"),
            Self::HtmlTooLarge { bytes, limit } => write!(
                f,
                "Inline HTML is {bytes} bytes, exceeding the {} KiB limit ({limit} bytes). \
                 Reduce the document size or pass an absolute HTML file path via `file_path` \
                 (up to {} MiB).",
                limit / 1024,
                MAX_HTML_FILE_BYTES / (1024 * 1024)
            ),
            Self::HtmlFileTooLarge { bytes, limit } => write!(
                f,
                "HTML file is {bytes} bytes, exceeding the {} MiB limit ({limit} bytes). \
                 Reduce the document size or simplify the visual.",
                limit / (1024 * 1024)
            ),
            Self::ImageTooLarge {
                reference,
                bytes,
                limit,
            } => write!(
                f,
                "Embedded image `{reference}` is {bytes} bytes, exceeding the {} MiB per-image \
                 limit ({limit} bytes). Resize or compress the image and try again.",
                limit / (1024 * 1024)
            ),
            Self::DocumentTooLarge { bytes, limit } => write!(
                f,
                "Complete visual document is {bytes} bytes, exceeding the {} MiB limit ({limit} \
                 bytes) excluding bundled libraries. Reduce the HTML or embedded image sizes and \
                 try again.",
                limit / (1024 * 1024)
            ),
            Self::ScopeUnavailable { detail } => write!(
                f,
                "Cannot establish this session's permitted file scope: {detail}. Pass inline HTML \
                 with inline assets (`data:` URLs or inline SVG) instead."
            ),
            Self::PathOutsideScope { reference, detail } => write!(
                f,
                "Blocked path `{reference}`: {detail}. Only files inside this session's permitted \
                 scope may be read; use inline assets (`data:` URLs) for anything outside it."
            ),
            Self::MissingFile { reference, detail } => {
                write!(f, "Missing file `{reference}`: {detail}.")
            }
            Self::InaccessibleFile { reference, detail } => {
                write!(f, "Inaccessible file `{reference}`: {detail}.")
            }
            Self::DisallowedReference { reference, detail } => {
                write!(f, "Blocked reference `{reference}`: {detail}.")
            }
            Self::UnknownBundledLibrary { reference, detail } => write!(
                f,
                "Rejected unknown bundled library `{reference}`: {detail}. No network fallback is \
                 performed."
            ),
            Self::UnverifiedDependency { reference, detail } => write!(
                f,
                "Rejected unverified dependency `{reference}`: {detail}. No network fallback is \
                 performed."
            ),
            Self::UnsupportedLocalAsset { reference, detail } => write!(
                f,
                "Rejected local asset `{reference}`: {detail}. Only PNG, JPEG, GIF, and WebP \
                 local images may be embedded."
            ),
            Self::ViewportHeightFeedbackLoop { detail } => write!(
                f,
                "Preview rejected: {detail}. Use explicit heights (`px`, `rem`), aspect ratios, \
                 or content-driven layout instead of viewport-height units \
                 ({VIEWPORT_HEIGHT_UNITS_DISPLAY})."
            ),
            Self::AuthoringDisabled => write!(
                f,
                "HTML visual authoring is disabled on this server (`visuals.previewBrowser` is \
                 `disabled`). {FALLBACK_NOTE}"
            ),
            Self::BrowserUnavailable { reason, remedy } => write!(
                f,
                "Visual preview is unavailable: {reason}. {remedy} {FALLBACK_NOTE}"
            ),
            Self::BrowserInstallTimedOut(timeout) => write!(
                f,
                "Preparing the managed preview browser timed out after {:.1}s. Install it \
                 explicitly with `shaman server preview-browser install` (or check \
                 `shaman server preview-browser diagnose`). {FALLBACK_NOTE}",
                timeout.as_secs_f64()
            ),
            Self::TimedOut(timeout) => write!(
                f,
                "Visual preview timed out after {:.1}s. Simplify expensive scripts, infinite \
                 loops, or large DOM updates and try again. {FALLBACK_NOTE}",
                timeout.as_secs_f64()
            ),
            Self::ConcurrencyBusy(waited) => write!(
                f,
                "Visual preview could not start within {:.1}s because the server is already \
                 running the maximum number of concurrent previews. Try again shortly. \
                 {FALLBACK_NOTE}",
                waited.as_secs_f64()
            ),
            Self::ExecutionFailed(reason) => {
                write!(f, "Visual preview failed: {reason}. {FALLBACK_NOTE}")
            }
            Self::InvalidScreenshot(reason) => write!(
                f,
                "Visual preview did not produce a valid PNG screenshot: {reason}. {FALLBACK_NOTE}"
            ),
            Self::PayloadTooLarge {
                bytes,
                limit,
                viewport_count,
            } => write!(
                f,
                "Visual preview screenshot payload is {} ({bytes} bytes), exceeding the provider \
                 payload limit of {} ({limit} bytes) across {viewport_count} {}. Reduce image \
                 detail, content height, or viewport width, or preview fewer viewports per call.",
                format_compact_bytes(*bytes),
                format_compact_bytes(*limit),
                if *viewport_count == 1 {
                    "viewport"
                } else {
                    "viewports"
                }
            ),
        }
    }
}

impl std::error::Error for PreviewError {}

/// Injectable browser execution seam for rendering isolated inline HTML.
#[async_trait]
pub trait VisualPreviewRunner: Send + Sync {
    async fn render(
        &self,
        request: &PreviewRequest,
        timeout: Duration,
    ) -> Result<PreviewRenderOutput, PreviewError>;
}

/// Call-scoped inputs for [`VisualPreviewService::preview_with_progress`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewParams {
    pub input: PreviewInput,
    pub scope: Result<PreviewFileScope, String>,
    pub viewports: Vec<PreviewViewportInput>,
    pub default_appearance: PreviewAppearance,
}

/// One viewport screenshot entry delivered in the MCP `preview_visual` answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewScreenshotDelivery {
    /// Screenshot fits within provider payload limits and is returned beside
    /// its human-readable label.
    Included { label_text: String, png: Vec<u8> },
    /// Screenshot was omitted explicitly to stay within provider payload limits;
    /// `label_text` tells the calling Agent which viewport was omitted and why.
    Omitted { label_text: String },
}

/// Successful output returned by [`VisualPreviewService::preview_with_progress`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewSuccess {
    pub diagnostics: PreviewVisualDiagnostics,
    pub deliveries: Vec<PreviewScreenshotDelivery>,
}

impl PreviewSuccess {
    /// Returns the first included PNG screenshot bytes, when present.
    pub fn primary_png(&self) -> Option<&[u8]> {
        self.deliveries.iter().find_map(|delivery| match delivery {
            PreviewScreenshotDelivery::Included { png, .. } => Some(png.as_slice()),
            PreviewScreenshotDelivery::Omitted { .. } => None,
        })
    }
}

/// Runtime limits and timings for [`VisualPreviewService`], injectable for tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisualPreviewConfig {
    pub timeout: Duration,
    pub install_timeout: Duration,
    pub readiness_timeout: Duration,
    pub auto_animation_settle: Duration,
    pub max_concurrent: usize,
    pub ttl: Duration,
    pub sweep_interval: Duration,
    pub max_tool_image_bytes: usize,
    pub max_tool_payload_bytes: usize,
}

impl Default for VisualPreviewConfig {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_PREVIEW_TIMEOUT,
            install_timeout: DEFAULT_PREVIEW_INSTALL_TIMEOUT,
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            auto_animation_settle: DEFAULT_AUTO_ANIMATION_SETTLE,
            max_concurrent: DEFAULT_MAX_CONCURRENT_PREVIEWS,
            ttl: DEFAULT_PREVIEW_TTL,
            sweep_interval: DEFAULT_PREVIEW_SWEEP_INTERVAL,
            max_tool_image_bytes: DEFAULT_MAX_TOOL_IMAGE_BYTES,
            max_tool_payload_bytes: DEFAULT_MAX_TOOL_PAYLOAD_BYTES,
        }
    }
}

/// Actionable failure returned when a visual cannot be published.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublishError {
    AuthoringDisabled,
    InvalidInput(String),
    PreviewNotFound(PreviewId),
    TooLarge { bytes: usize, limit: usize },
    StorageUnavailable,
    StorageFailed(String),
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthoringDisabled => write!(
                f,
                "HTML visual authoring is disabled on this server (`visuals.previewBrowser` is \
                 `disabled`). {FALLBACK_NOTE}"
            ),
            Self::InvalidInput(reason) => write!(f, "{reason}"),
            Self::PreviewNotFound(id) => write!(
                f,
                "Preview `{id}` was not found for this session: it may have expired, already \
                 been published, been discarded when a turn settled, or belong to another \
                 session. Call `preview_visual` in this session and publish the fresh preview_id."
            ),
            Self::TooLarge { bytes, limit } => write!(
                f,
                "Published visual is {bytes} bytes, exceeding the {} MiB limit ({limit} bytes). \
                 Reduce the document or embedded media size and preview again.",
                limit / (1024 * 1024)
            ),
            Self::StorageUnavailable => write!(
                f,
                "Visual publication storage is unavailable on this server."
            ),
            Self::StorageFailed(reason) => {
                write!(f, "Could not save published visual: {reason}")
            }
        }
    }
}

impl std::error::Error for PublishError {}

/// Validates and normalises `title` and `description` for `publish_visual`.
pub(crate) fn validate_publish_metadata(
    raw_title: &str,
    raw_description: &str,
) -> Result<(String, String), PublishError> {
    let title = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(PublishError::InvalidInput(
            "publish_visual requires a non-empty `title`.".to_owned(),
        ));
    }
    if title.chars().count() > MAX_VISUAL_TITLE_CHARS {
        return Err(PublishError::InvalidInput(format!(
            "publish_visual's `title` must be at most {MAX_VISUAL_TITLE_CHARS} characters."
        )));
    }

    let description = raw_description.trim().to_owned();
    let collapsed_desc = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let desc_chars = collapsed_desc.chars().count();
    let desc_words = collapsed_desc.split_whitespace().count();
    if desc_chars < MIN_VISUAL_DESCRIPTION_CHARS || desc_words < 2 {
        return Err(PublishError::InvalidInput(format!(
            "publish_visual requires a meaningful `description` (at least \
             {MIN_VISUAL_DESCRIPTION_CHARS} characters and multiple words explaining what the \
             visual shows) so readers using screen readers or text-only terminals understand the \
             result."
        )));
    }
    if description.chars().count() > MAX_VISUAL_DESCRIPTION_CHARS {
        return Err(PublishError::InvalidInput(format!(
            "publish_visual's `description` must be at most {MAX_VISUAL_DESCRIPTION_CHARS} \
             characters."
        )));
    }
    if collapsed_desc.eq_ignore_ascii_case(&title) {
        return Err(PublishError::InvalidInput(
            "publish_visual's `description` must explain what the visual shows rather than \
             repeating `title` verbatim."
                .to_owned(),
        ));
    }

    Ok((title, description))
}

/// Policy-aware browser preparation coordinator used before a preview renders.
///
/// Respects the Server's live `visuals.previewBrowser` setting (`Automatic`,
/// `Manual`, `Disabled`) and the injectable [`NetworkPolicyProbe`] for
/// low-data / metered connections, coalescing concurrent automatic
/// installations onto [`PreviewBrowserManager`]'s single shared verified
/// installation while streaming actual [`InstallProgress`] updates.
#[derive(Clone)]
pub struct PreviewBrowserPreparer {
    browser: PreviewBrowserManager,
    network_policy: Arc<dyn NetworkPolicyProbe>,
    settings: watch::Receiver<SettingsSnapshot>,
}

impl PreviewBrowserPreparer {
    pub fn new(
        browser: PreviewBrowserManager,
        network_policy: Arc<dyn NetworkPolicyProbe>,
        settings: watch::Receiver<SettingsSnapshot>,
    ) -> Self {
        Self {
            browser,
            network_policy,
            settings,
        }
    }

    pub async fn prepare(
        &self,
        timeout: Duration,
        mut on_progress: impl FnMut(InstallProgress),
    ) -> Result<(), PreviewError> {
        let mut settings_rx = self.settings.clone();
        if settings_rx
            .borrow_and_update()
            .settings
            .visuals
            .preview_browser
            == PreviewBrowserMode::Disabled
        {
            return Err(PreviewError::AuthoringDisabled);
        }

        let browser = self.browser.clone();
        let installed = tokio::task::spawn_blocking(move || browser.installed())
            .await
            .map_err(|error| {
                PreviewError::ExecutionFailed(format!(
                    "failed to inspect managed preview browser installation: {error}"
                ))
            })?;

        let state = match installed {
            Ok(InstalledState::Ready(_)) => {
                if settings_rx.borrow().settings.visuals.preview_browser
                    == PreviewBrowserMode::Disabled
                {
                    return Err(PreviewError::AuthoringDisabled);
                }
                return Ok(());
            }
            Ok(state) => state,
            Err(unsupported) => {
                return Err(PreviewError::BrowserUnavailable {
                    reason: unsupported.to_string(),
                    remedy: "Interactive HTML previews require a supported host architecture."
                        .to_owned(),
                });
            }
        };

        let mode = settings_rx
            .borrow_and_update()
            .settings
            .visuals
            .preview_browser;
        match mode {
            PreviewBrowserMode::Disabled => Err(PreviewError::AuthoringDisabled),
            PreviewBrowserMode::Manual => Err(manual_browser_unavailable(&state)),
            PreviewBrowserMode::Automatic => {
                if let NetworkPolicy::Constrained { kind, reason } =
                    self.network_policy.check().await
                {
                    return Err(PreviewError::BrowserUnavailable {
                        reason: format!(
                            "automatic preview browser download was skipped on this {kind} \
                             connection ({reason})"
                        ),
                        remedy: "Connect to an unmetered network or run `shaman server \
                                 preview-browser install` explicitly when ready."
                            .to_owned(),
                    });
                }

                // Re-read and mark seen right after the async network probe so
                // any live policy switch during disk inspection or probing is
                // honoured immediately rather than swallowed before `select!`.
                match settings_rx
                    .borrow_and_update()
                    .settings
                    .visuals
                    .preview_browser
                {
                    PreviewBrowserMode::Disabled => return Err(PreviewError::AuthoringDisabled),
                    PreviewBrowserMode::Manual => return Err(manual_browser_unavailable(&state)),
                    PreviewBrowserMode::Automatic => {}
                }

                // Emit Preparing immediately before entering `browser.install`
                // so preview rows show status and MCP keepalives start even if
                // blocked on the cross-process lock or slow response headers.
                on_progress(InstallProgress::Preparing);

                tokio::select! {
                    outcome = self.browser.install(InstallOptions { force: false }, &mut on_progress) => {
                        outcome.map_err(map_install_error)?;
                    }
                    () = tokio::time::sleep(timeout) => {
                        return Err(PreviewError::BrowserInstallTimedOut(timeout));
                    }
                    changed_mode = wait_for_non_automatic_mode(&mut settings_rx) => {
                        return match changed_mode {
                            PreviewBrowserMode::Disabled => Err(PreviewError::AuthoringDisabled),
                            PreviewBrowserMode::Manual => Err(PreviewError::BrowserUnavailable {
                                reason: "automatic preview browser download was stopped because \
                                         `visuals.previewBrowser` changed to `manual`"
                                    .to_owned(),
                                remedy: "Run `shaman server preview-browser install` to finish \
                                         setup explicitly, or switch `visuals.previewBrowser` back \
                                         to `automatic`."
                                    .to_owned(),
                            }),
                            PreviewBrowserMode::Automatic => unreachable!("only resolves on non-automatic"),
                        };
                    }
                }

                if settings_rx.borrow().settings.visuals.preview_browser
                    == PreviewBrowserMode::Disabled
                {
                    return Err(PreviewError::AuthoringDisabled);
                }

                Ok(())
            }
        }
    }
}

fn manual_browser_unavailable(state: &InstalledState) -> PreviewError {
    match state {
        InstalledState::NotInstalled | InstalledState::Ready(_) => {
            PreviewError::BrowserUnavailable {
                reason: "the managed preview browser is not installed and automatic \
                     installation is set to manual (`visuals.previewBrowser` is `manual`)"
                    .to_owned(),
                remedy: "Run `shaman server preview-browser install` (or switch \
                     `visuals.previewBrowser` to `automatic`) and try again."
                    .to_owned(),
            }
        }
        InstalledState::Corrupt { reason, .. } => PreviewError::BrowserUnavailable {
            reason: format!(
                "the managed preview browser installation is corrupt ({reason}) and \
                 automatic installation is set to manual (`visuals.previewBrowser` is \
                 `manual`)"
            ),
            remedy: "Repair it with `shaman server preview-browser install --force` (or \
                     check `shaman server preview-browser diagnose`)."
                .to_owned(),
        },
    }
}

async fn wait_for_non_automatic_mode(
    settings_rx: &mut watch::Receiver<SettingsSnapshot>,
) -> PreviewBrowserMode {
    loop {
        if settings_rx.changed().await.is_err() {
            return std::future::pending().await;
        }
        let mode = settings_rx.borrow().settings.visuals.preview_browser;
        if mode != PreviewBrowserMode::Automatic {
            return mode;
        }
    }
}

fn map_install_error(error: InstallError) -> PreviewError {
    match error {
        InstallError::UnsupportedHost(unsupported) => PreviewError::BrowserUnavailable {
            reason: unsupported.to_string(),
            remedy: "Interactive HTML previews require a supported host architecture.".to_owned(),
        },
        InstallError::InvalidManifest(reason) => PreviewError::BrowserUnavailable {
            reason: format!("the pinned preview browser manifest is invalid ({reason})"),
            remedy: "Update Shaman or run `shaman server preview-browser diagnose`.".to_owned(),
        },
        InstallError::Permissions { path, reason } => PreviewError::BrowserUnavailable {
            reason: format!(
                "cannot write the managed preview browser under `{}` ({reason})",
                path.display()
            ),
            remedy: "Check directory permissions and run `shaman server preview-browser diagnose`."
                .to_owned(),
        },
        InstallError::Download(DownloadError::Network(reason)) => {
            PreviewError::BrowserUnavailable {
                reason: format!(
                    "could not download the managed preview browser (the server may be offline or \
                     unable to reach the download host: {reason})"
                ),
                remedy: "Retry once online, or preinstall with `shaman server preview-browser \
                         install`."
                    .to_owned(),
            }
        }
        InstallError::Download(DownloadError::HttpStatus { status, url }) => {
            PreviewError::BrowserUnavailable {
                reason: format!("preview browser download from `{url}` failed with HTTP {status}"),
                remedy: "Retry shortly, or run `shaman server preview-browser install`.".to_owned(),
            }
        }
        InstallError::Download(DownloadError::Stalled(idle)) => PreviewError::BrowserUnavailable {
            reason: format!(
                "preview browser download stalled with no data for {:.1}s",
                idle.as_secs_f64()
            ),
            remedy: "Check network connectivity and retry, or run `shaman server preview-browser \
                     install`."
                .to_owned(),
        },
        InstallError::Download(
            error @ (DownloadError::LengthMismatch { .. } | DownloadError::ChecksumMismatch { .. }),
        ) => PreviewError::BrowserUnavailable {
            reason: format!("preview browser integrity verification failed ({error})"),
            remedy: "Corrupted partial files were removed; retry the preview or run `shaman \
                     server preview-browser install`."
                .to_owned(),
        },
        InstallError::Download(error) => PreviewError::BrowserUnavailable {
            reason: error.to_string(),
            remedy: "Run `shaman server preview-browser install` or `shaman server \
                     preview-browser diagnose`."
                .to_owned(),
        },
        InstallError::Unpack(error) => PreviewError::BrowserUnavailable {
            reason: format!("could not extract the preview browser archive ({error})"),
            remedy: "Run `shaman server preview-browser install --force` or check disk space."
                .to_owned(),
        },
        InstallError::Io(reason) => PreviewError::BrowserUnavailable {
            reason: format!("could not prepare the managed preview browser ({reason})"),
            remedy: "Run `shaman server preview-browser diagnose` for details.".to_owned(),
        },
    }
}

/// Failure returned when `export_visual` cannot prepare a standalone HTML file
/// for a published visual.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportVisualError {
    NotFound { visual_id: VisualId },
    StorageUnavailable,
    BuildFailed(String),
    WriteFailed(String),
}

impl fmt::Display for ExportVisualError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { visual_id } => write!(
                f,
                "Visual `{visual_id}` does not exist in this session. Pass a `visual_id` \
                 returned by `publish_visual` in this session."
            ),
            Self::StorageUnavailable => {
                write!(f, "Visual export storage is unavailable on this server.")
            }
            Self::BuildFailed(reason) => write!(f, "Could not package standalone HTML: {reason}"),
            Self::WriteFailed(reason) => {
                write!(
                    f,
                    "Could not write prepared standalone HTML in Shaman-managed storage: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for ExportVisualError {}

/// Server-owned service coordinating validation, browser preparation policy,
/// concurrency limits, execution timeouts, bounded diagnostics, and
/// session-scoped unpublished preview storage.
#[derive(Clone)]
pub struct VisualPreviewService {
    runner: Arc<dyn VisualPreviewRunner>,
    preparer: Option<PreviewBrowserPreparer>,
    settings: Option<watch::Receiver<SettingsSnapshot>>,
    libraries: BundledLibraryCatalog,
    semaphore: Arc<Semaphore>,
    store: store::PreviewStore,
    storage: Option<StorageRepository>,
    export_dir: Option<PathBuf>,
    clock: ServerClock,
    config: VisualPreviewConfig,
}

impl VisualPreviewService {
    pub fn new(
        runner: Arc<dyn VisualPreviewRunner>,
        clock: ServerClock,
        config: VisualPreviewConfig,
    ) -> Self {
        let max_concurrent = config.max_concurrent.max(1);
        Self {
            runner,
            preparer: None,
            settings: None,
            libraries: BundledLibraryCatalog::bundled().clone(),
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            store: store::PreviewStore::new(clock.clone(), config.ttl),
            storage: None,
            export_dir: None,
            clock,
            config: VisualPreviewConfig {
                max_concurrent,
                ..config
            },
        }
    }

    /// Replaces the bundled library catalog used to resolve offline library
    /// references (used by tests to simulate library upgrades across restarts
    /// and unverified dependency rejection).
    pub fn with_library_catalog(mut self, libraries: BundledLibraryCatalog) -> Self {
        self.libraries = libraries;
        self
    }

    /// Returns the active bundled library catalog.
    pub fn library_catalog(&self) -> &BundledLibraryCatalog {
        &self.libraries
    }

    /// Attaches durable Session storage so `publish_visual` can commit
    /// immutable visuals atomically before returning their `shaman-visual`
    /// references.
    pub(crate) fn with_storage(mut self, storage: StorageRepository) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Configures Shaman-managed storage for standalone HTML files prepared by
    /// the Broker's `export_visual` tool.
    pub(crate) fn with_export_dir(mut self, export_dir: PathBuf) -> Self {
        self.export_dir = Some(export_dir);
        self
    }

    pub fn with_browser_preparer(mut self, preparer: PreviewBrowserPreparer) -> Self {
        self.settings = Some(preparer.settings.clone());
        self.preparer = Some(preparer);
        self
    }

    pub fn with_settings(mut self, settings: watch::Receiver<SettingsSnapshot>) -> Self {
        self.settings = Some(settings);
        self
    }

    pub fn config(&self) -> VisualPreviewConfig {
        self.config
    }

    fn is_disabled(&self) -> bool {
        self.settings.as_ref().is_some_and(|rx| {
            rx.borrow().settings.visuals.preview_browser == PreviewBrowserMode::Disabled
        })
    }

    /// Validates, prepares the browser as policy permits, renders, bounds
    /// diagnostics for, and stores a private unpublished preview scoped to
    /// `session_id`.
    pub async fn preview_inline(
        &self,
        session_id: SessionId,
        turn_id: Option<TurnId>,
        html: String,
        viewport_width: Option<u32>,
    ) -> Result<PreviewSuccess, PreviewError> {
        self.preview_inline_with_progress(
            session_id,
            turn_id,
            html,
            viewport_width,
            || true,
            |_| {},
        )
        .await
    }

    /// Like [`Self::preview_inline`], discarding the rendered preview instead
    /// of storing it if `session_id` was discarded while rendering or if
    /// `still_live()` returns `false` (for example, the Turn already settled or
    /// the Session was deleted).
    pub async fn preview_inline_checked(
        &self,
        session_id: SessionId,
        turn_id: Option<TurnId>,
        html: String,
        viewport_width: Option<u32>,
        still_live: impl FnOnce() -> bool,
    ) -> Result<PreviewSuccess, PreviewError> {
        self.preview_inline_with_progress(
            session_id,
            turn_id,
            html,
            viewport_width,
            still_live,
            |_| {},
        )
        .await
    }

    /// Like [`Self::preview_inline_checked`], forwarding live managed preview
    /// browser installation progress to `on_progress` before acquiring a render
    /// concurrency slot.
    pub async fn preview_inline_with_progress(
        &self,
        session_id: SessionId,
        turn_id: Option<TurnId>,
        html: String,
        viewport_width: Option<u32>,
        still_live: impl FnOnce() -> bool,
        on_progress: impl FnMut(InstallProgress),
    ) -> Result<PreviewSuccess, PreviewError> {
        let viewports = viewport_width
            .map(|width| {
                vec![PreviewViewportInput {
                    label: None,
                    width,
                    appearance: None,
                }]
            })
            .unwrap_or_default();
        self.preview_with_progress(
            session_id,
            turn_id,
            PreviewParams {
                input: PreviewInput::InlineHtml(html),
                scope: Err("the calling session has no established execution directory".to_owned()),
                viewports,
                default_appearance: PreviewAppearance::Light,
            },
            still_live,
            on_progress,
        )
        .await
    }

    /// Validates and prepares either inline HTML or a permitted file-backed
    /// HTML document (capturing any embedded local PNG, JPEG, GIF, or WebP
    /// images inside `params.scope`), prepares the managed browser as policy
    /// permits, renders all requested viewports in isolation, applies explicit
    /// provider payload limits, and stores the private session-scoped preview.
    pub async fn preview_with_progress(
        &self,
        session_id: SessionId,
        turn_id: Option<TurnId>,
        params: PreviewParams,
        still_live: impl FnOnce() -> bool,
        on_progress: impl FnMut(InstallProgress),
    ) -> Result<PreviewSuccess, PreviewError> {
        if self.is_disabled() {
            return Err(PreviewError::AuthoringDisabled);
        }

        let PreviewParams {
            input,
            scope,
            viewports,
            default_appearance,
        } = params;
        let resolved_viewports = validation::resolve_viewports(viewports, default_appearance)?;
        let primary_width = resolved_viewports[0].width;
        let libraries = self.libraries.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let scope_ref = scope.as_ref().map_err(String::as_str);
            prepare_preview_document_with_catalog(&input, primary_width, scope_ref, &libraries)
        })
        .await
        .map_err(|error| {
            PreviewError::ExecutionFailed(format!("failed to prepare preview document: {error}"))
        })??;

        // Prepare the managed browser BEFORE acquiring the 2-slot render
        // semaphore and BEFORE starting the 20-second render execution timeout,
        // so concurrent callers share one verified installation without
        // colliding with render concurrency caps or timing out mid-download.
        if let Some(preparer) = &self.preparer {
            preparer
                .prepare(self.config.install_timeout, on_progress)
                .await?;
        }

        if self.is_disabled() {
            return Err(PreviewError::AuthoringDisabled);
        }

        let (_in_flight, start_generation) = self.store.begin_render(session_id);
        let started = Instant::now();
        let _permit =
            tokio::time::timeout(self.config.timeout, self.semaphore.clone().acquire_owned())
                .await
                .map_err(|_| PreviewError::ConcurrencyBusy(self.config.timeout))?
                .map_err(|_| PreviewError::ExecutionFailed("preview queue closed".to_owned()))?;

        let remaining = self
            .config
            .timeout
            .checked_sub(started.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or(PreviewError::TimedOut(self.config.timeout))?;

        let request = PreviewRequest {
            html: prepared.html.clone(),
            viewports: resolved_viewports.clone(),
            assets: prepared.assets.clone(),
            readiness_timeout: self.config.readiness_timeout,
            auto_animation_settle: self.config.auto_animation_settle,
        };
        let rendered = tokio::time::timeout(remaining, self.runner.render(&request, remaining))
            .await
            .map_err(|_| PreviewError::TimedOut(self.config.timeout))??;

        if rendered.viewports.len() != resolved_viewports.len() {
            return Err(PreviewError::ExecutionFailed(format!(
                "preview runner returned {} viewport results for {} requested viewports",
                rendered.viewports.len(),
                resolved_viewports.len()
            )));
        }

        let mut viewport_diags = Vec::with_capacity(rendered.viewports.len());
        let mut viewport_pngs = Vec::with_capacity(rendered.viewports.len());

        for (spec, raw) in resolved_viewports.iter().zip(rendered.viewports) {
            if !is_valid_png(&raw.png) {
                return Err(PreviewError::InvalidScreenshot(format!(
                    "captured bytes for viewport `{}` did not have a PNG header",
                    spec.label
                )));
            }

            let viewport_width = spec.width;
            let appearance = spec.appearance;
            let captured_height = raw.captured_height.clamp(1, MAX_CAPTURE_HEIGHT_PX);
            let content_height = raw.content_height;
            let truncated =
                content_height > MAX_CAPTURE_HEIGHT_PX || content_height > captured_height;
            let content_width = raw.content_width;
            let horizontal_overflow = content_width > viewport_width;

            let (console, console_truncated) = bound_console(raw.console, raw.console_truncated);
            let (exceptions, exceptions_truncated) =
                bound_exceptions(raw.exceptions, raw.exceptions_truncated);
            let (blocked_resources, blocked_resources_truncated) =
                bound_resources(raw.blocked_resources, raw.blocked_resources_truncated);
            let (missing_resources, missing_resources_truncated) =
                bound_resources(raw.missing_resources, raw.missing_resources_truncated);

            let warnings = build_viewport_warnings(
                viewport_width,
                content_width,
                content_height,
                captured_height,
                truncated,
                horizontal_overflow,
                raw.readiness,
                &blocked_resources,
                &missing_resources,
                &exceptions,
            );

            viewport_diags.push(PreviewViewportDiagnostics {
                label: spec.label.clone(),
                viewport_width,
                appearance,
                content_width,
                content_height,
                captured_height,
                truncated,
                horizontal_overflow,
                readiness: raw.readiness,
                screenshot_included: true,
                screenshot_bytes: raw.png.len() as u64,
                screenshot_omitted_reason: None,
                console,
                console_truncated,
                exceptions,
                exceptions_truncated,
                blocked_resources,
                blocked_resources_truncated,
                missing_resources,
                missing_resources_truncated,
                warnings,
            });
            viewport_pngs.push(raw.png);
        }

        let preview_id = PreviewId::fresh();
        let (diagnostics, deliveries, primary_index) = build_bounded_preview_response(
            preview_id.clone(),
            viewport_diags,
            viewport_pngs,
            self.config.max_tool_image_bytes,
            self.config.max_tool_payload_bytes,
        )?;

        let primary_vp = &diagnostics.viewports[primary_index];
        let primary_png = match &deliveries[primary_index] {
            PreviewScreenshotDelivery::Included { png, .. } => png.as_slice(),
            PreviewScreenshotDelivery::Omitted { .. } => {
                unreachable!("primary_index always points to an included screenshot")
            }
        };

        let stored = StoredPreview {
            id: preview_id,
            session_id,
            turn_id,
            html: Arc::from(prepared.html),
            png: Arc::from(primary_png),
            assets: prepared.assets,
            viewport_width: primary_vp.viewport_width,
            content_width: primary_vp.content_width,
            content_height: primary_vp.content_height,
            captured_height: primary_vp.captured_height,
            truncated: primary_vp.truncated,
            horizontal_overflow: primary_vp.horizontal_overflow,
            created_at: self.clock.now(),
        };
        if still_live() {
            let _ = self.store.insert_if_generation(stored, start_generation);
        }

        Ok(PreviewSuccess {
            diagnostics,
            deliveries,
        })
    }

    /// Reads an unpublished preview owned by `session_id`.
    pub fn get_preview(
        &self,
        session_id: SessionId,
        preview_id: &PreviewId,
    ) -> Option<StoredPreview> {
        self.store.get(session_id, preview_id)
    }

    /// Consumes an unpublished preview owned by `session_id` (used when
    /// publishing in `#1223`).
    pub fn take_preview(
        &self,
        session_id: SessionId,
        preview_id: &PreviewId,
    ) -> Option<StoredPreview> {
        self.store.take(session_id, preview_id)
    }

    /// Commits a checked unpublished preview belonging to `session_id` as an
    /// immutable session-owned visual and returns its fresh [`VisualId`] and
    /// labelled `shaman-visual` Markdown reference.
    pub(crate) async fn publish_preview(
        &self,
        session_id: SessionId,
        preview_id: &PreviewId,
        raw_title: &str,
        raw_description: &str,
        sessions: &SessionStore,
    ) -> Result<PublishVisualResult, PublishError> {
        if self.is_disabled() {
            return Err(PublishError::AuthoringDisabled);
        }
        let (title, description) = validate_publish_metadata(raw_title, raw_description)?;
        let Some(storage) = &self.storage else {
            return Err(PublishError::StorageUnavailable);
        };
        // Inspect and validate before removing from the store so any metadata,
        // size, image, or persistence error preserves the checked preview.
        let Some(preview) = self.store.get(session_id, preview_id) else {
            return Err(PublishError::PreviewNotFound(preview_id.clone()));
        };

        let document_bytes = preview.html.len();
        let still_bytes = preview.png.len();
        let authored_assets_bytes: usize = preview
            .assets
            .iter()
            .filter(|asset| asset.counts_toward_authored_limit())
            .fold(0usize, |acc, asset| acc.saturating_add(asset.bytes.len()));
        let total_bytes = document_bytes
            .saturating_add(still_bytes)
            .saturating_add(authored_assets_bytes);
        if total_bytes > MAX_PUBLISHED_VISUAL_BYTES {
            return Err(PublishError::TooLarge {
                bytes: total_bytes,
                limit: MAX_PUBLISHED_VISUAL_BYTES,
            });
        }

        let still_descriptor = describe_picture(&preview.png).ok_or_else(|| {
            PublishError::StorageFailed(
                "captured still preview is not a readable PNG image".to_owned(),
            )
        })?;
        let (still_width, still_height) = match still_descriptor.kind {
            AttachmentKind::Image { width, height } => (width, height),
            AttachmentKind::Unknown => (preview.viewport_width, preview.captured_height),
        };

        sessions
            .ensure_persisted(session_id, storage)
            .await
            .map_err(|error| PublishError::StorageFailed(error.to_string()))?;

        // Atomically claim the preview so concurrent calls cannot double-publish,
        // and restore it under its sampled generation if SQLite persistence fails.
        let Some((preview, generation)) = self.store.take_with_generation(session_id, preview_id)
        else {
            return Err(PublishError::PreviewNotFound(preview_id.clone()));
        };

        let visual_id = VisualId::fresh();
        let measurements = VisualMeasurements {
            viewport_width: preview.viewport_width,
            content_width: preview.content_width,
            content_height: preview.content_height,
            captured_height: preview.captured_height,
            truncated: preview.truncated,
            horizontal_overflow: preview.horizontal_overflow,
        };
        let asset_bindings: Vec<VisualAssetBinding> = preview
            .assets
            .iter()
            .map(|asset| VisualAssetBinding {
                key: asset.key.clone(),
                content_hash: asset.content_hash.clone(),
                mime_type: asset.mime_type.clone(),
                byte_length: asset.bytes.len() as u64,
            })
            .collect();
        let new_assets: Vec<NewVisualAsset> = preview
            .assets
            .iter()
            .map(|asset| NewVisualAsset {
                key: asset.key.clone(),
                content_hash: asset.content_hash.clone(),
                mime_type: asset.mime_type.clone(),
                bytes: asset.bytes.to_vec(),
            })
            .collect();

        if let Err(error) = storage
            .store_published_visual(NewPublishedVisual {
                id: visual_id.clone(),
                session_id,
                title: title.clone(),
                description: description.clone(),
                measurements,
                still_mime_type: still_descriptor.mime_type,
                still_width,
                still_height,
                still_bytes: preview.png.to_vec(),
                document_html: preview.html.as_bytes().to_vec(),
                assets: new_assets,
                created_at: self.clock.now(),
            })
            .await
        {
            let _ = self.store.insert_if_generation(preview, generation);
            return Err(PublishError::StorageFailed(error.to_string()));
        }

        let markdown_reference = visual_id.markdown_reference(&title);
        Ok(PublishVisualResult {
            visual_id,
            title,
            description,
            markdown_reference,
            measurements,
            document_bytes: document_bytes as u64,
            still_bytes: still_bytes as u64,
            assets: asset_bindings,
        })
    }

    /// Prepares a single self-contained standalone offline HTML export for one
    /// published visual owned by `session_id` inside Shaman-managed storage
    /// (`<export_dir>/<session_id>/<visual_id>/<suggested_filename>`), never
    /// writing to an agent-chosen path and leaving the Session unchanged.
    pub async fn export_visual(
        &self,
        session_id: SessionId,
        visual_id: &VisualId,
    ) -> Result<ExportVisualResult, ExportVisualError> {
        let Some(storage) = self.storage.as_ref() else {
            return Err(ExportVisualError::StorageUnavailable);
        };
        let Some(export_root) = self.export_dir.as_ref() else {
            return Err(ExportVisualError::StorageUnavailable);
        };

        let built = build_standalone_export_from_storage(storage, session_id, visual_id.clone())
            .await
            .map_err(|err| ExportVisualError::BuildFailed(err.to_string()))?
            .ok_or_else(|| ExportVisualError::NotFound {
                visual_id: visual_id.clone(),
            })?;

        let target_dir = export_root
            .join(session_id.to_string())
            .join(built.visual_id.as_str());
        let target_path = target_dir.join(&built.suggested_filename);
        let html_bytes = built.html.into_bytes();
        let byte_length = html_bytes.len() as u64;

        let written_path = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
            std::fs::create_dir_all(&target_dir).map_err(|err| err.to_string())?;
            let tmp_name = format!(".export-{}.tmp", uuid::Uuid::new_v4().simple());
            let tmp_path = target_dir.join(tmp_name);
            std::fs::write(&tmp_path, &html_bytes).map_err(|err| err.to_string())?;
            if let Err(err) = protect_current_user_file(&tmp_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err.to_string());
            }
            if let Err(err) = std::fs::rename(&tmp_path, &target_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err.to_string());
            }
            Ok(crate::paths::canonical(&target_path).unwrap_or(target_path))
        })
        .await
        .map_err(|err| ExportVisualError::WriteFailed(err.to_string()))?
        .map_err(ExportVisualError::WriteFailed)?;

        let download_path = session_visual_export_path(session_id, &built.visual_id);
        let visual_uri = built.visual_id.uri();
        Ok(ExportVisualResult {
            visual_id: built.visual_id,
            title: built.title,
            suggested_filename: built.suggested_filename,
            prepared_path: written_path.to_string_lossy().into_owned(),
            download_path,
            visual_uri,
            byte_length,
        })
    }

    /// Removes any prepared standalone HTML exports under Shaman-managed
    /// storage for `session_id` when that Session is deleted.
    pub fn delete_exports_for_session(&self, session_id: SessionId) {
        let Some(export_root) = self.export_dir.as_ref() else {
            return;
        };
        let session_dir = export_root.join(session_id.to_string());
        if let Err(err) = std::fs::remove_dir_all(&session_dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%session_id, "could not remove prepared visual exports: {err}");
        }
    }

    /// Discards all unpublished previews belonging to `session_id` (called when
    /// a Turn settles or the Session is deleted).
    pub fn discard_for_session(&self, session_id: SessionId) -> usize {
        self.store.discard_for_session(session_id)
    }

    /// Expires abandoned unpublished previews older than the configured TTL.
    pub fn expire_abandoned(&self) -> usize {
        self.store.expire_abandoned()
    }

    /// Count of live unpublished previews held for `session_id`.
    pub fn count_for_session(&self, session_id: SessionId) -> usize {
        self.store.count_for_session(session_id)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_viewport_warnings(
    viewport_width: u32,
    content_width: u32,
    content_height: u32,
    captured_height: u32,
    truncated: bool,
    horizontal_overflow: bool,
    readiness: PreviewReadiness,
    blocked_resources: &[PreviewResourceIssue],
    missing_resources: &[PreviewResourceIssue],
    exceptions: &[PreviewScriptException],
) -> Vec<String> {
    let mut warnings = Vec::new();
    if truncated {
        warnings.push(format!(
            "Screenshot was truncated at {captured_height} px height (full content height is \
             {content_height} px; cap is {MAX_CAPTURE_HEIGHT_PX} px)."
        ));
    }
    if horizontal_overflow {
        warnings.push(format!(
            "Content overflows horizontally ({content_width} px > {viewport_width} px viewport)."
        ));
    }
    if readiness.timed_out {
        let elapsed_s = f64::from(readiness.elapsed_ms) / 1000.0;
        let reason = match readiness.kind {
            PreviewReadinessKind::Deadline => "did not signal readiness before the deadline",
            _ => "did not settle before the readiness deadline",
        };
        warnings.push(format!(
            "Page {reason} ({elapsed_s:.1}s); captured the current frame."
        ));
    }
    if !blocked_resources.is_empty() {
        let count = blocked_resources.len();
        let noun = if count == 1 {
            "resource was"
        } else {
            "resources were"
        };
        warnings.push(format!(
            "{count} external or isolated {noun} blocked during preview."
        ));
    }
    if !missing_resources.is_empty() {
        let count = missing_resources.len();
        let noun = if count == 1 {
            "resource was"
        } else {
            "resources were"
        };
        warnings.push(format!(
            "{count} {noun} missing or failed to load during preview."
        ));
    }
    if !exceptions.is_empty() {
        let count = exceptions.len();
        let noun = if count == 1 {
            "uncaught script exception"
        } else {
            "uncaught script exceptions"
        };
        warnings.push(format!("{count} {noun} occurred during preview."));
    }
    warnings
}

fn base64_encoded_len(raw_bytes: usize) -> usize {
    raw_bytes.div_ceil(3).saturating_mul(4)
}

fn build_bounded_preview_response(
    preview_id: PreviewId,
    mut viewport_diags: Vec<PreviewViewportDiagnostics>,
    viewport_pngs: Vec<Vec<u8>>,
    max_tool_image_bytes: usize,
    max_tool_payload_bytes: usize,
) -> Result<
    (
        PreviewVisualDiagnostics,
        Vec<PreviewScreenshotDelivery>,
        usize,
    ),
    PreviewError,
> {
    let total_viewports = viewport_diags.len();
    debug_assert_eq!(total_viewports, viewport_pngs.len());
    debug_assert!(total_viewports >= 1);

    let b64_lens: Vec<usize> = viewport_pngs
        .iter()
        .map(|png| base64_encoded_len(png.len()))
        .collect();

    // First estimate base JSON size + label overhead without omitting anything.
    let base_diagnostics = assemble_diagnostics(
        preview_id.clone(),
        &viewport_diags,
        false,
        total_viewports,
        0,
        0,
        max_tool_payload_bytes,
    );
    let base_json_bytes = serde_json::to_string(&base_diagnostics).map_or(0, |s| s.len());
    let mut used_bytes = base_json_bytes;
    let mut included_flags = vec![false; total_viewports];

    for idx in 0..total_viewports {
        let img_b64 = b64_lens[idx];
        let label_len =
            format_viewport_screenshot_label(idx, total_viewports, &viewport_diags[idx]).len();
        if img_b64 > max_tool_image_bytes {
            viewport_diags[idx].screenshot_included = false;
            viewport_diags[idx].screenshot_omitted_reason = Some(format!(
                "screenshot encoded size ({}) exceeds per-image provider payload limit ({})",
                format_compact_bytes(img_b64),
                format_compact_bytes(max_tool_image_bytes)
            ));
        } else if used_bytes.saturating_add(img_b64).saturating_add(label_len)
            > max_tool_payload_bytes
        {
            viewport_diags[idx].screenshot_included = false;
            viewport_diags[idx].screenshot_omitted_reason = Some(format!(
                "adding this screenshot ({}) would exceed the provider payload limit ({})",
                format_compact_bytes(img_b64),
                format_compact_bytes(max_tool_payload_bytes)
            ));
        } else {
            included_flags[idx] = true;
            used_bytes = used_bytes.saturating_add(img_b64).saturating_add(label_len);
        }
    }

    // Reconcile final serialized JSON + label + image bytes so adding omission
    // warnings cannot silently push the total past `max_tool_payload_bytes`.
    loop {
        let included_count = included_flags.iter().filter(|&&inc| inc).count();
        if included_count == 0 {
            let total_img_bytes: usize = b64_lens.iter().copied().sum();
            let total_needed = base_json_bytes.saturating_add(total_img_bytes);
            let single_image_exceeded = total_viewports == 1 && b64_lens[0] > max_tool_image_bytes;
            let (bytes, limit) = if single_image_exceeded {
                (b64_lens[0], max_tool_image_bytes)
            } else {
                (total_needed, max_tool_payload_bytes)
            };
            return Err(PreviewError::PayloadTooLarge {
                bytes,
                limit,
                viewport_count: total_viewports,
            });
        }

        let omitted_count = total_viewports - included_count;
        let payload_limited = omitted_count > 0;
        let label_bytes: usize = viewport_diags
            .iter()
            .enumerate()
            .map(|(idx, vp)| format_viewport_screenshot_label(idx, total_viewports, vp).len())
            .sum();
        let included_img_bytes: usize = b64_lens
            .iter()
            .enumerate()
            .filter(|(idx, _)| included_flags[*idx])
            .map(|(_, len)| *len)
            .sum();

        let tentative = assemble_diagnostics(
            preview_id.clone(),
            &viewport_diags,
            payload_limited,
            included_count,
            omitted_count,
            base_json_bytes
                .saturating_add(label_bytes)
                .saturating_add(included_img_bytes),
            max_tool_payload_bytes,
        );
        let final_json_bytes = serde_json::to_string(&tentative).map_or(0, |s| s.len());
        let actual_total = final_json_bytes
            .saturating_add(label_bytes)
            .saturating_add(included_img_bytes);

        if actual_total <= max_tool_payload_bytes {
            let diagnostics = assemble_diagnostics(
                preview_id,
                &viewport_diags,
                payload_limited,
                included_count,
                omitted_count,
                actual_total,
                max_tool_payload_bytes,
            );
            let primary_index = included_flags
                .iter()
                .position(|&inc| inc)
                .expect("at least one screenshot is included");
            let deliveries = viewport_diags
                .iter()
                .enumerate()
                .zip(viewport_pngs)
                .map(|((idx, vp), png)| {
                    let label_text = format_viewport_screenshot_label(idx, total_viewports, vp);
                    if vp.screenshot_included {
                        PreviewScreenshotDelivery::Included { label_text, png }
                    } else {
                        PreviewScreenshotDelivery::Omitted { label_text }
                    }
                })
                .collect();
            return Ok((diagnostics, deliveries, primary_index));
        }

        // Drop the last included screenshot to make room for the omission notice.
        let Some(drop_idx) = included_flags.iter().rposition(|&inc| inc) else {
            unreachable!("included_count > 0 guarantees at least one true entry");
        };
        included_flags[drop_idx] = false;
        viewport_diags[drop_idx].screenshot_included = false;
        viewport_diags[drop_idx].screenshot_omitted_reason = Some(format!(
            "adding this screenshot ({}) would exceed the provider payload limit ({})",
            format_compact_bytes(b64_lens[drop_idx]),
            format_compact_bytes(max_tool_payload_bytes)
        ));
    }
}

fn assemble_diagnostics(
    preview_id: PreviewId,
    viewports: &[PreviewViewportDiagnostics],
    payload_limited: bool,
    screenshots_included: usize,
    screenshots_omitted: usize,
    payload_bytes: usize,
    payload_limit_bytes: usize,
) -> PreviewVisualDiagnostics {
    let primary = &viewports[0];
    let mut top_warnings = if viewports.len() == 1 {
        primary.warnings.clone()
    } else {
        Vec::new()
    };
    if payload_limited {
        let omitted_labels: Vec<&str> = viewports
            .iter()
            .filter(|vp| !vp.screenshot_included)
            .map(|vp| vp.label.as_str())
            .collect();
        let noun = if screenshots_omitted == 1 {
            "screenshot was"
        } else {
            "screenshots were"
        };
        top_warnings.push(format!(
            "{screenshots_omitted} of {} viewport {noun} omitted ({}) to stay within the \
             provider payload limit ({}); re-run preview_visual with fewer viewports or narrower \
             widths to inspect them.",
            viewports.len(),
            omitted_labels.join(", "),
            format_compact_bytes(payload_limit_bytes),
        ));
    }

    PreviewVisualDiagnostics {
        preview_id,
        viewport_width: primary.viewport_width,
        appearance: primary.appearance,
        content_width: primary.content_width,
        content_height: primary.content_height,
        captured_height: primary.captured_height,
        truncated: viewports.iter().any(|vp| vp.truncated),
        horizontal_overflow: viewports.iter().any(|vp| vp.horizontal_overflow),
        readiness: Some(primary.readiness),
        console: primary.console.clone(),
        console_truncated: primary.console_truncated,
        exceptions: primary.exceptions.clone(),
        exceptions_truncated: primary.exceptions_truncated,
        blocked_resources: primary.blocked_resources.clone(),
        blocked_resources_truncated: primary.blocked_resources_truncated,
        missing_resources: primary.missing_resources.clone(),
        missing_resources_truncated: primary.missing_resources_truncated,
        warnings: top_warnings,
        viewports: viewports.to_vec(),
        payload_limited,
        screenshots_included: Some(screenshots_included),
        screenshots_omitted: (screenshots_omitted > 0).then_some(screenshots_omitted),
        payload_bytes: Some(payload_bytes as u64),
        payload_limit_bytes: Some(payload_limit_bytes as u64),
    }
}

pub(crate) fn is_valid_png(bytes: &[u8]) -> bool {
    bytes.len() >= PNG_SIGNATURE.len() && bytes[..PNG_SIGNATURE.len()] == PNG_SIGNATURE
}

fn bound_console(
    entries: Vec<PreviewConsoleEntry>,
    already_truncated: bool,
) -> (Vec<PreviewConsoleEntry>, bool) {
    let mut out = Vec::new();
    let mut truncated = already_truncated;
    let mut total_chars = 0usize;

    for entry in entries {
        if out.len() >= MAX_CONSOLE_ENTRIES || total_chars >= MAX_CONSOLE_TOTAL_CHARS {
            truncated = true;
            break;
        }
        let (text, cut) = truncate_chars(&entry.text, MAX_CONSOLE_ENTRY_CHARS);
        if cut {
            truncated = true;
        }
        let remaining = MAX_CONSOLE_TOTAL_CHARS.saturating_sub(total_chars);
        let (text, cut_total) = truncate_chars(&text, remaining);
        if cut_total {
            truncated = true;
        }
        total_chars += text.chars().count();
        out.push(PreviewConsoleEntry {
            level: entry.level,
            text,
        });
    }

    (out, truncated)
}

fn bound_exceptions(
    entries: Vec<PreviewScriptException>,
    already_truncated: bool,
) -> (Vec<PreviewScriptException>, bool) {
    let mut out = Vec::new();
    let mut truncated = already_truncated;

    for entry in entries {
        if out.len() >= MAX_EXCEPTION_ENTRIES {
            truncated = true;
            break;
        }
        let (message, cut) = truncate_chars(&entry.message, MAX_EXCEPTION_CHARS);
        if cut {
            truncated = true;
        }
        out.push(PreviewScriptException {
            message,
            line: entry.line,
            column: entry.column,
        });
    }

    (out, truncated)
}

fn bound_resources(
    entries: Vec<PreviewResourceIssue>,
    already_truncated: bool,
) -> (Vec<PreviewResourceIssue>, bool) {
    let mut out = Vec::new();
    let mut truncated = already_truncated;

    for entry in entries {
        if out.len() >= MAX_RESOURCE_ISSUES {
            truncated = true;
            break;
        }
        let (url, cut_url) = truncate_chars(&entry.url, MAX_RESOURCE_URL_CHARS);
        let (reason, cut_reason) = truncate_chars(&entry.reason, MAX_RESOURCE_URL_CHARS);
        if cut_url || cut_reason {
            truncated = true;
        }
        out.push(PreviewResourceIssue {
            url,
            resource_type: entry.resource_type,
            reason,
        });
    }

    (out, truncated)
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        (format!("{taken}…"), true)
    } else {
        (taken, false)
    }
}

/// Formats a compact byte length for Tool Call inputs and diagnostics (never echoes raw HTML).
pub(crate) fn format_compact_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::{Barrier, Notify};

    use super::*;

    fn minimal_png() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([0x22, 0x88, 0xee, 0xff]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("encode minimal PNG");
        out
    }

    struct StubRunner {
        template: PreviewViewportRenderOutput,
    }

    #[async_trait]
    impl VisualPreviewRunner for StubRunner {
        async fn render(
            &self,
            request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            let viewports = request
                .viewports
                .iter()
                .map(|spec| {
                    let mut out = self.template.clone();
                    out.label = spec.label.clone();
                    out.viewport_width = spec.width;
                    out.appearance = spec.appearance;
                    out
                })
                .collect();
            Ok(PreviewRenderOutput { viewports })
        }
    }

    fn clean_viewport_output(png: Vec<u8>) -> PreviewViewportRenderOutput {
        PreviewViewportRenderOutput {
            label: "desktop".to_owned(),
            viewport_width: DEFAULT_VIEWPORT_WIDTH_PX,
            appearance: PreviewAppearance::Light,
            png,
            content_width: DEFAULT_VIEWPORT_WIDTH_PX,
            content_height: 360,
            captured_height: 360,
            readiness: PreviewReadiness::default(),
            console: vec![],
            console_truncated: false,
            exceptions: vec![],
            exceptions_truncated: false,
            blocked_resources: vec![],
            blocked_resources_truncated: false,
            missing_resources: vec![],
            missing_resources_truncated: false,
        }
    }

    #[tokio::test]
    async fn bounds_diagnostics_flags_truncation_and_overflow_and_stores_session_scoped_preview() {
        let (clock, _hand) = ServerClock::manual();
        let runner = Arc::new(StubRunner {
            template: PreviewViewportRenderOutput {
                label: "desktop".to_owned(),
                viewport_width: 760,
                appearance: PreviewAppearance::Light,
                png: minimal_png(),
                content_width: 980,
                content_height: 5_200,
                captured_height: 4_000,
                readiness: PreviewReadiness::default(),
                console: (0..65)
                    .map(|i| PreviewConsoleEntry {
                        level: "log".to_owned(),
                        text: format!("line-{i}-{}", "x".repeat(600)),
                    })
                    .collect(),
                console_truncated: false,
                exceptions: vec![PreviewScriptException {
                    message: "TypeError: boom".to_owned(),
                    line: Some(3),
                    column: Some(9),
                }],
                exceptions_truncated: false,
                blocked_resources: vec![PreviewResourceIssue {
                    url: "https://cdn.example.com/lib.js".to_owned(),
                    resource_type: "script".to_owned(),
                    reason: "blocked by preview isolation".to_owned(),
                }],
                blocked_resources_truncated: false,
                missing_resources: vec![PreviewResourceIssue {
                    url: "data:image/png;base64,broken".to_owned(),
                    resource_type: "image".to_owned(),
                    reason: "failed to decode".to_owned(),
                }],
                missing_resources_truncated: false,
            },
        });
        let service = VisualPreviewService::new(runner, clock, VisualPreviewConfig::default());
        let session_a = SessionId::new();
        let session_b = SessionId::new();

        let result = service
            .preview_inline(
                session_a,
                Some(TurnId::new()),
                "<p>hello</p>".to_owned(),
                None,
            )
            .await
            .expect("preview succeeds");

        assert_eq!(result.diagnostics.viewport_width, DEFAULT_VIEWPORT_WIDTH_PX);
        assert_eq!(result.diagnostics.content_height, 5_200);
        assert_eq!(result.diagnostics.captured_height, MAX_CAPTURE_HEIGHT_PX);
        assert!(result.diagnostics.truncated);
        assert!(result.diagnostics.horizontal_overflow);
        assert!(result.diagnostics.console_truncated);
        assert!(result.diagnostics.console.len() <= MAX_CONSOLE_ENTRIES);
        assert_eq!(result.diagnostics.exceptions.len(), 1);
        assert_eq!(result.diagnostics.blocked_resources.len(), 1);
        assert_eq!(result.diagnostics.missing_resources.len(), 1);
        assert!(
            result
                .diagnostics
                .warnings
                .iter()
                .any(|w| w.contains("truncated"))
        );
        assert!(
            result
                .diagnostics
                .warnings
                .iter()
                .any(|w| w.contains("overflows horizontally"))
        );
        assert!(is_valid_png(
            result.primary_png().expect("primary PNG present")
        ));

        assert!(
            service
                .get_preview(session_a, &result.diagnostics.preview_id)
                .is_some()
        );
        assert!(
            service
                .get_preview(session_b, &result.diagnostics.preview_id)
                .is_none()
        );
    }

    #[tokio::test]
    async fn enforces_concurrency_cap_and_timeout() {
        struct HoldingRunner {
            calls: Arc<AtomicUsize>,
            active: Arc<AtomicUsize>,
            peak: Arc<AtomicUsize>,
            entered: Arc<Barrier>,
            release: tokio::sync::watch::Receiver<bool>,
        }

        #[async_trait]
        impl VisualPreviewRunner for HoldingRunner {
            async fn render(
                &self,
                request: &PreviewRequest,
                _timeout: Duration,
            ) -> Result<PreviewRenderOutput, PreviewError> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(current, Ordering::SeqCst);
                if call < 2 {
                    self.entered.wait().await;
                    let mut rx = self.release.clone();
                    let _ = rx.wait_for(|&released| released).await;
                }
                self.active.fetch_sub(1, Ordering::SeqCst);
                let mut vp = clean_viewport_output(minimal_png());
                vp.viewport_width = request.primary_viewport_width();
                vp.content_width = vp.viewport_width;
                vp.content_height = 200;
                vp.captured_height = 200;
                Ok(PreviewRenderOutput::single(vp))
            }
        }

        struct HangingRunner {
            entered: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl VisualPreviewRunner for HangingRunner {
            async fn render(
                &self,
                _request: &PreviewRequest,
                _timeout: Duration,
            ) -> Result<PreviewRenderOutput, PreviewError> {
                self.entered.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<Result<PreviewRenderOutput, PreviewError>>().await
            }
        }

        // 1. Concurrency cap: at most 2 renders run simultaneously while a third waits.
        let calls = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Barrier::new(3));
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);

        let runner = Arc::new(HoldingRunner {
            calls: calls.clone(),
            active: active.clone(),
            peak: peak.clone(),
            entered: entered.clone(),
            release: release_rx,
        });
        let (clock, _hand) = ServerClock::manual();
        let service = VisualPreviewService::new(
            runner,
            clock,
            VisualPreviewConfig {
                timeout: Duration::from_secs(2),
                max_concurrent: 2,
                ttl: Duration::from_secs(60),
                sweep_interval: Duration::from_secs(60),
                ..VisualPreviewConfig::default()
            },
        );

        let s1 = service.clone();
        let s2 = service.clone();
        let s3 = service.clone();
        let t1 = tokio::spawn(async move {
            s1.preview_inline(SessionId::new(), None, "<p>1</p>".to_owned(), None)
                .await
        });
        let t2 = tokio::spawn(async move {
            s2.preview_inline(SessionId::new(), None, "<p>2</p>".to_owned(), None)
                .await
        });

        // Wait until both concurrency slots are occupied.
        entered.wait().await;
        assert_eq!(active.load(Ordering::SeqCst), 2);
        assert_eq!(peak.load(Ordering::SeqCst), 2);

        // Start a third concurrent call while both slots are held; it must queue without entering.
        let t3 = tokio::spawn(async move {
            s3.preview_inline(SessionId::new(), None, "<p>3</p>".to_owned(), None)
                .await
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            peak.load(Ordering::SeqCst),
            2,
            "never exceeds concurrency 2"
        );

        let _ = release_tx.send(true);
        assert!(t1.await.expect("join t1").is_ok());
        assert!(t2.await.expect("join t2").is_ok());
        assert!(t3.await.expect("join t3").is_ok());
        assert_eq!(
            peak.load(Ordering::SeqCst),
            2,
            "never exceeds concurrency 2"
        );

        // 2. Queue saturation: when all slots remain busy past timeout, return ConcurrencyBusy.
        let hanging_entered = Arc::new(AtomicUsize::new(0));
        let (clock, _hand) = ServerClock::manual();
        let bounded = VisualPreviewService::new(
            Arc::new(HangingRunner {
                entered: hanging_entered.clone(),
            }),
            clock,
            VisualPreviewConfig {
                timeout: Duration::from_millis(50),
                max_concurrent: 2,
                ttl: Duration::from_secs(60),
                sweep_interval: Duration::from_secs(60),
                ..VisualPreviewConfig::default()
            },
        );
        let held_permits = bounded
            .semaphore
            .clone()
            .acquire_many_owned(2)
            .await
            .expect("hold both concurrency permits");
        let err = bounded
            .preview_inline(SessionId::new(), None, "<p>busy</p>".to_owned(), None)
            .await
            .expect_err("saturated queue must time out waiting for a slot");
        assert!(matches!(err, PreviewError::ConcurrencyBusy(_)), "{err:?}");
        assert_eq!(
            hanging_entered.load(Ordering::SeqCst),
            0,
            "busy call must not invoke runner"
        );
        drop(held_permits);

        // 3. Render timeout: once a slot is acquired, a stuck render returns TimedOut.
        let err = bounded
            .preview_inline(SessionId::new(), None, "<p>hang</p>".to_owned(), None)
            .await
            .expect_err("hung render must time out");
        assert!(matches!(err, PreviewError::TimedOut(_)), "{err:?}");
        assert_eq!(hanging_entered.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn late_preview_completing_after_discard_is_not_stored() {
        struct PausingRunner {
            entered: Arc<Barrier>,
            release: Arc<Notify>,
        }

        #[async_trait]
        impl VisualPreviewRunner for PausingRunner {
            async fn render(
                &self,
                request: &PreviewRequest,
                _timeout: Duration,
            ) -> Result<PreviewRenderOutput, PreviewError> {
                self.entered.wait().await;
                self.release.notified().await;
                let mut vp = clean_viewport_output(minimal_png());
                vp.viewport_width = request.primary_viewport_width();
                vp.content_width = vp.viewport_width;
                vp.content_height = 300;
                vp.captured_height = 300;
                Ok(PreviewRenderOutput::single(vp))
            }
        }

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Notify::new());
        let runner = Arc::new(PausingRunner {
            entered: entered.clone(),
            release: release.clone(),
        });
        let (clock, _hand) = ServerClock::manual();
        let service = VisualPreviewService::new(runner, clock, VisualPreviewConfig::default());
        let session_id = SessionId::new();

        let service_task = service.clone();
        let render_task = tokio::spawn(async move {
            service_task
                .preview_inline(session_id, None, "<p>late</p>".to_owned(), None)
                .await
        });

        // Wait until the render is in flight, then discard the session (as Turn settlement does).
        entered.wait().await;
        service.discard_for_session(session_id);
        release.notify_one();

        let outcome = render_task
            .await
            .expect("task joins")
            .expect("render returns");
        assert!(
            service
                .get_preview(session_id, &outcome.diagnostics.preview_id)
                .is_none(),
            "late preview completing after discard must not be stored"
        );
        assert_eq!(service.count_for_session(session_id), 0);
    }

    #[tokio::test]
    async fn failed_publish_preserves_checked_preview_for_retry() {
        use crate::{
            protocol::{CreateSessionRequest, ExecutionDirectory, InitialPrompt, PromptId},
            storage::{StorageRepository, StorageWriter},
        };

        let data_dir = tempfile::tempdir().expect("temp data dir");
        let work_dir = tempfile::tempdir().expect("temp workspace dir");
        let repository = StorageRepository::open(data_dir.path())
            .await
            .expect("open storage");
        let (_writer, sink) = StorageWriter::spawn(repository.clone());
        let sessions = SessionStore::new(Default::default(), sink, Vec::new(), Default::default());

        let created = sessions
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: work_dir.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Draw latency chart".to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .expect("create session");
        let crate::sessions::StoreOutcome::Created(snapshot) = created else {
            panic!("expected created session");
        };
        let session_id = snapshot.session.id;

        let runner = Arc::new(StubRunner {
            template: clean_viewport_output(minimal_png()),
        });
        let (clock, _hand) = ServerClock::manual();
        let service = VisualPreviewService::new(runner, clock, VisualPreviewConfig::default())
            .with_storage(repository.clone());

        let preview = service
            .preview_inline(
                session_id,
                None,
                "<!doctype html><main><p>Retryable visual</p></main>".to_owned(),
                None,
            )
            .await
            .expect("preview succeeds");
        let preview_id = preview.diagnostics.preview_id;

        // 1. A persistence failure (empty SessionStore without this session)
        //    must NOT consume the checked preview.
        let other_dir = tempfile::tempdir().expect("other data dir");
        let other_repo = StorageRepository::open(other_dir.path())
            .await
            .expect("open other storage");
        let (_other_writer, other_sink) = StorageWriter::spawn(other_repo);
        let empty_sessions = SessionStore::new(
            Default::default(),
            other_sink,
            Vec::new(),
            Default::default(),
        );

        let failed = service
            .publish_preview(
                session_id,
                &preview_id,
                "Build latency",
                "Bar chart comparing build durations across commits.",
                &empty_sessions,
            )
            .await
            .expect_err("unregistered session fails persistence");
        assert!(
            matches!(failed, PublishError::StorageFailed(_)),
            "{failed:?}"
        );
        assert!(
            service.get_preview(session_id, &preview_id).is_some(),
            "checked preview must remain available after failed persistence"
        );

        // 2. An oversized preview fails TooLarge without consuming the preview.
        let huge_id = PreviewId::fresh();
        service.store.insert(StoredPreview {
            id: huge_id.clone(),
            session_id,
            turn_id: None,
            html: Arc::from("<p>huge</p>"),
            png: Arc::from(minimal_png()),
            assets: vec![CapturedVisualAsset {
                key: "huge.bin".to_owned(),
                content_hash: "deadbeef".to_owned(),
                mime_type: "application/octet-stream".to_owned(),
                bytes: Arc::from(vec![0u8; MAX_PUBLISHED_VISUAL_BYTES + 1]),
                kind: CapturedAssetKind::EmbeddedImage,
            }],
            viewport_width: 760,
            content_width: 760,
            content_height: 360,
            captured_height: 360,
            truncated: false,
            horizontal_overflow: false,
            created_at: service.clock.now(),
        });
        let too_large = service
            .publish_preview(
                session_id,
                &huge_id,
                "Oversize visual",
                "Visual exceeding the maximum persisted byte budget.",
                &sessions,
            )
            .await
            .expect_err("oversized preview fails");
        assert!(
            matches!(too_large, PublishError::TooLarge { .. }),
            "{too_large:?}"
        );
        assert!(
            service.get_preview(session_id, &huge_id).is_some(),
            "oversized preview is not destroyed on TooLarge error"
        );

        // 3. A failed downstream SQLite commit restores the preview under its
        //    live generation, while a discard prevents resurrection.
        let (taken, generation) = service
            .store
            .take_with_generation(session_id, &preview_id)
            .expect("preview still held");
        assert!(service.store.insert_if_generation(taken, generation));
        assert!(service.get_preview(session_id, &preview_id).is_some());

        // 4. Retrying publication against the real SessionStore now succeeds
        //    and consumes the preview.
        let published = service
            .publish_preview(
                session_id,
                &preview_id,
                "Build latency",
                "Bar chart comparing build durations across commits.",
                &sessions,
            )
            .await
            .expect("retry succeeds with preserved preview");
        assert!(published.visual_id.as_str().starts_with("vis_"));
        assert!(
            service.get_preview(session_id, &preview_id).is_none(),
            "successful publish consumes the preview"
        );
    }

    fn sized_png(min_bytes: usize) -> Vec<u8> {
        let mut png = minimal_png();
        if png.len() < min_bytes {
            // Encode a pseudo-random RGBA image so the PNG stays valid and incompressible.
            let side = ((min_bytes as f64) / 3.0).sqrt().ceil() as u32 + 4;
            let mut img = image::RgbaImage::new(side, side);
            let mut state = 0x9e37_79b9_u32;
            for p in img.pixels_mut() {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                p.0 = [
                    (state >> 24) as u8,
                    (state >> 16) as u8,
                    (state >> 8) as u8,
                    0xff,
                ];
            }
            png.clear();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .expect("encode sized PNG");
        }
        png
    }

    #[tokio::test]
    async fn handles_provider_payload_limits_explicitly_for_partial_and_full_overflow() {
        let big_png = sized_png(2_400);
        let b64_one = base64_encoded_len(big_png.len());
        assert!(b64_one >= 2_400);

        let (clock, _hand) = ServerClock::manual();
        let runner = Arc::new(StubRunner {
            template: clean_viewport_output(big_png.clone()),
        });

        // 1. Payload budget fits 1 screenshot + diagnostics JSON, but not 2 screenshots:
        //    second screenshot must be explicitly omitted, never silently truncated.
        let partial_limit = b64_one + 2_500;
        let partial_service = VisualPreviewService::new(
            runner.clone(),
            clock.clone(),
            VisualPreviewConfig {
                max_tool_image_bytes: b64_one + 1_000,
                max_tool_payload_bytes: partial_limit,
                ..VisualPreviewConfig::default()
            },
        );
        let session_id = SessionId::new();
        let outcome = partial_service
            .preview_with_progress(
                session_id,
                None,
                PreviewParams {
                    input: PreviewInput::InlineHtml("<p>responsive</p>".to_owned()),
                    scope: Err("no scope".to_owned()),
                    viewports: vec![
                        PreviewViewportInput {
                            label: Some("desktop".to_owned()),
                            width: 760,
                            appearance: Some(PreviewAppearance::Light),
                        },
                        PreviewViewportInput {
                            label: Some("phone".to_owned()),
                            width: 390,
                            appearance: Some(PreviewAppearance::Dark),
                        },
                    ],
                    default_appearance: PreviewAppearance::Light,
                },
                || true,
                |_| {},
            )
            .await
            .expect("partial payload budget succeeds with explicit omission");

        assert!(outcome.diagnostics.payload_limited);
        assert_eq!(outcome.diagnostics.screenshots_included, Some(1));
        assert_eq!(outcome.diagnostics.screenshots_omitted, Some(1));
        assert!(outcome.diagnostics.viewports[0].screenshot_included);
        assert!(!outcome.diagnostics.viewports[1].screenshot_included);
        assert!(
            outcome.diagnostics.viewports[1]
                .screenshot_omitted_reason
                .as_deref()
                .is_some_and(|r| r.contains("payload limit"))
        );
        assert!(
            outcome
                .diagnostics
                .warnings
                .iter()
                .any(|w| w.contains("phone") && w.contains("provider payload limit"))
        );
        assert!(matches!(
            &outcome.deliveries[0],
            PreviewScreenshotDelivery::Included { .. }
        ));
        assert!(matches!(
            &outcome.deliveries[1],
            PreviewScreenshotDelivery::Omitted { label_text } if label_text.contains("omitted")
        ));
        assert!(
            outcome
                .diagnostics
                .payload_bytes
                .expect("payload bytes recorded")
                <= partial_limit as u64
        );

        // 2. When not even one screenshot fits the per-image or total limit,
        //    refuse explicitly with PayloadTooLarge instead of returning 0 images.
        let strict_service = VisualPreviewService::new(
            runner,
            clock,
            VisualPreviewConfig {
                max_tool_image_bytes: b64_one - 1,
                max_tool_payload_bytes: b64_one * 4,
                ..VisualPreviewConfig::default()
            },
        );
        let err = strict_service
            .preview_inline(session_id, None, "<p>too big</p>".to_owned(), None)
            .await
            .expect_err("zero fitting screenshots must fail explicitly");
        assert!(
            matches!(err, PreviewError::PayloadTooLarge { .. }),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn publish_preview_excludes_bundled_library_bytes_from_25_mib_authored_limit() {
        use crate::{
            protocol::{CreateSessionRequest, ExecutionDirectory, InitialPrompt, PromptId},
            storage::{StorageRepository, StorageWriter},
        };

        let data_dir = tempfile::tempdir().expect("temp data dir");
        let work_dir = tempfile::tempdir().expect("temp workspace dir");
        let storage = StorageRepository::open(data_dir.path())
            .await
            .expect("open repo");
        let (_writer, sink) = StorageWriter::spawn(storage.clone());
        let sessions = SessionStore::new(Default::default(), sink, Vec::new(), Default::default());
        let created = sessions
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: work_dir.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Draw chart with bundled library".to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .expect("create session");
        let crate::sessions::StoreOutcome::Created(snapshot) = created else {
            panic!("expected created session");
        };
        let session_id = snapshot.session.id;

        let (clock, _hand) = ServerClock::manual();
        let runner = Arc::new(StubRunner {
            template: clean_viewport_output(minimal_png()),
        });
        let service = VisualPreviewService::new(runner, clock, VisualPreviewConfig::default())
            .with_storage(storage);

        let preview_id = PreviewId::fresh();
        let lib_bytes = vec![b'x'; MAX_PUBLISHED_VISUAL_BYTES + 1024];
        let lib_hash = sha256_hex(&lib_bytes);
        service.store.insert(StoredPreview {
            id: preview_id.clone(),
            session_id,
            turn_id: None,
            html: Arc::from("<!doctype html><script src=\"libs/huge/huge.js\"></script>"),
            png: Arc::from(minimal_png()),
            assets: vec![CapturedVisualAsset {
                key: "libs/huge/huge.js".to_owned(),
                content_hash: lib_hash.clone(),
                mime_type: "application/javascript".to_owned(),
                bytes: Arc::from(lib_bytes),
                kind: CapturedAssetKind::BundledLibraryRuntime,
            }],
            viewport_width: 760,
            content_width: 760,
            content_height: 320,
            captured_height: 320,
            truncated: false,
            horizontal_overflow: false,
            created_at: service.clock.now(),
        });

        let published = service
            .publish_preview(
                session_id,
                &preview_id,
                "Large bundled library chart",
                "Chart relying on a large bundled library stays outside the 25 MiB authored allowance.",
                &sessions,
            )
            .await
            .expect("bundled library assets must not count toward 25 MiB authored publish limit");
        assert_eq!(published.assets.len(), 1);
        assert_eq!(published.assets[0].key, "libs/huge/huge.js");
        assert_eq!(published.assets[0].content_hash, lib_hash);
    }
}
