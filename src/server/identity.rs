//! The routes administering this Server's identity key (ADR-0096): how it
//! stands, the software a new one may be kept in on this machine, replacing
//! it, starting again without it, and dismissing for good the notice that
//! hardware could keep a software-backed one instead. They are server
//! administration, refused to Peers, and no Sidekick Tool offers them
//! (ADR-0043).

use axum::{
    Json,
    extract::{Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::{AppState, decode_session_command, error_response, is_authenticated};
use crate::{
    protocol::{
        IdentityFallbackRequest, IdentityNoticeDismissal, IdentityStatusQuery, SessionError,
        SessionErrorCode,
    },
    serving::IdentityKeyUnavailable,
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/server/identity", identity_status)
        .post("/v1/server/identity/fallback", allow_software)
        .delete("/v1/server/identity/fallback", require_hardware)
        .post("/v1/server/identity/rotate", rotate_identity)
        .post("/v1/server/identity/reset", reset_identity)
        .post(
            "/v1/server/identity/software-notice-dismiss",
            dismiss_software_notice,
        )
}

/// How the identity key stands, asking the hardware whether it could keep a
/// key only where the query says.
async fn identity_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<IdentityStatusQuery>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answered(state.identity.status(query.probe).await)
}

async fn allow_software(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<IdentityFallbackRequest>(
        &state,
        request,
        "Software fallback allowance",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    answered(state.identity.allow_software(request.tier).await)
}

async fn require_hardware(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answered(state.identity.require_hardware().await)
}

async fn rotate_identity(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answered(state.identity.rotate().await)
}

async fn reset_identity(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answered(state.identity.reset().await)
}

async fn dismiss_software_notice(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<IdentityNoticeDismissal>(
        &state,
        request,
        "Software notice dismissal",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .identity
        .dismiss_software_notice(request.fingerprint)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failed) => failure_response(&failed),
    }
}

/// `answer` as JSON, or why there is none.
fn answered<T: serde::Serialize>(answer: anyhow::Result<T>) -> Response {
    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(failed) => failure_response(&failed),
    }
}

/// Why the identity could not be read or changed as asked: where the key
/// could not be got or made, why in kind, as every use of it is told.
fn failure_response(failed: &anyhow::Error) -> Response {
    match failed
        .chain()
        .find_map(|cause| cause.downcast_ref::<IdentityKeyUnavailable>())
    {
        Some(unavailable) => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionError {
                code: SessionErrorCode::IdentityKeyUnavailable,
                message: unavailable.to_string(),
                unreachable: None,
                identity_problem: Some(Box::new(unavailable.problem())),
            },
        ),
        None => {
            tracing::warn!("this server's identity could not be changed as asked: {failed:#}");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                SessionError {
                    code: SessionErrorCode::IdentityUnchanged,
                    message: format!("{failed:#}"),
                    unreachable: None,
                    identity_problem: None,
                },
            )
        }
    }
}
