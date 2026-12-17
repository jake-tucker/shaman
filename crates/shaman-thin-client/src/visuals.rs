//! On-demand reopening of published visuals over a Pairing (`#1225`, `#1211`).
//!
//! Fetches lightweight metadata, still previews, immutable HTML documents, and
//! bound captured assets strictly by `(session_id, visual_id)` (and
//! `content_hash` bound to that visual) from the Session's owning Server.
//! Never grants access by content hash alone and never touches the creator's
//! filesystem.

use std::fmt;

use shaman_client::{NotReached, PayloadTooLarge};
use shaman_client_model::remote_access::RemoteAccess;
use shaman_protocol::{
    PeerCapability, PublishVisualResult, PublishedVisualSummary, SessionError, SessionErrorCode,
    TOO_OLD_FOR_THIS, VisualAssetBinding, VisualId, VisualMeasurements,
};

use crate::{behind::Behind, frame::GONE_REMOTE};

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
    /// Optional note shown when the captured still was clipped vertically.
    pub truncated_note: Option<String>,
}

/// Reader-facing words for published visual previews and the full still viewer
/// on thin clients, owned by the core so Swift never authors transcript prose
/// or fallback wording.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct VisualWords {
    pub loading: String,
    pub retry: String,
    pub retry_hint: String,
    pub expand: String,
    pub expand_hint: String,
    pub back_to_message: String,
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
    let truncated_note = truncated.then(|| "Preview cropped to fit capture limit.".to_owned());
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
        truncated_note,
    }
}

/// Core-authored reader-facing words for visual previews and the full still
/// viewer.
#[uniffi::export]
pub fn visual_words() -> VisualWords {
    VisualWords {
        loading: "Loading preview".to_owned(),
        retry: "Try again".to_owned(),
        retry_hint: "Loads this visual preview again".to_owned(),
        expand: "Expand".to_owned(),
        expand_hint: "Opens this visual in a larger viewer with pan, zoom and its description"
            .to_owned(),
        back_to_message: "Back to message".to_owned(),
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
        app_too_old: Behind::App.refusal(),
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
                message: behind.refusal(),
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
}
