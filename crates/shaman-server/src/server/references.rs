//! Explicit composer references (ADR-0127).
use super::{AppState, asked_by_own_client, decode_session_command, forge::forge_error_response};
use crate::{
    forge::{
        ForgeError, ForgeHost,
        references::{lookup, suggestions},
    },
    protocol::{ForgeErrorKind, ReferenceBinding, ReferenceSearchRequest, ReferenceSearchResults},
};
use axum::{
    Json,
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;

pub(super) async fn search(State(state): State<AppState>, request: Request) -> Response {
    let own = asked_by_own_client(&state, request.headers());
    let request =
        match decode_session_command::<ReferenceSearchRequest>(&state, request, "reference search")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    let trackers = if own {
        state.issues.for_own_client()
    } else {
        state.issues.clone()
    };
    let hosts = state
        .forge
        .enabled_hosts()
        .await
        .into_iter()
        .map(|host| host.as_str().to_owned())
        .collect();
    let Some((host, repository)) = trackers
        .primary_github_repository(&state.forge, &request.workspace_id)
        .await
    else {
        if request.token.is_empty() {
            return Json(ReferenceSearchResults {
                host: String::new(),
                repository: String::new(),
                hosts,
                entries: vec![],
            })
            .into_response();
        }
        return forge_error_response(
            &state,
            &ForgeError::new(
                ForgeErrorKind::NotConfigured,
                "No primary GitHub repository for this workspace.",
            ),
        );
    };
    match suggestions(&state.forge, &host, &repository, &request.token).await {
        Ok(entries) => Json(ReferenceSearchResults {
            host: host.as_str().to_owned(),
            repository,
            hosts,
            entries,
        })
        .into_response(),
        Err(error) => forge_error_response(&state, &error),
    }
}

/// Only the serving server's credentials determine which metadata survives.
/// Distinct deep links share the lookup but retain their original destinations.
pub(super) async fn resolve_references(state: &AppState, targets: &mut [ReferenceBinding]) {
    let mut groups = std::collections::HashMap::<_, Vec<usize>>::new();
    for (index, binding) in targets.iter_mut().enumerate() {
        let target = &mut binding.target;
        target.title = None;
        target.state = None;
        let (host, repository) = target.location();
        if let Some(host) = ForgeHost::parse(host)
            && let Some(number) = target.github_number()
        {
            groups
                .entry((host, repository.to_ascii_lowercase(), number))
                .or_default()
                .push(index);
        }
    }
    if groups.is_empty() {
        return;
    }
    let enabled = state.forge.enabled_hosts().await;
    let forge = &state.forge;
    groups.retain(|(host, _, _), _| enabled.contains(host));
    let mut answers = futures_util::stream::iter(groups)
        .map(|((host, repository, number), indices)| async move {
            let answer = lookup(forge, &host, &repository, number)
                .await
                .ok()
                .flatten();
            (indices, answer)
        })
        .buffer_unordered(4);
    while let Some((indices, answer)) = answers.next().await {
        if let Some(entry) = answer {
            for index in indices {
                let target = &mut targets[index].target;
                if entry.item == target.item {
                    target.title.clone_from(&entry.title);
                    target.state.clone_from(&entry.state);
                }
            }
        }
    }
}

/// A client may choose the target, but cannot supply trusted GitHub metadata
/// or bind a span to a different destination than the one the reader opens.
pub(super) async fn prepare(
    state: &AppState,
    prompt: &mut crate::protocol::InitialPrompt,
    may_read: bool,
) -> Option<Response> {
    if prompt.references.is_empty() {
        return None;
    }
    let mut end = 0;
    for binding in &mut prompt.references {
        let span = binding.span.range();
        let target = &mut binding.target;
        let overlaps = |bound: crate::protocol::TextSpan| {
            let other = bound.range();
            span.start < other.end && other.start < span.end
        };
        if span.start < end
            || !prompt
                .text
                .get(span.clone())
                .is_some_and(|marker| target.matches_marker(marker))
            || !target.matches_destination()
            || prompt.skill_invocations.iter().any(|s| overlaps(s.span))
            || prompt.attachments.iter().any(|a| overlaps(a.span))
        {
            return Some(super::session_error_response(
                axum::http::StatusCode::BAD_REQUEST,
                crate::protocol::SessionErrorCode::InvalidCommand,
                "An issue or pull request reference does not match the prompt.",
            ));
        }
        target.title = None;
        target.state = None;
        end = span.end;
    }
    if may_read {
        // A slow or unavailable host must not hold up sending a prompt.
        let _ = tokio::time::timeout(
            state.timings.reference_lookup_timeout,
            resolve_references(state, &mut prompt.references),
        )
        .await;
    }
    None
}
