//! The routes a Peer owning a remote brokered Subagent asks of the Serving
//! Server holding it (ADR-0095): spawning it, reading how it stands, sending
//! it more work, keeping its inherited Approval Posture current, and
//! following it. Each is held to the Pairing wire's schema already; what it
//! does is not built yet, so each refuses every ask as one this Server is too
//! old for.

use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::{AppState, is_authenticated, too_old_for_this};
use crate::protocol::SessionId;

/// What every route here answers until it is built: that this Server is too
/// old for it, naming it as the side to update (ADR-0078).
fn not_served(state: &AppState, headers: &HeaderMap) -> Response {
    if !is_authenticated(headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    too_old_for_this()
}

/// `POST /v1/brokered-subagents`.
pub(super) async fn spawn_brokered_subagent(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    not_served(&state, &headers)
}

/// `GET /v1/sessions/{session_id}/brokered-reading`.
pub(super) async fn read_brokered_subagent(
    State(state): State<AppState>,
    AxumPath(_session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    not_served(&state, &headers)
}

/// `POST /v1/sessions/{session_id}/delegations`.
pub(super) async fn send_brokered_delegation(
    State(state): State<AppState>,
    AxumPath(_session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    not_served(&state, &headers)
}

/// `PUT /v1/sessions/{session_id}/remote-parent-posture`.
pub(super) async fn update_remote_parent_posture(
    State(state): State<AppState>,
    AxumPath(_session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    not_served(&state, &headers)
}

/// `GET /v1/sessions/{session_id}/brokered-events`.
pub(super) async fn brokered_subagent_events(
    State(state): State<AppState>,
    AxumPath(_session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    not_served(&state, &headers)
}
