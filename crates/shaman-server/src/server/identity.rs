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

use super::{
    AppState, decode_session_command, error_response, is_authenticated, session_command_body,
    typed_session_command,
};
use crate::{
    identity_admin::{KeyStands, software_store_from_protocol, strategy_control_from_protocol},
    protocol::{
        IdentityEnsureRequest, IdentityFallbackRequest, IdentityNoticeDismissal,
        IdentityRotateRequest, IdentityStatusQuery, SessionError, SessionErrorCode,
    },
    serving::IdentityKeyUnavailable,
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/server/identity", identity_status)
        .post("/v1/server/identity/fallback", allow_software)
        .post("/v1/server/identity/revoke-software", revoke_software)
        .delete("/v1/server/identity/fallback", require_hardware)
        .post("/v1/server/identity/rotate", rotate_identity)
        .post("/v1/server/identity/ensure", ensure_identity)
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
    answered(&state, state.identity.status(query.probe).await)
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
    answered(
        &state,
        state
            .identity
            .allow_software(request.tier, request.resume_serving)
            .await,
    )
}

async fn revoke_software(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<IdentityFallbackRequest>(
        &state,
        request,
        "Software consent revocation",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    answered(&state, state.identity.revoke_software(request.tier).await)
}

async fn require_hardware(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answered(&state, state.identity.require_hardware().await)
}

async fn rotate_identity(State(state): State<AppState>, request: Request) -> Response {
    let body = match session_command_body(&state, request, "Identity rotation").await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let parsed: IdentityRotateRequest = if body.is_empty() {
        IdentityRotateRequest::default()
    } else {
        match typed_session_command(&body, "Identity rotation") {
            Ok(parsed) => parsed,
            Err(response) => return response,
        }
    };
    let strategy = parsed.strategy.map(strategy_control_from_protocol);
    let software_store = match parsed
        .software_store
        .map(software_store_from_protocol)
        .transpose()
    {
        Ok(store) => store,
        Err(failed) => return failure_response(&state, &failed),
    };
    let owner = state.clone();
    let result = tokio::spawn(async move {
        let result = owner
            .identity
            .rotate_reviewed(parsed.review, strategy, software_store)
            .await;
        if result.is_ok() && owner.serving.redeemer().list_remotes().is_empty() {
            let _ = owner.wsl.on_all_remotes_forgotten().await;
        }
        result
    })
    .await
    .unwrap_or_else(|error| Err(error.into()));
    answered(&state, result)
}

async fn ensure_identity(State(state): State<AppState>, request: Request) -> Response {
    let body = match session_command_body(&state, request, "Identity first-use creation").await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let parsed: IdentityEnsureRequest = if body.is_empty() {
        IdentityEnsureRequest::default()
    } else {
        match typed_session_command(&body, "Identity first-use creation") {
            Ok(parsed) => parsed,
            Err(response) => return response,
        }
    };
    let strategy = parsed.strategy.map(strategy_control_from_protocol);
    let software_store = match parsed
        .software_store
        .map(software_store_from_protocol)
        .transpose()
    {
        Ok(store) => store,
        Err(failed) => return failure_response(&state, &failed),
    };
    let result = state
        .identity
        .begin_ensure(strategy, software_store, parsed.expected_serving)
        .await
        .unwrap_or_else(|error| Err(error.into()));
    answered(&state, result)
}

async fn reset_identity(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let result = state.identity.reset().await;
    if state.serving.redeemer().list_remotes().is_empty() {
        let _ = state.wsl.on_all_remotes_forgotten().await;
    }
    answered(&state, result)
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
    match state.identity.dismiss_software_notice(request).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failed) => failure_response(&state, &failed),
    }
}

/// `answer` as JSON, or why there is none.
fn answered<T: serde::Serialize>(state: &AppState, answer: anyhow::Result<T>) -> Response {
    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(failed) => failure_response(state, &failed),
    }
}

/// Why the identity could not be read or changed as asked: how far it got,
/// where it ended every Pairing and could not then change the key; where
/// the key could not be got or made, why in kind, as every use of it is
/// told; and otherwise in the failure's own words.
fn failure_response(state: &AppState, failed: &anyhow::Error) -> Response {
    tracing::warn!("this server's identity could not be changed as asked: {failed:#}");
    let (status, code, identity_problem) = if failed.downcast_ref::<KeyStands>().is_some() {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            SessionErrorCode::IdentityPartlyChanged,
            None,
        )
    } else if let Some(unavailable) = IdentityKeyUnavailable::within(failed) {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            SessionError {
                identity_problem: Some(
                    state
                        .identity
                        .for_own_clients(Box::new(unavailable.problem())),
                ),
                ..SessionError::new(
                    SessionErrorCode::IdentityKeyUnavailable,
                    unavailable.to_string(),
                )
            },
        );
    } else {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            SessionErrorCode::IdentityAdministrationFailed,
            None,
        )
    };
    error_response(
        status,
        SessionError {
            identity_problem,
            ..SessionError::new(code, format!("{failed:#}"))
        },
    )
}
