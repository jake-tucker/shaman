//! On-demand reopening of published visuals over a Pairing (`#1225`, `#1211`).
//!
//! Fetches lightweight metadata, still previews, immutable HTML documents, and
//! bound captured assets strictly by `(session_id, visual_id)` (and
//! `content_hash` bound to that visual) from the Session's owning Server.
//! Never grants access by content hash alone and never touches the creator's
//! filesystem.

use std::{collections::HashMap, fmt};

use serde::{Deserialize, Serialize};
use shaman_client::{NotReached, PayloadTooLarge};
use shaman_client_model::remote_access::RemoteAccess;
use shaman_protocol::{
    MAX_PUBLISHED_VISUAL_BYTES, PeerCapability, PublishVisualResult, PublishedVisualSummary,
    SessionError, SessionErrorCode, TOO_OLD_FOR_THIS, VisualAssetBinding, VisualId,
    VisualMeasurements, suggested_visual_export_filename,
};

use crate::{behind::Behind, frame::GONE_REMOTE};

/// How published HTML visuals are displayed on this device.
///
/// Persisted in `thin-client.json` inside the core's directory (never
/// `UserDefaults`) and defaulted to [`Self::Interactive`] so visible published
/// HTML visuals mount interactively in isolated native web views unless the
/// reader chooses on-demand activation or static stills.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "snake_case")]
pub enum VisualDisplay {
    /// Load visible published HTML visuals as live interactive pages
    /// automatically.
    #[default]
    Interactive,
    /// Show the still preview until the reader activates a visual.
    OnDemand,
    /// Keep the still preview and run no page scripts.
    Static,
}

/// One selectable choice for [`VisualDisplay`] with core-authored words.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualDisplayOption {
    pub mode: VisualDisplay,
    pub label: String,
    pub meaning: String,
}

/// Finished model for the device's visual display setting.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualDisplaySetting {
    pub heading: String,
    pub note: String,
    pub selected: VisualDisplay,
    pub options: Vec<VisualDisplayOption>,
}

impl VisualDisplaySetting {
    /// Builds the finished visual display setting model for `selected`.
    pub(crate) fn of(selected: VisualDisplay) -> Self {
        Self {
            heading: "Visual display".to_owned(),
            note: "Whether published HTML visuals in the transcript start interactively, wait \
                   for activation, or stay static stills."
                .to_owned(),
            selected,
            options: vec![
                VisualDisplayOption {
                    mode: VisualDisplay::Interactive,
                    label: "Interactive".to_owned(),
                    meaning: "Load visible published HTML visuals as live interactive pages \
                              automatically."
                        .to_owned(),
                },
                VisualDisplayOption {
                    mode: VisualDisplay::OnDemand,
                    label: "On demand".to_owned(),
                    meaning: "Show the still preview until you activate a visual.".to_owned(),
                },
                VisualDisplayOption {
                    mode: VisualDisplay::Static,
                    label: "Static".to_owned(),
                    meaning: "Keep the still preview and run no page scripts.".to_owned(),
                },
            ],
        }
    }
}

/// Builds a [`VisualDisplaySetting`] with core-authored labels and descriptions.
/// Exported so fakes present the exact same copy as the live core.
#[uniffi::export]
pub fn visual_display_setting(selected: VisualDisplay) -> VisualDisplaySetting {
    VisualDisplaySetting::of(selected)
}

/// One captured asset (local image/data/stylesheet or pinned offline library
/// file) bound to a published visual and validated for safe relative lookup.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualCapturedAsset {
    pub key: String,
    pub content_hash: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Complete, bounded, immutable document + captured asset bundle fetched over
/// an authorized Pairing for isolated interactive presentation.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualDocumentBundle {
    pub html: Vec<u8>,
    pub assets: Vec<VisualCapturedAsset>,
}

/// Finished model for one published visual standing inline in a conversation
/// or Turn work, with dimensions and core-authored accessible labels ready for
/// Swift to present while the still preview loads on demand.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualPreview {
    pub visual_id: String,
    pub title: String,
    pub description: String,
    /// Display width in points/pixels reported when captured, used to reserve
    /// preview aspect ratio before still bytes arrive.
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    /// Core-authored accessible label combining title and description.
    pub accessible_label: String,
    /// Core-authored accessible label for opening the full still viewer.
    pub expand_label: String,
    /// Accessible label identifying the inline actions menu by title.
    pub more_actions_label: String,
    /// Optional note shown when the captured still was clipped vertically.
    pub truncated_note: Option<String>,
    /// Safe cross-platform `.html` filename derived from `title` for sharing a
    /// standalone offline visual export.
    pub html_filename: String,
    /// Safe cross-platform `.png` filename derived from `title` for sharing a
    /// live interactive viewport snapshot.
    pub png_filename: String,
}

/// Reader-facing words for published visual previews, interactive isolated
/// views, and the full viewer on thin clients, owned by the core so Swift never
/// authors transcript prose or fallback wording.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualWords {
    pub loading: String,
    pub loading_interactive: String,
    pub retry: String,
    pub retry_hint: String,
    pub expand: String,
    pub expand_hint: String,
    pub expand_interactive_hint: String,
    pub back_to_message: String,
    pub return_to_conversation: String,
    pub load_interactive: String,
    pub load_interactive_hint: String,
    pub show_still: String,
    pub show_still_hint: String,
    pub show_interactive: String,
    pub show_interactive_hint: String,
    pub restart: String,
    pub restart_hint: String,
    pub interact_inline: String,
    pub interact_inline_hint: String,
    pub scroll_conversation: String,
    pub scroll_conversation_hint: String,
    pub interactive_unavailable: String,
    pub interactive_terminated: String,
    pub more_actions: String,
    pub share_html: String,
    pub share_html_hint: String,
    pub preparing_html: String,
    pub shared_html: String,
    pub share_html_failed: String,
    pub copy_image: String,
    pub copy_image_hint: String,
    pub share_png: String,
    pub share_png_hint: String,
    pub capturing_image: String,
    pub copied_image: String,
    pub shared_png: String,
    pub capture_image_failed: String,
    pub share_failed: String,
    pub zoom_in: String,
    pub zoom_out: String,
    pub fit: String,
    pub reset: String,
    pub pan_left: String,
    pub pan_right: String,
    pub pan_up: String,
    pub pan_down: String,
    pub viewer_hint: String,
    pub unreadable_image: String,
    pub description_heading: String,
}

/// Core-authored visual retrieval refusal and error strings, exported so
/// fakes present the exact same copy as the live core.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualErrorWords {
    pub not_found: String,
    pub unreachable: String,
    pub forbidden: String,
    pub server_too_old: String,
    pub app_too_old: String,
    pub too_large: String,
}

impl VisualPreview {
    pub(crate) fn to_published(&self) -> Option<PublishVisualResult> {
        let visual_id = VisualId::parse(&self.visual_id)?;
        let markdown_reference = visual_id.markdown_reference(&self.title);
        Some(PublishVisualResult {
            visual_id,
            title: self.title.clone(),
            description: self.description.clone(),
            markdown_reference,
            measurements: VisualMeasurements {
                viewport_width: self.viewport_width,
                content_width: self.content_width,
                content_height: self.content_height,
                captured_height: self.captured_height,
                truncated: self.truncated,
                horizontal_overflow: false,
            },
            document_bytes: 0,
            still_bytes: 0,
            assets: Vec::new(),
        })
    }

    pub(crate) fn from_published(
        visual: &PublishVisualResult,
        label_override: Option<&str>,
    ) -> Self {
        let title = visual.title.trim();
        let title = if !title.is_empty() {
            title.to_owned()
        } else if let Some(label) = label_override.map(str::trim).filter(|s| !s.is_empty()) {
            label.to_owned()
        } else {
            "Visual".to_owned()
        };
        prepare_visual_preview(
            visual.visual_id.as_str().to_owned(),
            title,
            visual.description.clone(),
            visual.measurements.viewport_width,
            visual.measurements.content_width,
            visual.measurements.content_height,
            visual.measurements.captured_height,
            visual.measurements.truncated,
        )
    }
}

/// Derives a safe cross-platform `.html` filename from a visual's title.
#[uniffi::export]
pub fn visual_export_filename(title: &str) -> String {
    suggested_visual_export_filename(title)
}

/// Derives a safe cross-platform `.png` filename from a visual's title.
#[uniffi::export]
pub fn visual_snapshot_filename(title: &str) -> String {
    let html_name = suggested_visual_export_filename(title);
    let stem = html_name.strip_suffix(".html").unwrap_or("visual");
    format!("{stem}.png")
}

/// Builds a [`VisualPreview`] with core-authored accessible labels and
/// truncation note. Exported so fake conversations produce the same labels as
/// real ones.
#[allow(clippy::too_many_arguments)]
#[uniffi::export]
pub fn prepare_visual_preview(
    visual_id: String,
    title: String,
    description: String,
    viewport_width: u32,
    content_width: u32,
    content_height: u32,
    captured_height: u32,
    truncated: bool,
) -> VisualPreview {
    let title = title.trim();
    let title = if title.is_empty() {
        "Visual".to_owned()
    } else {
        title.to_owned()
    };
    let description = description.trim().to_owned();
    let accessible_label = if description.is_empty() {
        title.clone()
    } else {
        format!("{title}. {description}")
    };
    let expand_label = format!("Expand, {title}");
    let more_actions_label = format!("{VISUAL_ACTIONS}, {title}");
    let truncated_note = truncated.then(|| "Preview cropped to fit capture limit.".to_owned());
    let html_filename = visual_export_filename(&title);
    let png_filename = visual_snapshot_filename(&title);
    VisualPreview {
        visual_id,
        title,
        description,
        viewport_width,
        content_width,
        content_height,
        captured_height,
        truncated,
        accessible_label,
        expand_label,
        more_actions_label,
        truncated_note,
        html_filename,
        png_filename,
    }
}

const VISUAL_ACTIONS: &str = "Visual actions";

/// Core-authored reader-facing words for visual previews, interactive views,
/// and the full viewer.
#[uniffi::export]
pub fn visual_words() -> VisualWords {
    VisualWords {
        loading: "Loading preview".to_owned(),
        loading_interactive: "Loading interactive visual".to_owned(),
        retry: "Try again".to_owned(),
        retry_hint: "Loads this visual preview again".to_owned(),
        expand: "Expand".to_owned(),
        expand_hint: "Opens this visual in a larger viewer with pan, zoom and its description"
            .to_owned(),
        expand_interactive_hint:
            "Opens this interactive visual in a larger view while keeping its current state"
                .to_owned(),
        back_to_message: "Back to message".to_owned(),
        return_to_conversation: "Return to conversation".to_owned(),
        load_interactive: "Load interactive".to_owned(),
        load_interactive_hint: "Loads this visual as a live interactive page in an isolated view"
            .to_owned(),
        show_still: "Show still".to_owned(),
        show_still_hint: "Switches back to the captured still preview".to_owned(),
        show_interactive: "Show interactive".to_owned(),
        show_interactive_hint: "Switches to the live interactive visual".to_owned(),
        restart: "Restart".to_owned(),
        restart_hint: "Reloads this interactive visual from its original published state"
            .to_owned(),
        interact_inline: "Interact".to_owned(),
        interact_inline_hint:
            "Lets you scroll inside this visual instead of scrolling the conversation".to_owned(),
        scroll_conversation: "Done interacting".to_owned(),
        scroll_conversation_hint: "Returns touch scrolling to the conversation".to_owned(),
        interactive_unavailable:
            "Interactive view could not be loaded safely. Showing the still preview instead."
                .to_owned(),
        interactive_terminated:
            "Interactive view stopped unexpectedly. Showing the still preview instead.".to_owned(),
        more_actions: VISUAL_ACTIONS.to_owned(),
        share_html: "Share standalone HTML".to_owned(),
        share_html_hint: "Fetches and shares a self-contained HTML file that opens offline"
            .to_owned(),
        preparing_html: "Preparing standalone HTML…".to_owned(),
        shared_html: "Shared standalone HTML".to_owned(),
        share_html_failed: "Could not prepare standalone HTML to share.".to_owned(),
        copy_image: "Copy image".to_owned(),
        copy_image_hint: "Copies a PNG snapshot of the current live view".to_owned(),
        share_png: "Share PNG".to_owned(),
        share_png_hint: "Shares a PNG snapshot of the current live view".to_owned(),
        capturing_image: "Capturing live view…".to_owned(),
        copied_image: "Copied image".to_owned(),
        shared_png: "Shared PNG".to_owned(),
        capture_image_failed: "Could not capture the live view. Share standalone HTML instead."
            .to_owned(),
        share_failed: "Could not share this visual.".to_owned(),
        zoom_in: "Zoom in".to_owned(),
        zoom_out: "Zoom out".to_owned(),
        fit: "Fit".to_owned(),
        reset: "Reset".to_owned(),
        pan_left: "Pan left".to_owned(),
        pan_right: "Pan right".to_owned(),
        pan_up: "Pan up".to_owned(),
        pan_down: "Pan down".to_owned(),
        viewer_hint: "Drag to pan, pinch to zoom, or use the controls below".to_owned(),
        unreadable_image: "Could not display this visual preview.".to_owned(),
        description_heading: "Description".to_owned(),
    }
}

/// Parses a `shaman-visual:` or `shaman-visual://` URI strictly using the
/// protocol [`VisualId::parse_uri`] rule, rejecting queries, fragments, extra
/// path segments, and unknown schemes.
#[uniffi::export]
pub fn parse_visual_uri(uri: &str) -> Option<String> {
    VisualId::parse_uri(uri).map(|id| id.as_str().to_owned())
}

/// Core-authored visual retrieval error words for fakes and tests, matching
/// the exact strings returned by [`classify_error`].
#[uniffi::export]
pub fn visual_error_words() -> VisualErrorWords {
    VisualErrorWords {
        not_found: MISSING_VISUAL.to_owned(),
        unreachable: UNREACHABLE_VISUAL.to_owned(),
        forbidden: PeerCapability::SessionsRead.refusal().to_owned(),
        server_too_old: TOO_OLD_FOR_THIS.to_owned(),
        app_too_old: Behind::App.refusal("The server"),
        too_large: shaman_client_model::visuals::VisualStillFailure::TooLarge
            .message()
            .to_owned(),
    }
}

/// Formats a zoom percentage for display in the visual viewer control bar.
#[uniffi::export]
pub fn visual_zoom_percent(zoom_percent: i32) -> String {
    format!("{zoom_percent}%")
}

/// Core-authored accessible viewport description for the expanded still viewer.
#[uniffi::export]
pub fn visual_viewport_description(
    zoom_percent: i32,
    offset_x: i32,
    offset_y: i32,
    description: &str,
) -> String {
    let pan = if offset_x == 0 && offset_y == 0 {
        format!("{zoom_percent}% zoom")
    } else {
        format!("{zoom_percent}% zoom, offset {offset_x}, {offset_y}")
    };
    let description = description.trim();
    if description.is_empty() {
        pan
    } else {
        format!("{pan}. {description}")
    }
}

/// Lightweight metadata for one published visual owned by an open Session.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualSummary {
    pub visual_id: String,
    pub title: String,
    pub description: String,
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    pub horizontal_overflow: bool,
    pub document_bytes: u64,
    pub still_bytes: u64,
    pub still_mime_type: String,
    pub still_width: u32,
    pub still_height: u32,
    pub assets: Vec<VisualAsset>,
}

/// One captured asset bound to a published visual by content hash.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualAsset {
    pub key: String,
    pub content_hash: String,
    pub mime_type: String,
    pub byte_length: u64,
}

/// Fetched bytes and media type of a published visual's still preview,
/// immutable HTML document, or bound asset.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualPayload {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Why a published visual's summary, still preview, document, or bound asset
/// could not be fetched from its owning Server.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum VisualFetchError {
    /// The visual, bound asset, or its Session does not exist on the owning
    /// Server (including cross-session lookups, which never grant access).
    NotFound { message: String },
    /// The Server does not let this phone read Sessions there.
    Forbidden { message: String },
    /// One side is too old to work with the other (or the Server is too old
    /// to serve published visuals). Names the side to update and never says
    /// "version" or "floor".
    Behind { message: String },
    /// The fetched visual payload exceeded the published visual size bound.
    TooLarge { message: String },
    /// The owning Server could not be reached or disconnected mid-read; retry
    /// once it answers.
    Unreachable { message: String },
    /// Any other refusal or unreadable response.
    Failed { message: String },
}

impl VisualFetchError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound { message }
            | Self::Forbidden { message }
            | Self::Behind { message }
            | Self::TooLarge { message }
            | Self::Unreachable { message }
            | Self::Failed { message } => message,
        }
    }
}

impl fmt::Display for VisualFetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for VisualFetchError {}

impl From<VisualAssetBinding> for VisualAsset {
    fn from(binding: VisualAssetBinding) -> Self {
        Self {
            key: binding.key,
            content_hash: binding.content_hash,
            mime_type: binding.mime_type,
            byte_length: binding.byte_length,
        }
    }
}

impl From<PublishedVisualSummary> for VisualSummary {
    fn from(summary: PublishedVisualSummary) -> Self {
        Self {
            visual_id: summary.visual_id.as_str().to_owned(),
            title: summary.title,
            description: summary.description,
            viewport_width: summary.measurements.viewport_width,
            content_width: summary.measurements.content_width,
            content_height: summary.measurements.content_height,
            captured_height: summary.measurements.captured_height,
            truncated: summary.measurements.truncated,
            horizontal_overflow: summary.measurements.horizontal_overflow,
            document_bytes: summary.document_bytes,
            still_bytes: summary.still_bytes,
            still_mime_type: summary.still_mime_type,
            still_width: summary.still_width,
            still_height: summary.still_height,
            assets: summary.assets.into_iter().map(VisualAsset::from).collect(),
        }
    }
}

const MISSING_VISUAL: &str = "This visual is no longer available on its server.";
const UNREACHABLE_VISUAL: &str = "Could not reach the server to load this visual.";
const UNSAFE_VISUAL_BUNDLE: &str = "This visual contains an unsafe asset reference.";
const INVALID_VISUAL_EXPORT: &str = "This visual export could not be read as HTML.";

/// Validates that a fetched standalone HTML export is non-empty UTF-8 before
/// handing it to the native share sheet.
pub(crate) fn validate_standalone_export(
    payload: VisualPayload,
) -> Result<VisualPayload, VisualFetchError> {
    if payload.bytes.is_empty() || std::str::from_utf8(&payload.bytes).is_err() {
        return Err(VisualFetchError::Failed {
            message: INVALID_VISUAL_EXPORT.to_owned(),
        });
    }
    Ok(payload)
}

/// Normalizes a relative asset key (for example `assets/abc.png` or
/// `/libs/katex/katex.min.css`) and rejects path traversal (`..`), dot
/// segments (`.`), backslashes, control characters, schemes, or empty segments.
pub(crate) fn normalize_asset_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.bytes().any(|b| b == 0 || b < 0x20)
    {
        return None;
    }
    let mut segments = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        segments.push(part);
    }
    Some(segments.join("/"))
}

pub(crate) fn too_large_bundle() -> VisualFetchError {
    VisualFetchError::TooLarge {
        message: shaman_client_model::visuals::VisualStillFailure::TooLarge
            .message()
            .to_owned(),
    }
}

pub(crate) fn unsafe_bundle() -> VisualFetchError {
    VisualFetchError::Failed {
        message: UNSAFE_VISUAL_BUNDLE.to_owned(),
    }
}

/// Validates and assembles a bounded [`VisualDocumentBundle`] from fetched
/// summary metadata, HTML document bytes, and an async asset fetcher,
/// deduplicating repeated content hashes and enforcing `max_bytes` across
/// the document plus unique captured assets.
pub(crate) async fn assemble_document_bundle<F, Fut>(
    summary: PublishedVisualSummary,
    html: Vec<u8>,
    max_bytes: usize,
    mut fetch_asset: F,
) -> Result<VisualDocumentBundle, VisualFetchError>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<(String, Vec<u8>), VisualFetchError>>,
{
    if html.len() > max_bytes {
        return Err(too_large_bundle());
    }
    let mut total_bytes = html.len();
    let mut fetched_by_hash: HashMap<String, (String, Vec<u8>)> = HashMap::new();
    let mut assets = Vec::with_capacity(summary.assets.len());

    for binding in summary.assets {
        let Some(clean_key) = normalize_asset_path(&binding.key) else {
            return Err(unsafe_bundle());
        };
        let content_hash = binding.content_hash.trim().to_owned();
        if content_hash.is_empty() {
            return Err(unsafe_bundle());
        }
        let (mime_type, bytes) = if let Some(existing) = fetched_by_hash.get(&content_hash) {
            existing.clone()
        } else {
            let expected_bytes = usize::try_from(binding.byte_length).unwrap_or(usize::MAX);
            if total_bytes.saturating_add(expected_bytes) > max_bytes {
                return Err(too_large_bundle());
            }
            let (content_type, raw) = fetch_asset(content_hash.clone()).await?;
            total_bytes = total_bytes.saturating_add(raw.len());
            if total_bytes > max_bytes {
                return Err(too_large_bundle());
            }
            let mime = if binding.mime_type.trim().is_empty() {
                content_type
            } else {
                binding.mime_type.clone()
            };
            fetched_by_hash.insert(content_hash.clone(), (mime.clone(), raw.clone()));
            (mime, raw)
        };
        assets.push(VisualCapturedAsset {
            key: clean_key,
            content_hash,
            mime_type,
            bytes,
        });
    }

    Ok(VisualDocumentBundle { html, assets })
}

pub(crate) const MAX_VISUAL_BUNDLE_BYTES: usize = MAX_PUBLISHED_VISUAL_BYTES;

pub(crate) fn missing_visual() -> VisualFetchError {
    VisualFetchError::NotFound {
        message: MISSING_VISUAL.to_owned(),
    }
}

pub(crate) fn classify_error(error: anyhow::Error, access: &RemoteAccess) -> VisualFetchError {
    if let Some(too_large) = error.downcast_ref::<PayloadTooLarge>() {
        return VisualFetchError::TooLarge {
            message: too_large.message.clone(),
        };
    }
    if error.downcast_ref::<NotReached>().is_some() {
        return VisualFetchError::Unreachable {
            message: UNREACHABLE_VISUAL.to_owned(),
        };
    }
    if let Some(refusal) = error.downcast_ref::<SessionError>() {
        if let Some(peer_refusal) = refusal.peer_refusal() {
            return VisualFetchError::Forbidden {
                message: access.refusal(&peer_refusal, None),
            };
        }
        if let Some(behind) = Behind::of_code(refusal.code) {
            return VisualFetchError::Behind {
                message: behind.refusal(access.leading()),
            };
        }
        return match refusal.code {
            SessionErrorCode::ServerTooOld => VisualFetchError::Behind {
                message: refusal.message.clone(),
            },
            SessionErrorCode::VisualNotFound | SessionErrorCode::SessionNotFound => {
                missing_visual()
            }
            SessionErrorCode::VisualTooLarge => VisualFetchError::TooLarge {
                message: refusal.message.clone(),
            },
            SessionErrorCode::PairingConnectionFailed
            | SessionErrorCode::PairingOutcomeUnknown
            | SessionErrorCode::ServerUnreachable => VisualFetchError::Unreachable {
                message: UNREACHABLE_VISUAL.to_owned(),
            },
            SessionErrorCode::RemoteNotFound => VisualFetchError::NotFound {
                message: GONE_REMOTE.to_owned(),
            },
            _ => VisualFetchError::Failed {
                message: refusal.message.clone(),
            },
        };
    }
    let detail = format!("{error:#}");
    if detail.contains("timed out") || detail.contains("read what ") {
        return VisualFetchError::Unreachable {
            message: UNREACHABLE_VISUAL.to_owned(),
        };
    }
    VisualFetchError::Failed { message: detail }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{PeerCapability, TOO_OLD_FOR_THIS};

    use super::*;

    fn plain(words: &str) -> bool {
        let lowered = words.to_lowercase();
        !lowered.contains("version") && !lowered.contains("floor")
    }

    #[test]
    fn error_classification_preserves_capability_compatibility_bounds_and_disconnects() {
        let access = RemoteAccess::new("desk", None);

        let too_large = classify_error(
            anyhow::Error::new(PayloadTooLarge {
                limit: shaman_protocol::MAX_PUBLISHED_VISUAL_BYTES,
                message: "the fetched visual document exceeds the published visual size limit"
                    .to_owned(),
            }),
            &access,
        );
        assert!(matches!(too_large, VisualFetchError::TooLarge { .. }));

        let forbidden = classify_error(
            anyhow::Error::new(SessionError::capability_required(
                PeerCapability::SessionsRead,
            )),
            &access,
        );
        assert!(matches!(forbidden, VisualFetchError::Forbidden { ref message } if plain(message)));

        let older_server = classify_error(
            anyhow::Error::new(SessionError::new(
                SessionErrorCode::ServerTooOld,
                TOO_OLD_FOR_THIS,
            )),
            &access,
        );
        assert!(matches!(
            older_server,
            VisualFetchError::Behind { ref message }
                if message.contains("update Shaman there") && plain(message)
        ));

        let app_behind = classify_error(
            anyhow::Error::new(SessionError::new(
                SessionErrorCode::PairingPeerBehind,
                "behind",
            )),
            &access,
        );
        assert!(matches!(
            app_behind,
            VisualFetchError::Behind { ref message }
                if message.contains("update the app") && plain(message)
        ));

        let missing = classify_error(
            anyhow::Error::new(SessionError::new(
                SessionErrorCode::VisualNotFound,
                "missing",
            )),
            &access,
        );
        assert!(matches!(missing, VisualFetchError::NotFound { .. }));

        let disconnected = classify_error(
            anyhow::Error::new(SessionError::new(
                SessionErrorCode::PairingConnectionFailed,
                "dropped",
            )),
            &access,
        );
        assert!(matches!(disconnected, VisualFetchError::Unreachable { .. }));
    }

    #[test]
    fn parse_visual_uri_matches_protocol_strictly_and_error_words_stay_plain() {
        assert_eq!(
            parse_visual_uri("shaman-visual:vis_abc-1"),
            Some("vis_abc-1".to_owned())
        );
        assert_eq!(
            parse_visual_uri("shaman-visual://vis_abc-1"),
            Some("vis_abc-1".to_owned())
        );
        assert_eq!(parse_visual_uri("shaman-visual:vis_abc-1?x=1"), None);
        assert_eq!(parse_visual_uri("shaman-visual:vis_abc-1#frag"), None);
        assert_eq!(parse_visual_uri("shaman-visual://vis_abc-1/extra"), None);
        assert_eq!(parse_visual_uri("https://example.com/vis_abc-1"), None);
        assert_eq!(parse_visual_uri("shaman-visual:"), None);

        let words = visual_error_words();
        for text in [
            &words.not_found,
            &words.unreachable,
            &words.forbidden,
            &words.server_too_old,
            &words.app_too_old,
            &words.too_large,
        ] {
            assert!(!text.is_empty());
            assert!(plain(text), "must stay plain without version/floor: {text}");
        }
        assert!(words.server_too_old.contains("update Shaman there"));
        assert!(words.app_too_old.contains("update the app"));
    }

    #[test]
    fn normalize_asset_path_accepts_safe_relative_keys_and_rejects_traversal_and_schemes() {
        assert_eq!(
            normalize_asset_path("assets/chart.png"),
            Some("assets/chart.png".to_owned())
        );
        assert_eq!(
            normalize_asset_path("/libs/katex/katex.min.css"),
            Some("libs/katex/katex.min.css".to_owned())
        );
        assert_eq!(normalize_asset_path(""), None);
        assert_eq!(normalize_asset_path("/"), None);
        assert_eq!(normalize_asset_path("../secret.txt"), None);
        assert_eq!(normalize_asset_path("assets/../secret.txt"), None);
        assert_eq!(normalize_asset_path("./assets/a.png"), None);
        assert_eq!(normalize_asset_path("assets//a.png"), None);
        assert_eq!(normalize_asset_path("assets\\a.png"), None);
        assert_eq!(normalize_asset_path("https://example.com/a.png"), None);
        assert_eq!(normalize_asset_path("assets/a\0.png"), None);
    }

    #[test]
    fn visual_display_setting_defaults_to_interactive_with_all_three_modes() {
        assert_eq!(VisualDisplay::default(), VisualDisplay::Interactive);
        let setting = visual_display_setting(VisualDisplay::OnDemand);
        assert_eq!(setting.heading, "Visual display");
        assert_eq!(setting.selected, VisualDisplay::OnDemand);
        assert_eq!(
            setting
                .options
                .iter()
                .map(|option| (option.mode, option.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (VisualDisplay::Interactive, "Interactive"),
                (VisualDisplay::OnDemand, "On demand"),
                (VisualDisplay::Static, "Static"),
            ]
        );
    }

    #[tokio::test]
    async fn assemble_document_bundle_deduplicates_hashes_enforces_bounds_and_rejects_unsafe_keys()
    {
        let make_summary = |assets: Vec<VisualAssetBinding>| PublishedVisualSummary {
            visual_id: VisualId::parse("vis_abc123").expect("valid visual id"),
            title: "Interactive".to_owned(),
            description: "Description".to_owned(),
            measurements: VisualMeasurements {
                viewport_width: 640,
                content_width: 640,
                content_height: 400,
                captured_height: 400,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 20,
            still_bytes: 10,
            still_mime_type: "image/png".to_owned(),
            still_width: 640,
            still_height: 400,
            assets,
            created_at: shaman_protocol::SessionTimestamp::now(),
        };

        // Deduplicates repeated hashes across two keys.
        let mut fetches = 0usize;
        let bundle = assemble_document_bundle(
            make_summary(vec![
                VisualAssetBinding {
                    key: "assets/a.png".to_owned(),
                    content_hash: "h1".to_owned(),
                    mime_type: "image/png".to_owned(),
                    byte_length: 4,
                },
                VisualAssetBinding {
                    key: "/assets/b.png".to_owned(),
                    content_hash: "h1".to_owned(),
                    mime_type: "image/png".to_owned(),
                    byte_length: 4,
                },
            ]),
            b"<main>ok</main>".to_vec(),
            64,
            |_| {
                fetches += 1;
                async { Ok(("image/png".to_owned(), vec![1, 2, 3, 4])) }
            },
        )
        .await
        .expect("bundle assembles");
        assert_eq!(fetches, 1, "shared hash fetched once");
        assert_eq!(bundle.assets.len(), 2);
        assert_eq!(bundle.assets[0].key, "assets/a.png");
        assert_eq!(bundle.assets[1].key, "assets/b.png");

        // Enforces total byte bound across document + assets.
        let too_large = assemble_document_bundle(
            make_summary(vec![VisualAssetBinding {
                key: "assets/big.bin".to_owned(),
                content_hash: "h2".to_owned(),
                mime_type: "application/octet-stream".to_owned(),
                byte_length: 100,
            }]),
            b"<main>ok</main>".to_vec(),
            32,
            |_| async { Ok(("application/octet-stream".to_owned(), vec![0; 100])) },
        )
        .await
        .expect_err("oversized bundle rejected");
        assert!(matches!(too_large, VisualFetchError::TooLarge { .. }));

        // Rejects unsafe traversal asset key before fetching.
        let mut called = false;
        let unsafe_err = assemble_document_bundle(
            make_summary(vec![VisualAssetBinding {
                key: "../etc/passwd".to_owned(),
                content_hash: "h3".to_owned(),
                mime_type: "text/plain".to_owned(),
                byte_length: 4,
            }]),
            b"<main>ok</main>".to_vec(),
            64,
            |_| {
                called = true;
                async { Ok(("text/plain".to_owned(), vec![1, 2, 3, 4])) }
            },
        )
        .await
        .expect_err("unsafe key rejected");
        assert!(!called, "unsafe asset key must fail before fetching");
        assert!(matches!(unsafe_err, VisualFetchError::Failed { .. }));
    }

    #[test]
    fn visual_export_and_snapshot_filenames_sanitize_titles_and_reserved_names() {
        assert_eq!(
            visual_export_filename("Gateway Latency & Errors / Q4"),
            "gateway-latency-errors-q4.html"
        );
        assert_eq!(
            visual_snapshot_filename("Gateway Latency & Errors / Q4"),
            "gateway-latency-errors-q4.png"
        );
        assert_eq!(
            visual_export_filename("../../../etc/passwd"),
            "etc-passwd.html"
        );
        assert_eq!(
            visual_snapshot_filename("../../../etc/passwd"),
            "etc-passwd.png"
        );
        for reserved in ["CON", "prn", "AUX", "nul", "COM1", "LPT9"] {
            assert_eq!(visual_export_filename(reserved), "visual.html");
            assert_eq!(visual_snapshot_filename(reserved), "visual.png");
        }
        assert_eq!(visual_export_filename("!!!"), "visual.html");
        assert_eq!(visual_snapshot_filename("!!!"), "visual.png");
        assert_eq!(visual_export_filename("\t\n "), "visual.html");
        assert_eq!(visual_snapshot_filename("\t\n "), "visual.png");

        let long_title = "a".repeat(120);
        let long_html = visual_export_filename(&long_title);
        let long_png = visual_snapshot_filename(&long_title);
        assert!(long_html.ends_with(".html") && long_html.len() <= 64 + 5);
        assert!(long_png.ends_with(".png") && long_png.len() <= 64 + 4);

        let preview = prepare_visual_preview(
            "vis_demo1".to_owned(),
            "Latency by Region".to_owned(),
            "P50 and P95".to_owned(),
            800,
            800,
            500,
            500,
            false,
        );
        assert_eq!(
            preview.more_actions_label,
            "Visual actions, Latency by Region"
        );
        assert_eq!(preview.html_filename, "latency-by-region.html");
        assert_eq!(preview.png_filename, "latency-by-region.png");
    }

    #[test]
    fn validate_standalone_export_rejects_empty_or_non_utf8_and_share_words_stay_plain() {
        assert!(
            validate_standalone_export(VisualPayload {
                mime_type: "text/html; charset=utf-8".to_owned(),
                bytes: b"<!doctype html><p>ok</p>".to_vec(),
            })
            .is_ok()
        );
        assert!(matches!(
            validate_standalone_export(VisualPayload {
                mime_type: "text/html; charset=utf-8".to_owned(),
                bytes: Vec::new(),
            }),
            Err(VisualFetchError::Failed { .. })
        ));
        assert!(matches!(
            validate_standalone_export(VisualPayload {
                mime_type: "text/html; charset=utf-8".to_owned(),
                bytes: vec![0xff, 0xfe, 0xfd],
            }),
            Err(VisualFetchError::Failed { .. })
        ));

        let words = visual_words();
        for text in [
            &words.more_actions,
            &words.share_html,
            &words.share_html_hint,
            &words.preparing_html,
            &words.shared_html,
            &words.share_html_failed,
            &words.copy_image,
            &words.copy_image_hint,
            &words.share_png,
            &words.share_png_hint,
            &words.capturing_image,
            &words.copied_image,
            &words.shared_png,
            &words.capture_image_failed,
            &words.share_failed,
        ] {
            assert!(!text.is_empty());
            assert!(plain(text), "must stay plain without version/floor: {text}");
        }
    }
}
