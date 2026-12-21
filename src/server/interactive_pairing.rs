//! Loopback administration routes for experimental interactive pairing
//! (`shaman-interactive/1`, ADR-0118, #1144).
//!
//! All routes live beneath `/v1/pairing/interactive/...` and are therefore
//! strictly server administration, refused to Peers and Sidekicks (ADR-0106).
//!
//! Each open/start endpoint returns an SSE stream that OWNS the single
//! UI-bound attempt handle (`DesktopAttemptHandle` or `ActiveLaptopStreamHandle`).
//! Closing the UI or dropping the loopback connection drops the handle and
//! immediately terminates the attempt, clearing displays and secrets.

use std::convert::Infallible;

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{Stream, stream};
use shaman_pairing::pq::interactive::{
    DesktopAttemptHandle, DesktopUiState, LaptopCloseReason, LaptopUiState,
};
use tokio::sync::watch;

use super::{AppState, decode_session_command, is_authenticated, session_error_response};
use crate::{
    protocol::{
        ServerShutdown, SessionErrorCode,
        interactive_pairing::{
            CancelInteractiveRequest, INTERACTIVE_DESKTOP_EVENT, INTERACTIVE_LAPTOP_EVENT,
            InteractivePairingStatus, OpenInteractiveDesktopRequest, StartInteractiveLaptopRequest,
            SubmitInteractiveCodeRequest,
        },
    },
    serving::pq_interactive::{
        ActiveLaptopStreamHandle, InteractiveOpenFailure, desktop_ui_state_to_wire,
        laptop_ui_state_to_wire,
    },
};

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/pairing/interactive/status", interactive_status)
        .post("/v1/pairing/interactive/desktop", open_desktop)
        .post("/v1/pairing/interactive/desktop/code", submit_desktop_code)
        .post("/v1/pairing/interactive/desktop/cancel", cancel_desktop)
        .post("/v1/pairing/interactive/laptop", start_laptop)
        .post("/v1/pairing/interactive/laptop/code", submit_laptop_code)
        .post("/v1/pairing/interactive/laptop/cancel", cancel_laptop)
}

async fn interactive_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(InteractivePairingStatus {
        enabled: state.interactive_pairing.is_enabled(),
    })
    .into_response()
}

// The owning response stream drops its guard on completion or loss.
// Neither the owner ID nor any verification material enters the broadcast.
struct InteractiveStreamGuard(watch::Sender<u32>);

impl InteractiveStreamGuard {
    fn begin(sender: watch::Sender<u32>) -> Option<Self> {
        // Reserve before either role starts any work, including the dial.
        let claimed = sender.send_if_modified(|active| {
            if *active != 0 {
                return false;
            }
            *active = 1;
            true
        });
        claimed.then(|| Self(sender))
    }
}

impl Drop for InteractiveStreamGuard {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

async fn open_desktop(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<OpenInteractiveDesktopRequest>(
        &state,
        request,
        "Interactive pairing open",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let Some(activity) = InteractiveStreamGuard::begin(state.interactive_activity.clone()) else {
        return open_failure_response(InteractiveOpenFailure::AttemptAlreadyOpen);
    };
    match state.interactive_pairing.open_desktop(request).await {
        Ok(handle) => Sse::new(desktop_events(
            handle,
            state.shutdown.subscribe_to_intent(),
            activity,
        ))
        .keep_alive(KeepAlive::new().interval(state.timings.sse_keepalive_interval))
        .into_response(),
        Err(failure) => open_failure_response(failure),
    }
}

async fn submit_desktop_code(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<SubmitInteractiveCodeRequest>(
        &state,
        request,
        "Interactive pairing verification code",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let answer = state.interactive_pairing.submit_desktop_code(request).await;
    Json(answer).into_response()
}

async fn cancel_desktop(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<CancelInteractiveRequest>(
        &state,
        request,
        "Interactive pairing cancel",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let answer = state.interactive_pairing.cancel_desktop(request).await;
    Json(answer).into_response()
}

async fn start_laptop(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<StartInteractiveLaptopRequest>(
        &state,
        request,
        "Interactive pairing start",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let Some(activity) = InteractiveStreamGuard::begin(state.interactive_activity.clone()) else {
        return open_failure_response(InteractiveOpenFailure::AttemptAlreadyOpen);
    };
    match state.interactive_pairing.start_laptop(request).await {
        Ok(handle) => Sse::new(laptop_events(
            handle,
            state.shutdown.subscribe_to_intent(),
            activity,
        ))
        .keep_alive(KeepAlive::new().interval(state.timings.sse_keepalive_interval))
        .into_response(),
        Err(failure) => open_failure_response(failure),
    }
}

async fn submit_laptop_code(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<SubmitInteractiveCodeRequest>(
        &state,
        request,
        "Interactive pairing verification code",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let answer = state.interactive_pairing.submit_laptop_code(request).await;
    Json(answer).into_response()
}

async fn cancel_laptop(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<CancelInteractiveRequest>(
        &state,
        request,
        "Interactive pairing cancel",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let answer = state.interactive_pairing.cancel_laptop(request);
    Json(answer).into_response()
}

fn open_failure_response(failure: InteractiveOpenFailure) -> Response {
    let (status, code) = match &failure {
        InteractiveOpenFailure::FeatureDisabled
        | InteractiveOpenFailure::NotAvailable
        | InteractiveOpenFailure::AttemptAlreadyOpen
        | InteractiveOpenFailure::InviteNotLive => {
            (StatusCode::CONFLICT, SessionErrorCode::InvalidCommand)
        }
        InteractiveOpenFailure::InvalidInput(_) | InteractiveOpenFailure::SelfPairingNotAllowed => {
            (StatusCode::BAD_REQUEST, SessionErrorCode::InvalidCommand)
        }
    };
    session_error_response(status, code, failure.message())
}

fn desktop_events(
    handle: DesktopAttemptHandle,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    activity: InteractiveStreamGuard,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let state_rx = handle.subscribe_state();
    stream::unfold(
        Some(((handle, activity), state_rx, shutdown, true)),
        |following| async move {
            let ((handle, activity), mut state_rx, mut shutdown, first) = following?;
            if shutdown.borrow().is_some() {
                drop(handle);
                return None;
            }
            if !first {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => {
                        drop(handle);
                        return None;
                    }
                    changed = state_rx.changed() => if changed.is_err() {
                        drop(handle);
                        return None;
                    },
                }
            }
            let current = state_rx.borrow_and_update().clone();
            let settled = matches!(current, DesktopUiState::Closed { .. });
            let wire = desktop_ui_state_to_wire(&current);
            let event = Event::default()
                .event(INTERACTIVE_DESKTOP_EVENT)
                .json_data(&wire)
                .expect("interactive desktop state always serializes");
            let next = if settled {
                drop(handle);
                None
            } else {
                Some(((handle, activity), state_rx, shutdown, false))
            };
            Some((Ok(event), next))
        },
    )
}

fn laptop_events(
    handle: ActiveLaptopStreamHandle,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    activity: InteractiveStreamGuard,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let state_rx = handle.subscribe_state();
    stream::unfold(
        Some(((handle, activity), state_rx, shutdown, true)),
        |following| async move {
            let ((mut handle, activity), mut state_rx, mut shutdown, first) = following?;
            if shutdown.borrow().is_some() {
                drop(handle);
                return None;
            }
            if !first {
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => {
                        drop(handle);
                        return None;
                    }
                    changed = state_rx.changed() => if changed.is_err() {
                        drop(handle);
                        return None;
                    },
                }
            }
            let current = state_rx.borrow_and_update().clone();
            let settled = matches!(current, LaptopUiState::Closed { .. });
            let delivered = if matches!(
                current,
                LaptopUiState::Closed {
                    reason: LaptopCloseReason::Delivered
                }
            ) {
                handle.take_delivered().await
            } else {
                None
            };
            let wire = laptop_ui_state_to_wire(&current, delivered);
            let event = Event::default()
                .event(INTERACTIVE_LAPTOP_EVENT)
                .json_data(&wire)
                .expect("interactive laptop state always serializes");
            let next = if settled {
                drop(handle);
                None
            } else {
                Some(((handle, activity), state_rx, shutdown, false))
            };
            Some((Ok(event), next))
        },
    )
}
