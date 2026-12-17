//! Authorised on-demand fetch routes for published session visuals (`#1223`,
//! `#1225`).
//!
//! Every route checks authentication, live Session membership, and strict
//! `(session_id, visual_id)` ownership in durable storage. Content hashes or
//! visual IDs alone never grant access across Sessions.

use axum::{
    Json,
    extract::{Path as AxumPath, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE},
    },
    response::{IntoResponse, Response},
};

use super::{AppState, is_authenticated, session_error_response};
use crate::{
    protocol::{
        MAX_EXPORTED_VISUAL_HTML_BYTES, MAX_PUBLISHED_VISUAL_BYTES, SessionErrorCode, SessionId,
        VisualId,
    },
    visual_preview::{
        StandaloneExportBuildError, StandaloneExportError, build_standalone_export_from_storage,
    },
};

const IMMUTABLE_PRIVATE_CACHE: HeaderValue = HeaderValue::from_static("private, immutable");
const NOSNIFF_HEADER: axum::http::HeaderName =
    axum::http::HeaderName::from_static("x-content-type-options");
const NOSNIFF_VALUE: HeaderValue = HeaderValue::from_static("nosniff");
const CSP_HEADER: axum::http::HeaderName =
    axum::http::HeaderName::from_static("content-security-policy");
const DOCUMENT_SANDBOX_CSP: HeaderValue = HeaderValue::from_static("sandbox; default-src 'none'");

/// `GET /v1/sessions/{session_id}/visuals/{visual_id}`: returns lightweight
/// metadata for one published visual owned by `session_id`.
pub(super) async fn fetch_visual_summary(
    State(state): State<AppState>,
    AxumPath((session_id, raw_visual_id)): AxumPath<(SessionId, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.sessions.has_session(session_id) {
        return session_not_found();
    }
    let Some(visual_id) = VisualId::parse(&raw_visual_id) else {
        return visual_not_found(&raw_visual_id);
    };
    match state
        .storage
        .published_visual_summary(session_id, visual_id.clone())
        .await
    {
        Ok(Some(summary)) => {
            ([(CACHE_CONTROL, IMMUTABLE_PRIVATE_CACHE)], Json(summary)).into_response()
        }
        Ok(None) => visual_not_found(visual_id.as_str()),
        Err(error) => {
            tracing::warn!(%session_id, %visual_id, "published visual summary could not be read: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `GET /v1/sessions/{session_id}/visuals/{visual_id}/still`: returns the
/// captured still preview bytes for one published visual owned by `session_id`.
pub(super) async fn fetch_visual_still(
    State(state): State<AppState>,
    AxumPath((session_id, raw_visual_id)): AxumPath<(SessionId, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.sessions.has_session(session_id) {
        return session_not_found();
    }
    let Some(visual_id) = VisualId::parse(&raw_visual_id) else {
        return visual_not_found(&raw_visual_id);
    };
    match state
        .storage
        .published_visual_still(session_id, visual_id.clone())
        .await
    {
        Ok(Some((mime_type, bytes))) => {
            if bytes.len() > MAX_PUBLISHED_VISUAL_BYTES {
                return visual_too_large("still preview");
            }
            let Ok(content_type) = HeaderValue::from_str(&mime_type) else {
                tracing::warn!(%session_id, %visual_id, "published visual still has unusable mime type");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            (
                [
                    (CONTENT_TYPE, content_type),
                    (CACHE_CONTROL, IMMUTABLE_PRIVATE_CACHE),
                    (NOSNIFF_HEADER, NOSNIFF_VALUE),
                ],
                bytes,
            )
                .into_response()
        }
        Ok(None) => visual_not_found(visual_id.as_str()),
        Err(error) => {
            tracing::warn!(%session_id, %visual_id, "published visual still could not be read: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `GET /v1/sessions/{session_id}/visuals/{visual_id}/document`: returns the
/// exact authored HTML bytes for one published visual owned by `session_id`.
pub(super) async fn fetch_visual_document(
    State(state): State<AppState>,
    AxumPath((session_id, raw_visual_id)): AxumPath<(SessionId, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.sessions.has_session(session_id) {
        return session_not_found();
    }
    let Some(visual_id) = VisualId::parse(&raw_visual_id) else {
        return visual_not_found(&raw_visual_id);
    };
    match state
        .storage
        .published_visual_document(session_id, visual_id.clone())
        .await
    {
        Ok(Some(html)) => {
            if html.len() > MAX_PUBLISHED_VISUAL_BYTES {
                return visual_too_large("document");
            }
            (
                [
                    (
                        CONTENT_TYPE,
                        HeaderValue::from_static("text/html; charset=utf-8"),
                    ),
                    (CACHE_CONTROL, IMMUTABLE_PRIVATE_CACHE),
                    (NOSNIFF_HEADER, NOSNIFF_VALUE),
                    (CSP_HEADER, DOCUMENT_SANDBOX_CSP),
                ],
                html,
            )
                .into_response()
        }
        Ok(None) => visual_not_found(visual_id.as_str()),
        Err(error) => {
            tracing::warn!(%session_id, %visual_id, "published visual document could not be read: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `GET /v1/sessions/{session_id}/visuals/{visual_id}/assets/{content_hash}`:
/// returns one captured asset bound to `(session_id, visual_id)`.
pub(super) async fn fetch_visual_asset(
    State(state): State<AppState>,
    AxumPath((session_id, raw_visual_id, content_hash)): AxumPath<(SessionId, String, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.sessions.has_session(session_id) {
        return session_not_found();
    }
    let Some(visual_id) = VisualId::parse(&raw_visual_id) else {
        return visual_not_found(&raw_visual_id);
    };
    match state
        .storage
        .published_visual_asset(session_id, visual_id.clone(), content_hash)
        .await
    {
        Ok(Some((mime_type, bytes))) => {
            if bytes.len() > MAX_PUBLISHED_VISUAL_BYTES {
                return visual_too_large("asset");
            }
            let Ok(content_type) = HeaderValue::from_str(&mime_type) else {
                tracing::warn!(%session_id, %visual_id, "published visual asset has unusable mime type");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            (
                [
                    (CONTENT_TYPE, content_type),
                    (CACHE_CONTROL, IMMUTABLE_PRIVATE_CACHE),
                    (NOSNIFF_HEADER, NOSNIFF_VALUE),
                ],
                bytes,
            )
                .into_response()
        }
        Ok(None) => visual_not_found(visual_id.as_str()),
        Err(error) => {
            tracing::warn!(%session_id, %visual_id, "published visual asset could not be read: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `GET /v1/sessions/{session_id}/visuals/{visual_id}/export`: returns a single
/// self-contained offline HTML file for one published visual owned by
/// `session_id` (`#1238`, `#1211`).
pub(super) async fn fetch_visual_export(
    State(state): State<AppState>,
    AxumPath((session_id, raw_visual_id)): AxumPath<(SessionId, String)>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !state.sessions.has_session(session_id) {
        return session_not_found();
    }
    let Some(visual_id) = VisualId::parse(&raw_visual_id) else {
        return visual_not_found(&raw_visual_id);
    };
    match build_standalone_export_from_storage(&state.storage, session_id, visual_id.clone()).await
    {
        Ok(Some(built)) => {
            if built.html.len() > MAX_EXPORTED_VISUAL_HTML_BYTES {
                return visual_export_too_large();
            }
            let disposition = format!("attachment; filename=\"{}\"", built.suggested_filename);
            let Ok(disposition_value) = HeaderValue::from_str(&disposition) else {
                tracing::warn!(%session_id, %visual_id, "visual export filename produced unusable Content-Disposition");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            (
                [
                    (
                        CONTENT_TYPE,
                        HeaderValue::from_static("text/html; charset=utf-8"),
                    ),
                    (CONTENT_DISPOSITION, disposition_value),
                    (CACHE_CONTROL, IMMUTABLE_PRIVATE_CACHE),
                    (NOSNIFF_HEADER, NOSNIFF_VALUE),
                    (CSP_HEADER, DOCUMENT_SANDBOX_CSP),
                ],
                built.html.into_bytes(),
            )
                .into_response()
        }
        Ok(None) => visual_not_found(visual_id.as_str()),
        Err(StandaloneExportBuildError::Export(StandaloneExportError::TooLarge { .. })) => {
            visual_export_too_large()
        }
        Err(error) => {
            tracing::warn!(%session_id, %visual_id, "published visual export could not be built: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn session_not_found() -> Response {
    session_error_response(
        StatusCode::NOT_FOUND,
        SessionErrorCode::SessionNotFound,
        "Session does not exist on this server instance",
    )
}

fn visual_not_found(visual_id: &str) -> Response {
    session_error_response(
        StatusCode::NOT_FOUND,
        SessionErrorCode::VisualNotFound,
        format!("Visual {visual_id} is not stored in this session"),
    )
}

fn visual_too_large(part: &str) -> Response {
    session_error_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        SessionErrorCode::VisualTooLarge,
        format!(
            "This visual {part} exceeds the {} MiB visual size limit",
            MAX_PUBLISHED_VISUAL_BYTES / (1024 * 1024)
        ),
    )
}

fn visual_export_too_large() -> Response {
    session_error_response(
        StatusCode::PAYLOAD_TOO_LARGE,
        SessionErrorCode::VisualTooLarge,
        format!(
            "This standalone HTML visual export exceeds the {} MiB export size limit",
            MAX_EXPORTED_VISUAL_HTML_BYTES / (1024 * 1024)
        ),
    )
}
