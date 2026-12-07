//! Loopback-only `Administration` HTTP routes for Windows WSL2 discovery,
//! serialized bootstrap orchestration, ADR-0096 identity-consent confirmation,
//! explicit start, pair-back, delegated updates, and non-destructive removal
//! (Spec #1034 Sections 5, 6, 8).
//!
//! These routes are strictly loopback server administration: refused to Peers,
//! never carried across a Pairing, and never offered to a Sidekick.

use axum::{
    Json,
    extract::{Path as AxumPath, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::{AppState, decode_session_command, error_response, is_authenticated};
use crate::{
    protocol::{
        SessionErrorCode,
        wsl::{
            WslIdentityConsentDecision, WslPairBackRequest, WslSetupRequest, WslStatusQuery,
            WslUpdateRequest,
        },
    },
    wsl::bootstrap::WslServiceError,
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/wsl", wsl_status)
        .post("/v1/wsl/setup", wsl_start_setup)
        .post("/v1/wsl/distros/{distro}/setup/cancel", wsl_cancel_setup)
        .post(
            "/v1/wsl/distros/{distro}/setup/consent",
            wsl_submit_identity_consent,
        )
        .post("/v1/wsl/distros/{distro}/start", wsl_start_distro)
        .post("/v1/wsl/distros/{distro}/pair-back", wsl_pair_back)
        .post("/v1/wsl/distros/{distro}/update", wsl_update_distro)
        .delete("/v1/wsl/distros/{distro}", wsl_remove_distro)
}

async fn wsl_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<WslStatusQuery>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.wsl_service.status(query.refresh).await).into_response()
}

async fn wsl_start_setup(State(state): State<AppState>, request: Request) -> Response {
    let request =
        match decode_session_command::<WslSetupRequest>(&state, request, "WSL setup request").await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.wsl_service.start_setup(request).await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

async fn wsl_cancel_setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(distro): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.wsl_service.cancel_setup(&distro).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

async fn wsl_submit_identity_consent(
    State(state): State<AppState>,
    AxumPath(distro): AxumPath<String>,
    request: Request,
) -> Response {
    let decision = match decode_session_command::<WslIdentityConsentDecision>(
        &state,
        request,
        "WSL identity consent decision",
    )
    .await
    {
        Ok(decision) => decision,
        Err(response) => return response,
    };
    match state
        .wsl_service
        .submit_identity_consent(&distro, decision)
        .await
    {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

async fn wsl_start_distro(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(distro): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.wsl_service.start_distro(&distro).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

async fn wsl_pair_back(
    State(state): State<AppState>,
    AxumPath(distro): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<WslPairBackRequest>(
        &state,
        request,
        "WSL pair-back request",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state.wsl_service.pair_back(&distro, request).await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

async fn wsl_update_distro(
    State(state): State<AppState>,
    AxumPath(distro): AxumPath<String>,
    request: Request,
) -> Response {
    let request =
        match decode_session_command::<WslUpdateRequest>(&state, request, "WSL update request")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.wsl_service.update_distro(&distro, request).await {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

async fn wsl_remove_distro(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(distro): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.wsl_service.remove_distro(&distro).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(error) => wsl_error_response(error),
    }
}

fn wsl_error_response(error: WslServiceError) -> Response {
    let status = match error.code {
        SessionErrorCode::InvalidCommand => StatusCode::BAD_REQUEST,
        SessionErrorCode::RemoteNotFound => StatusCode::NOT_FOUND,
        SessionErrorCode::IdentityKeyUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        SessionErrorCode::PairingAuthenticationFailed => StatusCode::UNAUTHORIZED,
        _ => StatusCode::CONFLICT,
    };
    error_response(status, error.into_session_error())
}
