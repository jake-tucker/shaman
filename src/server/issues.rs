//! The routes a Server answers of its Issue Trackers, its Sessions' Issue
//! Links, and its Saved Views (ADR-0110). Every one is its Session API,
//! which a Peer asks over a Pairing as its own Client does: a Peer reads and
//! writes issues with this Server's own Forge Hosts' credentials, which never
//! cross the Pairing, and a write outside this Server's Workspaces is refused
//! however it is asked.

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use super::{
    AppState, asked_by_own_client, decode_session_command, error_response, is_authenticated,
    pull_request_tools::{PullRequestRefusal, fits, fits_many},
    session_error_response,
};
use crate::{
    forge::Priority,
    issues::{IssueError, IssueTrackers},
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, ISSUE_CANDIDATES_PATH, ISSUE_COMMENTS_LIST_PATH,
        ISSUE_COMMENTS_PATH, ISSUE_CREATE_PATH, ISSUE_DETAIL_PATH, ISSUE_LINKED_SESSIONS_PATH,
        ISSUE_LIST_PATH, ISSUE_REACTIONS_PATH, ISSUE_RESOLVE_URL_PATH, ISSUE_SAVED_VIEW_PATH,
        ISSUE_SAVED_VIEWS_PATH, ISSUE_SCOPES_PATH, ISSUE_STATE_PATH, ISSUE_STATUSES_PATH,
        ISSUE_TEMPLATES_PATH, ISSUE_UPDATE_PATH, IssueCandidatesRequest, IssueCommentsRequest,
        IssueDetailRequest, IssueErrorKind, IssueLinkedSessions, IssueLinkedSessionsRequest,
        IssueListRequest, IssueReactionRequest, IssueSavedViewInput, IssueSavedViews,
        IssueStatuses, IssueStatusesRequest, IssueTemplatesRequest, IssueUrlRequest,
        LinkSessionIssueRequest, SESSION_ISSUES_PATH, SessionError, SessionErrorCode, SessionId,
        SessionIssueLinks, SetIssueStateRequest, UnlinkSessionIssueRequest, UpdateIssueRequest,
    },
    sessions::IssueLinkError,
};

/// The longest a Saved View's name may run, in characters.
const MAX_VIEW_NAME_CHARS: usize = 120;

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get(ISSUE_SCOPES_PATH, issue_scopes)
        .post(ISSUE_LIST_PATH, list_issues)
        .post(ISSUE_RESOLVE_URL_PATH, resolve_issue_url)
        .post(ISSUE_DETAIL_PATH, issue_detail)
        .post(ISSUE_STATUSES_PATH, issue_statuses)
        .post(ISSUE_COMMENTS_LIST_PATH, issue_comments)
        .post(ISSUE_CANDIDATES_PATH, issue_candidates)
        .post(ISSUE_TEMPLATES_PATH, issue_templates)
        .post(ISSUE_CREATE_PATH, create_issue)
        .post(ISSUE_UPDATE_PATH, update_issue)
        .post(ISSUE_STATE_PATH, set_issue_state)
        .post(ISSUE_COMMENTS_PATH, comment_on_issue)
        .post(ISSUE_REACTIONS_PATH, react_to_issue)
        .post(ISSUE_LINKED_SESSIONS_PATH, issue_linked_sessions)
        .post(SESSION_ISSUES_PATH, link_session_issue)
        .delete(SESSION_ISSUES_PATH, unlink_session_issue)
        .get(ISSUE_SAVED_VIEWS_PATH, list_saved_views)
        .post(ISSUE_SAVED_VIEWS_PATH, add_saved_view)
        .put(ISSUE_SAVED_VIEW_PATH, replace_saved_view)
        .delete(ISSUE_SAVED_VIEW_PATH, remove_saved_view)
}

/// What every Issue Tracker route a Client or Peer asks is read at: a
/// person waits on it.
const ASKED: Priority = Priority::Interactive;

/// `error` as every Issue route answers it: its kind beside its words, and
/// for a rate limit when to ask again.
fn issue_error_response(state: &AppState, error: &IssueError) -> Response {
    let status = match &error.kind {
        IssueErrorKind::NotConfigured | IssueErrorKind::HostDisabled => StatusCode::CONFLICT,
        IssueErrorKind::Forbidden | IssueErrorKind::ReadOnly => StatusCode::FORBIDDEN,
        IssueErrorKind::NotFound => StatusCode::NOT_FOUND,
        IssueErrorKind::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        IssueErrorKind::UnsupportedFeature | IssueErrorKind::UnsupportedRichTextEdit => {
            StatusCode::NOT_IMPLEMENTED
        }
        IssueErrorKind::InvalidInput
        | IssueErrorKind::AmbiguousTransition { .. }
        | IssueErrorKind::AudienceNotAllowed => StatusCode::BAD_REQUEST,
        IssueErrorKind::ReopenRequired | IssueErrorKind::SilentWriteRejected => {
            StatusCode::CONFLICT
        }
        IssueErrorKind::Unauthenticated
        | IssueErrorKind::UpstreamUnavailable
        | IssueErrorKind::Unknown => StatusCode::BAD_GATEWAY,
    };
    let mut response = error_response(
        status,
        SessionError {
            issue: Some(Box::new(error.kind.clone())),
            git_action: None,
            code: SessionErrorCode::IssueRefused,
            message: error.message.clone(),
            unreachable: None,
            identity_problem: None,
            required_capability: None,
            posture_ceiling: None,
            forge: None,
        },
    );
    if let IssueErrorKind::RateLimited {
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

/// `answer` as JSON, or the refusal it is.
fn answered<T: serde::Serialize>(state: &AppState, answer: Result<T, IssueError>) -> Response {
    match answer {
        Ok(answer) => Json(answer).into_response(),
        Err(error) => issue_error_response(state, &error),
    }
}

/// Whom a request is asked of a tracker for: a person, unless `headers` say
/// that a Peer asks it for an Agent of its own.
fn asked_for(headers: &HeaderMap) -> Priority {
    if headers.contains_key(crate::protocol::FOR_AGENT_HEADER) {
        Priority::Broker
    } else {
        ASKED
    }
}

/// The Issue Trackers as whoever `headers` are of may read them.
fn trackers(state: &AppState, headers: &HeaderMap) -> IssueTrackers {
    if asked_by_own_client(state, headers) {
        state.issues.for_own_client()
    } else {
        state.issues.clone()
    }
}

async fn issue_scopes(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(trackers(&state, &headers).scopes().await).into_response()
}

/// The most places a listing goes on from, one for each part of it.
const MOST_CURSORS: usize = 500;

/// Refuses a listing asked for with more than any is, whoever asks.
fn listing_fits(request: &IssueListRequest) -> Result<(), PullRequestRefusal> {
    let filter = &request.filter;
    fits("text", Some(&filter.text), 1000)?;
    for (name, given) in [("assignee", &filter.assignee), ("author", &filter.author)] {
        fits(name, given.as_deref(), 300)?;
    }
    fits_many("labels", filter.labels.len(), 50)?;
    for label in &filter.labels {
        fits("labels", Some(label), 300)?;
    }
    fits_many("cursors", request.cursors.len(), MOST_CURSORS)?;
    for (part, cursor) in &request.cursors {
        fits("cursors", Some(part), 2048)?;
        fits("cursors", Some(cursor), 2048)?;
    }
    Ok(())
}

async fn list_issues(State(state): State<AppState>, request: Request) -> Response {
    let asked = asked_for(request.headers());
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueListRequest>(&state, request, "Issue listing").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    if let Err(PullRequestRefusal::Invalid(why)) = listing_fits(&request) {
        return issue_error_response(&state, &IssueError::new(IssueErrorKind::InvalidInput, why));
    }
    Json(issues.list(&request, asked).await).into_response()
}

async fn resolve_issue_url(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueUrlRequest>(&state, request, "Issue URL").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(&state, issues.resolve_url(&request.url).await)
}

async fn issue_detail(State(state): State<AppState>, request: Request) -> Response {
    let asked = asked_for(request.headers());
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueDetailRequest>(&state, request, "Issue detail").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(
        &state,
        issues
            .detail(&request.issue, request.include_timeline, asked)
            .await,
    )
}

async fn issue_statuses(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueStatusesRequest>(&state, request, "Issue statuses")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    Json(IssueStatuses {
        statuses: issues.statuses(&request.issues, ASKED).await,
    })
    .into_response()
}

async fn issue_comments(State(state): State<AppState>, request: Request) -> Response {
    let asked = asked_for(request.headers());
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueCommentsRequest>(&state, request, "Issue comments")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(
        &state,
        issues
            .comments(&request.issue, request.cursor.as_deref(), asked)
            .await,
    )
}

async fn issue_candidates(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueCandidatesRequest>(&state, request, "Issue candidates")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(
        &state,
        issues
            .candidates(&request.scope, request.query.as_deref(), ASKED)
            .await,
    )
}

async fn issue_templates(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueTemplatesRequest>(&state, request, "Issue templates")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(&state, issues.templates(&request.scope, ASKED).await)
}

/// Files an issue, linking it to the Session named, as created from it.
async fn create_issue(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let headers = request.headers().clone();
    let request =
        match decode_session_command::<CreateIssueRequest>(&state, request, "Issue creation").await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    // Linking what is filed to a Session works with that Session, which a
    // Peer may only where it operates Sessions (ADR-0114).
    if request.session_id.is_some()
        && let Err(refused) = super::brokered::refuse_peer_lacking(
            &state,
            &headers,
            crate::protocol::PeerCapability::SessionsOperate,
        )
    {
        return refused;
    }
    if let Some(session_id) = request.session_id
        && let Err(refusal) = state.sessions.may_link_issues(session_id)
    {
        return link_error_response(&state, &refusal);
    }
    let detail = match issues.create(&request, ASKED).await {
        Ok(detail) => detail,
        Err(error) => return issue_error_response(&state, &error),
    };
    if let Some(session_id) = request.session_id
        && let Err(refusal) = state.operations.link_filed_issue(session_id, &detail).await
    {
        // The issue stands filed whatever became of its link.
        tracing::warn!(%session_id, "a new issue was not linked: {}", refusal.message());
    }
    (StatusCode::CREATED, Json(detail)).into_response()
}

async fn update_issue(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<UpdateIssueRequest>(&state, request, "Issue update").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(&state, issues.update(&request, ASKED).await)
}

async fn set_issue_state(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request = match decode_session_command::<SetIssueStateRequest>(
        &state,
        request,
        "Issue state",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    answered(&state, issues.set_state(&request, ASKED).await)
}

async fn comment_on_issue(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<CommentOnIssueRequest>(&state, request, "Issue comment")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match issues.comment(&request, ASKED).await {
        Ok(comment) => (StatusCode::CREATED, Json(comment)).into_response(),
        Err(error) => issue_error_response(&state, &error),
    }
}

async fn react_to_issue(State(state): State<AppState>, request: Request) -> Response {
    let issues = trackers(&state, request.headers());
    let request =
        match decode_session_command::<IssueReactionRequest>(&state, request, "Issue reaction")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    answered(&state, issues.react(&request, ASKED).await)
}

async fn issue_linked_sessions(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<IssueLinkedSessionsRequest>(
        &state,
        request,
        "Issue linked sessions",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    Json(IssueLinkedSessions {
        entries: state.sessions.sessions_linking(&request.issues),
    })
    .into_response()
}

/// A refusal to change a Session's Issue Links.
pub(super) fn link_error_response(state: &AppState, error: &IssueLinkError) -> Response {
    let (status, code) = match error {
        IssueLinkError::SessionNotFound => {
            (StatusCode::NOT_FOUND, SessionErrorCode::SessionNotFound)
        }
        IssueLinkError::Subagent | IssueLinkError::Sidekick | IssueLinkError::TooMany => {
            (StatusCode::CONFLICT, SessionErrorCode::IssueLinkRefused)
        }
        IssueLinkError::Issue(error) => return issue_error_response(state, error),
        IssueLinkError::Unrecorded(_) => {
            tracing::warn!("{}", error.message());
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    session_error_response(status, code, error.message())
}

fn links_answer(session_id: SessionId, links: Vec<crate::protocol::SessionIssueLink>) -> Response {
    Json(SessionIssueLinks { session_id, links }).into_response()
}

async fn link_session_issue(
    State(state): State<AppState>,
    Path(session_id): Path<SessionId>,
    request: Request,
) -> Response {
    let asked = asked_for(request.headers());
    let request = match decode_session_command::<LinkSessionIssueRequest>(
        &state,
        request,
        "Issue link",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .operations
        .link_session_issue(session_id, request, asked)
        .await
    {
        Ok(links) => links_answer(session_id, links),
        Err(error) => link_error_response(&state, &error),
    }
}

async fn unlink_session_issue(
    State(state): State<AppState>,
    Path(session_id): Path<SessionId>,
    request: Request,
) -> Response {
    let request =
        match decode_session_command::<UnlinkSessionIssueRequest>(&state, request, "Issue unlink")
            .await
        {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .operations
        .unlink_session_issue(session_id, &request.issue)
        .await
    {
        Ok(links) => links_answer(session_id, links),
        Err(error) => link_error_response(&state, &error),
    }
}

/// A Saved View's input as it may be kept, or why not.
#[allow(clippy::result_large_err)]
fn checked_view(mut input: IssueSavedViewInput) -> Result<IssueSavedViewInput, Response> {
    input.name = input.name.trim().to_owned();
    if input.name.is_empty() || input.name.chars().count() > MAX_VIEW_NAME_CHARS {
        return Err(session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            format!("A saved view needs a name of 1 to {MAX_VIEW_NAME_CHARS} characters"),
        ));
    }
    input.hide_workspaces.sort();
    input.hide_workspaces.dedup();
    Ok(input)
}

fn storage_failure(error: &crate::storage::StorageError) -> Response {
    tracing::warn!("a Saved View could not be read or written: {error}");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn view_not_found() -> Response {
    session_error_response(
        StatusCode::NOT_FOUND,
        SessionErrorCode::SavedViewNotFound,
        "This server keeps no such saved view",
    )
}

async fn list_saved_views(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.saved_views.list().await {
        Ok(views) => Json(IssueSavedViews { views }).into_response(),
        Err(error) => storage_failure(&error),
    }
}

async fn add_saved_view(State(state): State<AppState>, request: Request) -> Response {
    let input =
        match decode_session_command::<IssueSavedViewInput>(&state, request, "Saved view").await {
            Ok(input) => input,
            Err(response) => return response,
        };
    let input = match checked_view(input) {
        Ok(input) => input,
        Err(response) => return response,
    };
    match state.saved_views.add(input).await {
        Ok(view) => (StatusCode::CREATED, Json(view)).into_response(),
        Err(error) => storage_failure(&error),
    }
}

async fn replace_saved_view(
    State(state): State<AppState>,
    Path(view_id): Path<String>,
    request: Request,
) -> Response {
    let input =
        match decode_session_command::<IssueSavedViewInput>(&state, request, "Saved view").await {
            Ok(input) => input,
            Err(response) => return response,
        };
    let input = match checked_view(input) {
        Ok(input) => input,
        Err(response) => return response,
    };
    match state.saved_views.replace(view_id, input).await {
        Ok(Some(view)) => Json(view).into_response(),
        Ok(None) => view_not_found(),
        Err(error) => storage_failure(&error),
    }
}

async fn remove_saved_view(
    State(state): State<AppState>,
    Path(view_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.saved_views.remove(view_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => view_not_found(),
        Err(error) => storage_failure(&error),
    }
}
