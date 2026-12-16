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
mod store;
mod validation;

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use tokio::sync::Semaphore;

pub use cdp::{RealVisualPreviewRunner, isolated_preview_args};
pub use store::{CapturedVisualAsset, StoredPreview};
pub(crate) use validation::VIEWPORT_HEIGHT_UNITS_DISPLAY;

use crate::{
    attachments::describe_picture,
    clock::ServerClock,
    preview_browser::FALLBACK_NOTE,
    protocol::{
        AttachmentKind, MAX_PUBLISHED_VISUAL_BYTES, MAX_VISUAL_DESCRIPTION_CHARS,
        MAX_VISUAL_TITLE_CHARS, MIN_VISUAL_DESCRIPTION_CHARS, PreviewConsoleEntry, PreviewId,
        PreviewResourceIssue, PreviewScriptException, PreviewVisualDiagnostics,
        PublishVisualResult, SessionId, TurnId, VisualAssetBinding, VisualId, VisualMeasurements,
    },
    sessions::SessionStore,
    storage::{NewPublishedVisual, NewVisualAsset, StorageRepository},
};

/// Default viewport width in CSS pixels: Shaman's desktop transcript column width.
pub const DEFAULT_VIEWPORT_WIDTH_PX: u32 = 760;

/// Minimum supported viewport width in CSS pixels.
pub const MIN_VIEWPORT_WIDTH_PX: u32 = 240;

/// Maximum supported viewport width in CSS pixels.
pub const MAX_VIEWPORT_WIDTH_PX: u32 = 1_600;

/// Maximum inline HTML payload size in bytes (512 KiB).
pub const MAX_INLINE_HTML_BYTES: usize = 512 * 1024;

/// Maximum screenshot capture height in CSS pixels.
pub const MAX_CAPTURE_HEIGHT_PX: u32 = 4_000;

/// Default execution timeout per preview call (20 seconds).
pub const DEFAULT_PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);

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

/// Parameters passed to a [`VisualPreviewRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewRequest {
    pub html: String,
    pub viewport_width: u32,
}

/// Raw capture and diagnostics produced by a [`VisualPreviewRunner`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewRenderOutput {
    pub png: Vec<u8>,
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub console: Vec<PreviewConsoleEntry>,
    pub console_truncated: bool,
    pub exceptions: Vec<PreviewScriptException>,
    pub exceptions_truncated: bool,
    pub blocked_resources: Vec<PreviewResourceIssue>,
    pub blocked_resources_truncated: bool,
    pub missing_resources: Vec<PreviewResourceIssue>,
    pub missing_resources_truncated: bool,
}

/// Actionable failure returned when a visual preview cannot be produced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewError {
    InvalidInput(String),
    HtmlTooLarge { bytes: usize, limit: usize },
    ViewportHeightFeedbackLoop { detail: String },
    BrowserUnavailable { reason: String, remedy: String },
    TimedOut(Duration),
    ConcurrencyBusy(Duration),
    ExecutionFailed(String),
    InvalidScreenshot(String),
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(reason) => write!(f, "{reason}"),
            Self::HtmlTooLarge { bytes, limit } => write!(
                f,
                "Inline HTML is {bytes} bytes, exceeding the {} KiB limit ({limit} bytes). \
                 Reduce the document size or simplify the visual.",
                limit / 1024
            ),
            Self::ViewportHeightFeedbackLoop { detail } => write!(
                f,
                "Preview rejected: {detail}. Use explicit heights (`px`, `rem`), aspect ratios, \
                 or content-driven layout instead of viewport-height units \
                 ({VIEWPORT_HEIGHT_UNITS_DISPLAY})."
            ),
            Self::BrowserUnavailable { reason, remedy } => write!(
                f,
                "Visual preview is unavailable: {reason}. {remedy} {FALLBACK_NOTE}"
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

/// Successful output returned by [`VisualPreviewService::preview_inline`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewSuccess {
    pub diagnostics: PreviewVisualDiagnostics,
    pub png: Vec<u8>,
}

/// Runtime limits and timings for [`VisualPreviewService`], injectable for tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VisualPreviewConfig {
    pub timeout: Duration,
    pub max_concurrent: usize,
    pub ttl: Duration,
    pub sweep_interval: Duration,
}

impl Default for VisualPreviewConfig {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_PREVIEW_TIMEOUT,
            max_concurrent: DEFAULT_MAX_CONCURRENT_PREVIEWS,
            ttl: DEFAULT_PREVIEW_TTL,
            sweep_interval: DEFAULT_PREVIEW_SWEEP_INTERVAL,
        }
    }
}

/// Actionable failure returned when a visual cannot be published.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublishError {
    InvalidInput(String),
    PreviewNotFound(PreviewId),
    TooLarge { bytes: usize, limit: usize },
    StorageUnavailable,
    StorageFailed(String),
}

impl fmt::Display for PublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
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

/// Server-owned service coordinating validation, concurrency limits, execution
/// timeouts, bounded diagnostics, and session-scoped unpublished preview storage.
#[derive(Clone)]
pub struct VisualPreviewService {
    runner: Arc<dyn VisualPreviewRunner>,
    semaphore: Arc<Semaphore>,
    store: store::PreviewStore,
    storage: Option<StorageRepository>,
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
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            store: store::PreviewStore::new(clock.clone(), config.ttl),
            storage: None,
            clock,
            config: VisualPreviewConfig {
                max_concurrent,
                ..config
            },
        }
    }

    /// Attaches durable Session storage so `publish_visual` can commit
    /// immutable visuals atomically before returning their `shaman-visual`
    /// references.
    pub(crate) fn with_storage(mut self, storage: StorageRepository) -> Self {
        self.storage = Some(storage);
        self
    }

    pub fn config(&self) -> VisualPreviewConfig {
        self.config
    }

    /// Validates, renders, bounds diagnostics for, and stores a private
    /// unpublished preview scoped to `session_id`.
    pub async fn preview_inline(
        &self,
        session_id: SessionId,
        turn_id: Option<TurnId>,
        html: String,
        viewport_width: Option<u32>,
    ) -> Result<PreviewSuccess, PreviewError> {
        self.preview_inline_checked(session_id, turn_id, html, viewport_width, || true)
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
        let viewport_width = viewport_width.unwrap_or(DEFAULT_VIEWPORT_WIDTH_PX);
        validation::validate_inline_request(&html, viewport_width)?;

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
            html: html.clone(),
            viewport_width,
        };
        let rendered = tokio::time::timeout(remaining, self.runner.render(&request, remaining))
            .await
            .map_err(|_| PreviewError::TimedOut(self.config.timeout))??;

        if !is_valid_png(&rendered.png) {
            return Err(PreviewError::InvalidScreenshot(
                "captured bytes did not have a PNG header".to_owned(),
            ));
        }

        let captured_height = rendered.captured_height.clamp(1, MAX_CAPTURE_HEIGHT_PX);
        let content_height = rendered.content_height;
        let truncated = content_height > MAX_CAPTURE_HEIGHT_PX || content_height > captured_height;
        let content_width = rendered.content_width;
        let horizontal_overflow = content_width > viewport_width;

        let (console, console_truncated) =
            bound_console(rendered.console, rendered.console_truncated);
        let (exceptions, exceptions_truncated) =
            bound_exceptions(rendered.exceptions, rendered.exceptions_truncated);
        let (blocked_resources, blocked_resources_truncated) = bound_resources(
            rendered.blocked_resources,
            rendered.blocked_resources_truncated,
        );
        let (missing_resources, missing_resources_truncated) = bound_resources(
            rendered.missing_resources,
            rendered.missing_resources_truncated,
        );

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

        let preview_id = PreviewId::fresh();
        let stored = StoredPreview {
            id: preview_id.clone(),
            session_id,
            turn_id,
            html: Arc::from(html),
            png: Arc::from(rendered.png.as_slice()),
            assets: Vec::new(),
            viewport_width,
            content_width,
            content_height,
            captured_height,
            truncated,
            horizontal_overflow,
            created_at: self.clock.now(),
        };
        if still_live() {
            let _ = self.store.insert_if_generation(stored, start_generation);
        }

        let diagnostics = PreviewVisualDiagnostics {
            preview_id,
            viewport_width,
            content_width,
            content_height,
            captured_height,
            truncated,
            horizontal_overflow,
            console,
            console_truncated,
            exceptions,
            exceptions_truncated,
            blocked_resources,
            blocked_resources_truncated,
            missing_resources,
            missing_resources_truncated,
            warnings,
        };

        Ok(PreviewSuccess {
            diagnostics,
            png: rendered.png,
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
        let assets_bytes: usize = preview
            .assets
            .iter()
            .fold(0usize, |acc, asset| acc.saturating_add(asset.bytes.len()));
        let total_bytes = document_bytes
            .saturating_add(still_bytes)
            .saturating_add(assets_bytes);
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

/// Formats a compact byte length for Tool Call inputs (never echoes raw HTML).
pub(crate) fn format_compact_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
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
        output: PreviewRenderOutput,
    }

    #[async_trait]
    impl VisualPreviewRunner for StubRunner {
        async fn render(
            &self,
            request: &PreviewRequest,
            _timeout: Duration,
        ) -> Result<PreviewRenderOutput, PreviewError> {
            let mut out = self.output.clone();
            out.viewport_width = request.viewport_width;
            Ok(out)
        }
    }

    #[tokio::test]
    async fn bounds_diagnostics_flags_truncation_and_overflow_and_stores_session_scoped_preview() {
        let (clock, _hand) = ServerClock::manual();
        let runner = Arc::new(StubRunner {
            output: PreviewRenderOutput {
                png: minimal_png(),
                viewport_width: 760,
                content_width: 980,
                content_height: 5_200,
                captured_height: 4_000,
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
        assert!(is_valid_png(&result.png));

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
            active: Arc<AtomicUsize>,
            peak: Arc<AtomicUsize>,
            entered: Arc<Barrier>,
            release: Arc<Notify>,
        }

        #[async_trait]
        impl VisualPreviewRunner for HoldingRunner {
            async fn render(
                &self,
                request: &PreviewRequest,
                _timeout: Duration,
            ) -> Result<PreviewRenderOutput, PreviewError> {
                let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(current, Ordering::SeqCst);
                self.entered.wait().await;
                self.release.notified().await;
                self.active.fetch_sub(1, Ordering::SeqCst);
                Ok(PreviewRenderOutput {
                    png: minimal_png(),
                    viewport_width: request.viewport_width,
                    content_width: request.viewport_width,
                    content_height: 200,
                    captured_height: 200,
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                })
            }
        }

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Barrier::new(3));
        let release = Arc::new(Notify::new());

        let runner = Arc::new(HoldingRunner {
            active: active.clone(),
            peak: peak.clone(),
            entered: entered.clone(),
            release: release.clone(),
        });
        let (clock, _hand) = ServerClock::manual();
        let service = VisualPreviewService::new(
            runner,
            clock,
            VisualPreviewConfig {
                timeout: Duration::from_millis(80),
                max_concurrent: 2,
                ttl: Duration::from_secs(60),
                sweep_interval: Duration::from_secs(60),
            },
        );

        let s1 = service.clone();
        let s2 = service.clone();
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

        // A third concurrent call must wait and fail cleanly when slots stay busy past timeout.
        let err = service
            .preview_inline(SessionId::new(), None, "<p>3</p>".to_owned(), None)
            .await
            .expect_err("third concurrent call times out waiting for a slot");
        assert!(matches!(err, PreviewError::ConcurrencyBusy(_)), "{err:?}");
        assert_eq!(
            peak.load(Ordering::SeqCst),
            2,
            "never exceeds concurrency 2"
        );

        release.notify_waiters();
        let _ = (t1.await, t2.await);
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
                Ok(PreviewRenderOutput {
                    png: minimal_png(),
                    viewport_width: request.viewport_width,
                    content_width: request.viewport_width,
                    content_height: 300,
                    captured_height: 300,
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                })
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
            output: PreviewRenderOutput {
                png: minimal_png(),
                viewport_width: 760,
                content_width: 760,
                content_height: 360,
                captured_height: 360,
                console: vec![],
                console_truncated: false,
                exceptions: vec![],
                exceptions_truncated: false,
                blocked_resources: vec![],
                blocked_resources_truncated: false,
                missing_resources: vec![],
                missing_resources_truncated: false,
            },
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
}
