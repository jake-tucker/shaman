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
use shaman_protocol::{PublishedVisualSummary, SessionError, SessionErrorCode, VisualAssetBinding};

use crate::{behind::Behind, frame::GONE_REMOTE};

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
}
