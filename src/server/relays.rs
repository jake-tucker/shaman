//! The Relay routes: listing the Server's Relays, adding one by address,
//! logging in there, which begins a login or finds one under way, and following
//! it, choosing whether the Server
//! Serves through one, saying a Client has raised its Notice of one coming to
//! need a login, removing one, and asking one which other machines are logged
//! in there, as a Client asks and never of the Server's own accord. They are
//! server administration, refused
//! to Peers, and no Sidekick Tool offers them (ADR-0045).

use std::convert::Infallible;

use axum::{
    Json,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{Stream, stream};
use tokio::sync::watch;

use super::{AppState, decode_session_command, is_authenticated};
use crate::{
    pairing::relay::RelayFailure,
    protocol::{
        AddRelayRequest, RELAY_LOGIN_EVENT, RelayLogin, RelayLoginNeededNotice,
        RelayLoginNeededNoticeClaim, RelayLoginRequest, RelayServeThroughRequest, ServerShutdown,
    },
    relays::failure_status,
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/relays", list_relays)
        .post("/v1/relays", add_relay)
        .delete("/v1/relays/{address}", remove_relay)
        .get("/v1/relays/{address}/login", follow_relay_login)
        .put("/v1/relays/{address}/login", log_in_at_relay)
        .get("/v1/relays/{address}/machines", list_relay_machines)
        .put(
            "/v1/relays/{address}/serve-through",
            set_relay_serve_through,
        )
        .post(
            "/v1/relays/{address}/login-needed-notice",
            notice_relay_login_needed,
        )
}

async fn list_relays(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.relays.list().public_progress()).into_response()
}

async fn add_relay(State(state): State<AppState>, request: Request) -> Response {
    let request =
        match decode_session_command::<AddRelayRequest>(&state, request, "Relay addition").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state.relays.add(&request.address) {
        Ok(relay) => (StatusCode::CREATED, Json(relay)).into_response(),
        Err(failure) => failure_response(failure),
    }
}

/// Has the Server log in at a Relay, the one way a login is begun: it decides,
/// so no Client's asking ends a login another's began.
async fn log_in_at_relay(
    State(state): State<AppState>,
    AxumPath(address): AxumPath<String>,
    request: Request,
) -> Response {
    let request =
        match decode_session_command::<RelayLoginRequest>(&state, request, "Relay login").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .relays
        .log_in(&address, request.afresh, request.reviewed)
        .await
    {
        Ok(lead) => Json(lead).into_response(),
        Err(mut failure) => {
            failure.identity_problem = failure
                .identity_problem
                .map(|problem| state.identity.for_own_clients(problem));
            failure_response(failure)
        }
    }
}

/// Streams the latest login begun at a Relay: where it stands now, then each
/// change, ending once it has ended or the Server begins to stop.
async fn follow_relay_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(address): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.relays.follow_login(&address) {
        Ok(progress) => Sse::new(login_events(progress, state.shutdown.subscribe_to_intent()))
            .keep_alive(KeepAlive::new().interval(state.timings.sse_keepalive_interval))
            .into_response(),
        Err(failure) => failure_response(failure),
    }
}

/// Asks a Relay which other machines are logged in there, within its answer
/// budget: how it answered, whatever that was, so a Client can say so of that
/// Relay alone.
async fn list_relay_machines(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(address): AxumPath<String>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state.relays.machines(&address).await {
        Ok(machines) => Json(machines).into_response(),
        Err(failure) => failure_response(failure),
    }
}

async fn set_relay_serve_through(
    State(state): State<AppState>,
    AxumPath(address): AxumPath<String>,
    request: Request,
) -> Response {
    let request = match decode_session_command::<RelayServeThroughRequest>(
        &state,
        request,
        "Relay Serve-through choice",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .relays
        .set_reviewed_serve_through(&address, request.serve_through, request.reviewed)
    {
        Ok(relay) => Json(relay).into_response(),
        Err(failure) => failure_response(failure),
    }
}

/// Gives the Client claiming it the Notice of the Relay coming to need a
/// login in the lapse it names, where no Client has been given it, answering
/// whether it gave it.
async fn notice_relay_login_needed(
    State(state): State<AppState>,
    AxumPath(address): AxumPath<String>,
    request: Request,
) -> Response {
    let notice = match decode_session_command::<RelayLoginNeededNotice>(
        &state,
        request,
        "Relay login-needed Notice",
    )
    .await
    {
        Ok(notice) => notice,
        Err(response) => return response,
    };
    match state
        .relays
        .claim_login_needed_notice(&address, notice.lapse, notice.claimant)
    {
        Ok(claimed) => Json(RelayLoginNeededNoticeClaim { claimed }).into_response(),
        Err(failure) => failure_response(failure),
    }
}

async fn remove_relay(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(address): AxumPath<String>,
    review: Option<Json<crate::protocol::RelayReview>>,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match state
        .relays
        .remove(&address, review.map(|Json(review)| review), || {
            state.serving.redeemer().list_remotes()
        })
        .await
    {
        Ok(removal) => Json(removal).into_response(),
        Err(failure) => failure_response(failure),
    }
}

fn login_events(
    progress: watch::Receiver<RelayLogin>,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    stream::unfold(Some((progress, shutdown, true)), |following| async move {
        let (mut progress, mut shutdown, first) = following?;
        // A Server that begins to stop lets go of every follower at once,
        // rather than waiting on a login that may take minutes yet.
        if shutdown.borrow().is_some() {
            return None;
        }
        if !first {
            tokio::select! {
                biased;
                _ = shutdown.changed() => return None,
                changed = progress.changed() => if changed.is_err() {
                    return None;
                },
            }
        }
        let mut login = progress.borrow_and_update().clone();
        login.instructions = None;
        let event = Event::default()
            .event(RELAY_LOGIN_EVENT)
            .json_data(&login)
            .expect("a Relay login always serializes");
        let settled = login.outcome.is_settled();
        Some((Ok(event), (!settled).then_some((progress, shutdown, false))))
    })
}

fn failure_response(failure: RelayFailure) -> Response {
    let status = failure_status(&failure);
    super::error_response(
        status,
        crate::protocol::SessionError {
            identity_problem: failure.identity_problem,
            ..crate::protocol::SessionError::new(failure.code, failure.message)
        },
    )
}
