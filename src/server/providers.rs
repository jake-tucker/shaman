//! The Provider routes: listing every Provider the Server hosts, browsing the
//! ACP Registry, installing, updating and uninstalling from it, and defining
//! ACP Providers by hand (ADR-0091). They are server administration, refused
//! to Peers, absent from the Pairing wire, and offered by no Broker Tool: a
//! Peer, an Agent or a Sidekick uses the Providers a Server hosts, and only its
//! own machine's Clients set them up. So a definition by hand is told here
//! whole, the values of its `env` included, for the user to edit.
//!
//! An install, an update and an uninstall each answer once done, however long
//! a download takes, and each runs on a task of the Server's own, so one whose
//! Client hangs up partway still finishes rather than being left half made.

use axum::{
    Json,
    body::Bytes,
    extract::{Path as AxumPath, Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::{
    AppState, is_authenticated, session_command_body, session_error_response,
    settings_mutation_response, settings_mutation_status, typed_session_command,
};
use crate::{
    protocol::{
        ManualAcpProvider, ProviderId, RegistryCatalogQuery, RegistryInstallRequest,
        RegistryUpdate, SessionErrorCode,
    },
    provider::{InstallRefusal, Updated},
    server::operations::{RegistryRefusal, SettingChanged},
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/providers", list_providers)
        .get("/v1/providers/registry", browse_registry)
        .post("/v1/providers/registry/{id}/install", install_from_registry)
        .post("/v1/providers/registry/{id}/update", update_from_registry)
        .delete("/v1/providers/registry/{id}", uninstall_from_registry)
        .put("/v1/providers/manual/{id}", define_manual_provider)
        .delete("/v1/providers/manual/{id}", remove_manual_provider)
}

/// Every Provider the Server hosts, those found on this machine and never
/// turned on included, having looked at the machine again first.
async fn list_providers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.operations.provider_inventory().await).into_response()
}

/// The ACP Registry's catalog as this machine may install from it, read afresh
/// where what was read last is too old or `?refresh=true` asks.
async fn browse_registry(
    State(state): State<AppState>,
    query: Result<Query<RegistryCatalogQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(Query(query)) = query else {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "A look at the ACP registry asks at most whether to read it afresh, as \
             refresh=true or refresh=false",
        );
    };
    match state.operations.acp_installs().catalog(query.refresh).await {
        Ok(catalog) => Json(catalog).into_response(),
        Err(unreachable) => {
            tracing::warn!("could not read the ACP Registry: {}", unreachable.detail);
            session_error_response(
                StatusCode::BAD_GATEWAY,
                SessionErrorCode::InvalidCommand,
                unreachable.to_string(),
            )
        }
    }
}

async fn install_from_registry(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> Response {
    let (provider, request) = match registry_command(&state, id, request, "install").await {
        Ok(command) => command,
        Err(response) => return response,
    };
    let operations = state.operations.clone();
    let installed = tokio::spawn(async move {
        operations
            .install_registry_provider(&provider, request)
            .await
    })
    .await;
    match installed {
        Ok(Ok(install)) => Json(install).into_response(),
        Ok(Err(refusal)) => registry_refusal_response(&refusal),
        Err(_) => unfinished("install"),
    }
}

async fn update_from_registry(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> Response {
    let (provider, request) = match registry_command(&state, id, request, "update").await {
        Ok(command) => command,
        Err(response) => return response,
    };
    let installs = state.operations.acp_installs().clone();
    let updated = tokio::spawn(async move { installs.update(&provider, request).await }).await;
    match updated {
        Ok(Ok(Updated::Changed(install))) => Json(RegistryUpdate {
            install,
            changed: true,
        })
        .into_response(),
        Ok(Ok(Updated::UpToDate(install))) => Json(RegistryUpdate {
            install,
            changed: false,
        })
        .into_response(),
        Ok(Err(refusal)) => install_refusal_response(&refusal),
        Err(_) => unfinished("update"),
    }
}

async fn uninstall_from_registry(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let provider = match acp_provider_id(id) {
        Ok(provider) => provider,
        Err(response) => return response,
    };
    let operations = state.operations.clone();
    let uninstalled =
        tokio::spawn(async move { operations.uninstall_registry_provider(&provider).await }).await;
    match uninstalled {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(refusal)) => registry_refusal_response(&refusal),
        Err(_) => unfinished("uninstall"),
    }
}

/// Defines an ACP Provider by hand, or edits the user's definition of it,
/// answering it as the Server now hosts it.
async fn define_manual_provider(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> Response {
    let command = "Manual ACP provider definition";
    let body = match session_command_body(&state, request, command).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let provider = match acp_provider_id(id) {
        Ok(provider) => provider,
        Err(response) => return response,
    };
    let definition = match typed_session_command::<ManualAcpProvider>(&body, command) {
        Ok(definition) => definition,
        Err(response) => return response,
    };
    match state
        .operations
        .define_manual_provider(&provider, definition)
        .await
    {
        Ok(SettingChanged { .. }) => {
            match state.operations.provider_inventory_now().entry(&provider) {
                Some(entry) => Json(entry).into_response(),
                // Its definition passed every check a document's is held to,
                // so only a command beneath a home this machine has none of
                // leaves it unhosted, which the Log tells.
                None => session_error_response(
                    StatusCode::CONFLICT,
                    SessionErrorCode::InvalidCommand,
                    "it was saved, but Shaman cannot start it on this machine; correct its \
                     command",
                ),
            }
        }
        Err(error) => settings_mutation_response(&error),
    }
}

/// Takes away the user's definition of an ACP Provider by hand, leaving
/// whatever the ACP Registry or this machine offers under its ID to run in
/// its place.
async fn remove_manual_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let provider = match acp_provider_id(id) {
        Ok(provider) => provider,
        Err(response) => return response,
    };
    match state.operations.remove_manual_provider(&provider).await {
        Some(Ok(SettingChanged { .. })) => StatusCode::NO_CONTENT.into_response(),
        Some(Err(error)) => settings_mutation_response(&error),
        None => session_error_response(
            StatusCode::NOT_FOUND,
            SessionErrorCode::InvalidCommand,
            format!("no provider {provider} is defined by hand"),
        ),
    }
}

/// The Provider an install or an update from the ACP Registry names, and the
/// channel it asks for, where it names one: a body is optional, and an empty
/// one asks for none.
#[allow(clippy::result_large_err)]
async fn registry_command(
    state: &AppState,
    id: String,
    request: Request,
    act: &str,
) -> Result<(ProviderId, RegistryInstallRequest), Response> {
    let command = format!("ACP registry {act}");
    let body = session_command_body(state, request, &command).await?;
    let provider = acp_provider_id(id)?;
    let request = if is_blank(&body) {
        RegistryInstallRequest::default()
    } else {
        typed_session_command(&body, &command)?
    };
    Ok((provider, request))
}

fn is_blank(body: &Bytes) -> bool {
    body.iter().all(u8::is_ascii_whitespace)
}

/// `id` as the ACP Provider it names, or the answer refusing it.
#[allow(clippy::result_large_err)]
fn acp_provider_id(id: String) -> Result<ProviderId, Response> {
    match ProviderId::acp_refusal(&id) {
        None => Ok(ProviderId::new(id)),
        Some(refusal) => Err(session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            format!("this names no ACP provider, because {refusal}"),
        )),
    }
}

fn registry_refusal_response(refusal: &RegistryRefusal) -> Response {
    match refusal {
        RegistryRefusal::Installs(refusal) => install_refusal_response(refusal),
        RegistryRefusal::Working { .. } => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::WorkingSession,
            refusal.to_string(),
        ),
        RegistryRefusal::Settings(error) => {
            let (status, code) = settings_mutation_status(error);
            session_error_response(status, code, refusal.to_string())
        }
    }
}

fn install_refusal_response(refusal: &InstallRefusal) -> Response {
    if let InstallRefusal::Registry(unreachable) = refusal {
        tracing::warn!("could not read the ACP Registry: {}", unreachable.detail);
    }
    session_error_response(
        install_refusal_status(refusal),
        SessionErrorCode::InvalidCommand,
        refusal.to_string(),
    )
}

/// What an install, update or uninstall refused for is answered as: a
/// conflict with what this machine has, installs or is doing, which the user
/// can settle and ask again; something the ACP Registry, or what it names,
/// gave that Shaman will not install; or Shaman's own files failing it.
fn install_refusal_status(refusal: &InstallRefusal) -> StatusCode {
    match refusal {
        InstallRefusal::NotOffered { .. } | InstallRefusal::NotInstalled { .. } => {
            StatusCode::NOT_FOUND
        }
        InstallRefusal::InProgress { .. }
        | InstallRefusal::AlreadyInstalled { .. }
        | InstallRefusal::ChannelUnavailable { .. }
        | InstallRefusal::StickyChannelDropped { .. }
        | InstallRefusal::PlatformUnsupported { .. }
        | InstallRefusal::ToolchainMissing { .. }
        | InstallRefusal::VersionInUse { .. } => StatusCode::CONFLICT,
        InstallRefusal::Registry(_)
        | InstallRefusal::InsecureDownload { .. }
        | InstallRefusal::Download { .. }
        | InstallRefusal::ChecksumMismatch
        | InstallRefusal::MalformedChecksum
        | InstallRefusal::MalformedPackage { .. }
        | InstallRefusal::MalformedVersion { .. } => StatusCode::BAD_GATEWAY,
        InstallRefusal::Unpack(crate::provider::UnpackFailure::Io(_))
        | InstallRefusal::InstallsUnreadable { .. }
        | InstallRefusal::Storage { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        InstallRefusal::Unpack(_) => StatusCode::BAD_GATEWAY,
    }
}

/// The answer to an install, update or uninstall whose task ended before it
/// did: the Server stopping, or a fault the Log tells.
fn unfinished(act: &str) -> Response {
    session_error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        SessionErrorCode::InvalidCommand,
        format!("the {act} did not finish; Shaman's log says why"),
    )
}

#[cfg(test)]
mod tests;
