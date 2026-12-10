//! The routes a Server answers of its Forge Hosts (ADR-0109).
//!
//! `GET /v1/forge/status`, how each host stands redacted, and
//! `GET /v1/forge/media`, an image a host serves fetched with this Server's
//! own credentials, are its Session API, which a Peer may ask over a Pairing
//! as its own Client does. Everything beneath `/v1/forge/hosts` — each host's
//! configuration, its saved token, and how it is authenticated — is this
//! Server's administration, refused to Peers.

use axum::{
    Json,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use zeroize::Zeroizing;

use super::{
    AppState, decode_session_command, error_response, is_authenticated, session_error_response,
    settings_mutation_response,
};
use crate::{
    forge::{ForgeError, ForgeHost, MediaFailure},
    protocol::{
        FORGE_HOSTS_PATH, FORGE_MEDIA_PATH, FORGE_STATUS_PATH, ForgeErrorKind, ForgeHostConfig,
        ForgeMediaQuery, ForgeTokenCheck, ForgeTokenRequest, SessionError, SessionErrorCode,
        SettingMutation,
    },
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get(FORGE_STATUS_PATH, forge_status)
        .get(FORGE_MEDIA_PATH, forge_media)
        .get(FORGE_HOSTS_PATH, list_hosts)
        .put("/v1/forge/hosts/{host}", put_host)
        .delete("/v1/forge/hosts/{host}", remove_host)
        .post("/v1/forge/hosts/{host}/recheck", recheck_host)
        .post("/v1/forge/hosts/{host}/token/check", check_token)
        .put("/v1/forge/hosts/{host}/token", save_token)
        .delete("/v1/forge/hosts/{host}/token", remove_token)
}

/// How every Forge Host stands, redacted to what a Peer may know.
async fn forge_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.forge.status().await).into_response()
}

/// An image a Forge Host serves, passed on only where it is one of the four
/// formats Shaman shows, marked private and never to be sniffed as anything
/// else.
async fn forge_media(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ForgeMediaQuery>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.forge.media(&query).await {
        Ok(image) => {
            let cache_control = if image.immutable {
                "private, max-age=86400, immutable"
            } else {
                "private, max-age=300"
            };
            let mut response = Response::new(Body::from(image.body.clone()));
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(image.content_type),
            );
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(image.body.len()));
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            );
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            );
            response
        }
        Err(failure) => media_failure_response(&state, &failure),
    }
}

fn media_failure_response(state: &AppState, failure: &MediaFailure) -> Response {
    let status = match failure {
        MediaFailure::Forge(error) => return forge_error_response(state, error),
        MediaFailure::Refused(_) => StatusCode::BAD_REQUEST,
        MediaFailure::NotAnImage => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        MediaFailure::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
    };
    let mut response = session_error_response(
        status,
        SessionErrorCode::ForgeMediaRefused,
        failure.message(),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

/// `error` as every Forge route answers it: its kind beside its words, and
/// for a rate limit when to ask again.
pub(super) fn forge_error_response(state: &AppState, error: &ForgeError) -> Response {
    let status = match error.kind {
        ForgeErrorKind::NotConfigured | ForgeErrorKind::HostDisabled => StatusCode::CONFLICT,
        ForgeErrorKind::Forbidden => StatusCode::FORBIDDEN,
        ForgeErrorKind::NotFound => StatusCode::NOT_FOUND,
        ForgeErrorKind::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        ForgeErrorKind::UnsupportedHostFeature => StatusCode::NOT_IMPLEMENTED,
        ForgeErrorKind::Unauthenticated
        | ForgeErrorKind::UpstreamUnavailable
        | ForgeErrorKind::Unknown => StatusCode::BAD_GATEWAY,
    };
    let mut response = error_response(
        status,
        SessionError {
            issue: None,
            git_action: None,
            code: SessionErrorCode::ForgeUnavailable,
            message: error.message.clone(),
            unreachable: None,
            identity_problem: None,
            forge: Some(Box::new(error.kind)),
        },
    );
    if let ForgeErrorKind::RateLimited {
        retry_at: Some(retry_at),
        ..
    } = error.kind
    {
        let now = state.timings.clock.now();
        let seconds = retry_at.0.saturating_sub(now.0).div_ceil(1000);
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// The host a route's path names, or the answer refusing it.
#[allow(clippy::result_large_err)]
fn named_host(host: &str) -> Result<ForgeHost, Response> {
    ForgeHost::parse(host).ok_or_else(|| {
        session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            format!("{host:?} is not a bare host name"),
        )
    })
}

/// How every Forge Host stands, as this Server's own Client administers
/// them, and how `gh` stands.
async fn list_hosts(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.forge.administration().await).into_response()
}

/// Adds a Forge Host to this Server's Settings, or changes what they say of
/// one.
async fn put_host(
    State(state): State<AppState>,
    Path(host): Path<String>,
    request: Request,
) -> Response {
    let config =
        match decode_session_command::<ForgeHostConfig>(&state, request, "Forge host update").await
        {
            Ok(config) => config,
            Err(response) => return response,
        };
    let host = match named_host(&host) {
        Ok(host) => host,
        Err(response) => return response,
    };
    let config = match config.normalized() {
        Ok(config) => config,
        Err(why) => {
            return session_error_response(
                StatusCode::BAD_REQUEST,
                SessionErrorCode::InvalidCommand,
                why,
            );
        }
    };
    let named = host.as_str().to_owned();
    let changed = state
        .operations
        .change_settings_as(move |snapshot| {
            let mut hosts = snapshot.settings.forge.hosts.clone();
            hosts.insert(named, config);
            Ok(vec![SettingMutation::ForgeHosts { value: Some(hosts) }])
        })
        .await;
    if let Err(error) = changed {
        return settings_mutation_response(&error);
    }
    Json(state.forge.diagnostics(&host).await).into_response()
}

/// Takes a Forge Host out of this Server's Settings, and forgets the token
/// saved for it.
async fn remove_host(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(host): Path<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let host = match named_host(&host) {
        Ok(host) => host,
        Err(response) => return response,
    };
    let named = host.as_str().to_owned();
    let changed = state
        .operations
        .change_settings_as(move |snapshot| {
            let mut hosts = snapshot.settings.forge.hosts.clone();
            if hosts.remove(&named).is_none() {
                return Ok(Vec::new());
            }
            let value = (!hosts.is_empty()).then_some(hosts);
            Ok(vec![SettingMutation::ForgeHosts { value }])
        })
        .await;
    if let Err(error) = changed {
        return settings_mutation_response(&error);
    }
    match state.forge.remove_token(&host).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => forge_error_response(&state, &error),
    }
}

/// Reads how a Forge Host stands afresh.
async fn recheck_host(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(host): Path<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match named_host(&host) {
        Ok(host) => Json(state.forge.recheck(&host).await).into_response(),
        Err(response) => response,
    }
}

/// Whom a personal access token speaks for on a Forge Host, as the host
/// says live, saving nothing.
async fn check_token(
    State(state): State<AppState>,
    Path(host): Path<String>,
    request: Request,
) -> Response {
    let request =
        match decode_session_command::<ForgeTokenRequest>(&state, request, "Token check").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    let host = match named_host(&host) {
        Ok(host) => host,
        Err(response) => return response,
    };
    let token = Zeroizing::new(request.token.trim().to_owned());
    match state.forge.check_token(&host, token).await {
        Ok(login) => Json(ForgeTokenCheck { login }).into_response(),
        Err(error) => forge_error_response(&state, &error),
    }
}

/// Saves a personal access token for a Forge Host, once the host takes it.
async fn save_token(
    State(state): State<AppState>,
    Path(host): Path<String>,
    request: Request,
) -> Response {
    let request =
        match decode_session_command::<ForgeTokenRequest>(&state, request, "Token save").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    let host = match named_host(&host) {
        Ok(host) => host,
        Err(response) => return response,
    };
    let token = Zeroizing::new(request.token.trim().to_owned());
    match state.forge.save_token(&host, token).await {
        Ok(diagnostics) => Json(diagnostics).into_response(),
        Err(error) => forge_error_response(&state, &error),
    }
}

/// Forgets the personal access token saved for a Forge Host.
async fn remove_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(host): Path<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let host = match named_host(&host) {
        Ok(host) => host,
        Err(response) => return response,
    };
    match state.forge.remove_token(&host).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => forge_error_response(&state, &error),
    }
}
