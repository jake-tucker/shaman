//! The routes a Peer owning a remote brokered Subagent asks of the Serving
//! Server holding it (ADR-0095): spawning it, reading how it stands, sending
//! it more work, keeping its inherited Approval Posture current, and
//! following it. Only the Peer that spawned a Subagent is answered on them,
//! as the Serving listener names and proves that Peer on everything it
//! carries here; a local Client, or another Peer, is refused.

use axum::{
    Json,
    extract::{Path as AxumPath, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
};
use futures_util::{StreamExt, stream};
use tokio::sync::{broadcast, watch};

use super::{
    AppState, decode_session_command, is_authenticated, session_error_response, too_old_for_this,
};
use crate::pairing::ForwardedPeer;
use crate::protocol::{
    BROKERED_SUBAGENT_EVENT, BROKERED_SUBAGENT_SNAPSHOT_EVENT, BrokeredDelegationDelivery,
    BrokeredDelegationOutcome, BrokeredEventsQuery, BrokeredSubagentEvent, BrokeredSubagentReading,
    RemoteParent, SendBrokeredDelegationRequest, SendBrokeredDelegationResponse,
    SequencedBrokeredEvent, ServerShutdown, SessionErrorCode, SessionId,
    SpawnBrokeredSubagentRequest, SpawnBrokeredSubagentResponse, SpawnedWorktree,
    SubagentInterventions, SubagentTreeChange, SubagentTreeUpdate,
    UpdateRemoteParentPostureRequest,
};
use crate::provider::{
    BrokeredSendRefusal, BrokeredSpawnRefusal, DeliveryMode, DeliveryOutcome, PeerSpawnRefusal,
    PeerSpawnRequest,
};
use crate::server::operations::{SubagentWorktree, WorktreeOutcome};
use crate::serving::ForgedAuthor;
use crate::sessions::{BrokeredEventsFeed, PeerDelegator, SessionStore};

/// The Peer asking, where the Serving listener carried the request here for
/// one; `None` for a local Client's. Refused where the request is not
/// authenticated, or names a Peer the listener did not.
// A rejection is the Response the handler returns as-is.
#[allow(clippy::result_large_err)]
pub(super) fn asking_peer(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<ForwardedPeer>, Response> {
    if !is_authenticated(headers, &state.descriptor.token) {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    }
    state
        .serving
        .forwarded_peer(headers)
        .map_err(|ForgedAuthor| {
            session_error_response(
                StatusCode::BAD_REQUEST,
                SessionErrorCode::InvalidCommand,
                "A client asks as the user, so its request names no peer; only a paired \
                 server's request is named so, by the server it reaches this one through.",
            )
        })
}

/// What a request only the Peer owning a remote brokered Subagent may make
/// is refused with, made by anyone else.
pub(super) fn not_owning_peer(what: &str) -> Response {
    session_error_response(
        StatusCode::FORBIDDEN,
        SessionErrorCode::NotOwningPeer,
        format!("Only the paired server that spawned this subagent may {what}."),
    )
}

/// What a request is answered with that names a Session not held here.
fn session_not_found() -> Response {
    session_error_response(
        StatusCode::NOT_FOUND,
        SessionErrorCode::SessionNotFound,
        "Session does not exist on this server instance",
    )
}

/// `POST /v1/brokered-subagents`: spawns a remote brokered Subagent for the
/// Peer asking, beneath one of its own Sessions (ADR-0095), in the directory
/// it names read as this Server reads paths, and in the Worktree it names
/// there, where it names one. The Peer chose the Subagent's Session id ahead
/// of asking, so a retry of a spawn it already made is answered as the spawn
/// was, and spawns nothing more.
pub(super) async fn spawn_brokered_subagent(
    State(state): State<AppState>,
    request: Request,
) -> Response {
    let peer = match asking_peer(&state, request.headers()) {
        Ok(Some(peer)) => peer,
        Ok(None) => return not_owning_peer("spawn it"),
        Err(response) => return response,
    };
    let spawn = match decode_session_command::<SpawnBrokeredSubagentRequest>(
        &state,
        request,
        "Brokered subagent spawn",
    )
    .await
    {
        Ok(spawn) => spawn,
        Err(response) => return response,
    };
    if let Err(error) = state.sessions.hydrate(spawn.session_id).await {
        tracing::warn!("Session hydration failed: {error}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let retried = match state.sessions.owning_peer(spawn.session_id) {
        Some(owner) if owner == peer.fingerprint => {
            if let Some(answer) = state.sessions.peer_spawn_answer(spawn.session_id) {
                return Json(answer).into_response();
            }
            true
        }
        Some(_) => return not_owning_peer("spawn it"),
        None if state.sessions.holds(spawn.session_id) => return taken(),
        None => false,
    };
    let named = match state
        .operations
        .directory_for_subagent(&spawn.directory)
        .await
    {
        Ok(named) => named,
        Err(refusal) => return directory_refused(refusal),
    };
    let (location, worktree) = match &spawn.worktree {
        None => match named.location() {
            Ok(location) => (location, None),
            Err(refusal) => return directory_refused(refusal),
        },
        Some(name) => {
            match state
                .operations
                .worktree_for_peer_subagent(&named, name)
                .await
            {
                Ok(found) => {
                    let spawned = spawned_worktree(name, &found);
                    (found.location, Some(spawned))
                }
                Err(refusal) => {
                    return session_error_response(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        SessionErrorCode::InvalidWorkspace,
                        crate::broker::refused_worktree_words(name, refusal),
                    );
                }
            }
        }
    };
    let turn_id = if retried {
        // Spawned before this process began, so not answered by it: the
        // Subagent stands, and is answered where it first worked.
        match state
            .sessions
            .snapshot(spawn.session_id)
            .and_then(|snapshot| snapshot.turns.first().map(|turn| turn.id))
        {
            Some(turn_id) => turn_id,
            None => return session_not_found(),
        }
    } else {
        let spawned = state.providers.spawn_peer_owned_subagent(PeerSpawnRequest {
            session_id: spawn.session_id,
            remote_parent: RemoteParent {
                peer_fingerprint: peer.fingerprint.clone(),
                peer_name: peer.name.clone(),
                parent_session_id: spawn.parent_session_id,
                root_session_id: spawn.root_session_id,
                delegator_name: spawn.delegator_name.clone(),
                ancestor_depth: spawn.ancestor_depth,
                origin_max_depth: spawn.origin_max_depth,
                origin_max_concurrent: spawn.origin_max_concurrent,
            },
            selection: spawn.selection,
            name: spawn.name,
            description: spawn.description,
            delegation: spawn.delegation,
            location,
            spawner_posture: spawn.spawner_posture,
        });
        match spawned {
            Ok(turn_id) => turn_id,
            Err(PeerSpawnRefusal::Taken) => return taken(),
            Err(PeerSpawnRefusal::Refused(refusal)) => return spawn_refused(refusal),
        }
    };
    let Some(session) = state.sessions.session(spawn.session_id) else {
        return session_not_found();
    };
    let answer = SpawnBrokeredSubagentResponse {
        session_id: spawn.session_id,
        turn_id,
        worktree,
        workspace_path: session.workspace.path.clone(),
        workspace_icon: session.workspace.icon.clone(),
        execution_directory: session.execution_directory,
    };
    state.sessions.keep_peer_spawn_answer(answer.clone());
    Json(answer).into_response()
}

/// The Worktree a Peer's spawn named, as it was found for it.
fn spawned_worktree(name: &str, found: &SubagentWorktree<'_>) -> SpawnedWorktree {
    SpawnedWorktree {
        name: name.to_owned(),
        directory: found.location.execution_directory.path.clone(),
        branch: found.branch.clone().unwrap_or_default(),
        outcome: match found.outcome {
            WorktreeOutcome::Created => crate::protocol::WorktreeOutcome::Created,
            WorktreeOutcome::Reused => crate::protocol::WorktreeOutcome::Reused,
            WorktreeOutcome::Recovered => crate::protocol::WorktreeOutcome::Recovered,
        },
    }
}

/// What a spawn naming a Session id a Session here already goes by, not one
/// the Peer asking owns, is refused with.
fn taken() -> Response {
    session_error_response(
        StatusCode::CONFLICT,
        SessionErrorCode::NotOwningPeer,
        "A session here already goes by that id, so nothing was spawned.",
    )
}

/// What a spawn whose directory could not be had is refused with.
fn directory_refused(refusal: crate::server::operations::SubagentDirectoryRefusal) -> Response {
    let code = match &refusal {
        crate::server::operations::SubagentDirectoryRefusal::SidekickWorkspace { .. } => (
            StatusCode::CONFLICT,
            SessionErrorCode::SidekickWorkspaceSession,
        ),
        _ => (
            StatusCode::UNPROCESSABLE_ENTITY,
            SessionErrorCode::InvalidWorkspace,
        ),
    };
    session_error_response(
        code.0,
        code.1,
        crate::broker::refused_directory_words(refusal),
    )
}

/// What a spawn refused as a local spawn is refused is answered with.
fn spawn_refused(refusal: BrokeredSpawnRefusal) -> Response {
    let (status, code) = match &refusal {
        BrokeredSpawnRefusal::Capped(_) => {
            (StatusCode::CONFLICT, SessionErrorCode::SubagentCapReached)
        }
        BrokeredSpawnRefusal::Refused(_) => {
            (StatusCode::CONFLICT, SessionErrorCode::InvalidCommand)
        }
    };
    session_error_response(status, code, crate::broker::refused_spawn_words(refusal))
}

/// The Peer asking, where it is the one owning the remote brokered Subagent
/// `session_id` here; refused for anyone else, as a request to `what`.
#[allow(clippy::result_large_err)]
pub(super) fn owner_asks(
    state: &AppState,
    headers: &HeaderMap,
    session_id: SessionId,
    what: &str,
) -> Result<ForwardedPeer, Response> {
    let peer = asking_peer(state, headers)?.ok_or_else(|| not_owning_peer(what))?;
    match state.sessions.owning_peer(session_id) {
        Some(owner) if owner == peer.fingerprint => Ok(peer),
        None if !state.sessions.holds(session_id) => Err(session_not_found()),
        _ => Err(not_owning_peer(what)),
    }
}

/// `GET /v1/sessions/{session_id}/brokered-reading`: how the remote brokered
/// Subagent stands, for the Peer owning it.
pub(super) async fn read_brokered_subagent(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = owner_asks(&state, &headers, session_id, "read how it stands") {
        return response;
    }
    match state.sessions.peer_owned_reading(session_id) {
        Some(reading) => Json(reading).into_response(),
        None => session_not_found(),
    }
}

/// `POST /v1/sessions/{session_id}/delegations`: more work for the remote
/// brokered Subagent, from an Agent of the Peer owning it: into the Turn it
/// works in, as a steer; behind that work, queued; or as a new Turn, where it
/// is idle — under the Approval Posture its spawner holds now, which it
/// adopts first. The Peer named the Delegation ahead of asking, so a retry
/// of one already delivered is answered as it was, and delivers nothing.
pub(super) async fn send_brokered_delegation(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    let peer = match owner_asks(&state, request.headers(), session_id, "send it work") {
        Ok(peer) => peer,
        Err(response) => return response,
    };
    let sent = match decode_session_command::<SendBrokeredDelegationRequest>(
        &state,
        request,
        "Brokered delegation",
    )
    .await
    {
        Ok(sent) => sent,
        Err(response) => return response,
    };
    if let Some(answer) = state.sessions.peer_delegation_answer(sent.act_id) {
        return Json(answer).into_response();
    }
    let mode = match sent.delivery {
        BrokeredDelegationDelivery::Steer => DeliveryMode::Steer,
        BrokeredDelegationDelivery::Queue => DeliveryMode::Queue,
        BrokeredDelegationDelivery::Unknown => return too_old_for_this(),
    };
    state.sessions.note_peer_delegator(
        sent.delegator_session_id,
        PeerDelegator {
            name: sent.delegator_name.clone(),
            peer_name: peer.name.clone(),
        },
    );
    state
        .sessions
        .note_peer_concurrency(session_id, sent.origin_max_concurrent);
    // The posture its spawner holds now reaches it before anything it is
    // sent does, so a resume begins under it.
    if let Some(updates) = state
        .sessions
        .adopt_remote_parent_posture(session_id, sent.spawner_posture.clone())
    {
        super::apply_live_posture_updates(&state.providers, updates).await;
    }
    let delivered = state
        .providers
        .send_to_brokered_subagent(
            sent.delegator_session_id,
            session_id,
            &sent.message,
            None,
            mode,
            Some(sent.act_id),
        )
        .await;
    let answer = match delivered {
        Ok(DeliveryOutcome::Queued) => SendBrokeredDelegationResponse {
            delivered: BrokeredDelegationOutcome::Queued,
            turn_id: None,
        },
        Ok(outcome) => SendBrokeredDelegationResponse {
            delivered: match outcome {
                DeliveryOutcome::Steered => BrokeredDelegationOutcome::Steered,
                _ => BrokeredDelegationOutcome::Resumed,
            },
            // The Turn it reached: the one it steered, or the one it began,
            // either way the Subagent's latest.
            turn_id: state
                .sessions
                .snapshot(session_id)
                .and_then(|snapshot| snapshot.turns.last().map(|turn| turn.id)),
        },
        Err(refusal) => return send_refused(refusal),
    };
    state
        .sessions
        .keep_peer_delegation_answer(sent.act_id, answer.clone());
    Json(answer).into_response()
}

/// What a Delegation that was not delivered is refused with.
fn send_refused(refusal: BrokeredSendRefusal) -> Response {
    match refusal {
        BrokeredSendRefusal::Unreachable(_) => session_not_found(),
        BrokeredSendRefusal::Capped(cap) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::SubagentCapReached,
            crate::broker::refused_spawn_words(BrokeredSpawnRefusal::Capped(cap)),
        ),
        BrokeredSendRefusal::EmptyMessage => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::EmptyPrompt,
            "The message is empty: say what the subagent is to do.",
        ),
        BrokeredSendRefusal::Refused(words) => session_error_response(
            StatusCode::CONFLICT,
            SessionErrorCode::InvalidCommand,
            words,
        ),
    }
}

/// `PUT /v1/sessions/{session_id}/remote-parent-posture`: the Approval
/// Posture the remote brokered Subagent's spawner on the Peer owning it holds
/// now, which the Subagent and everything beneath it here take up at once
/// (ADR-0036).
pub(super) async fn update_remote_parent_posture(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    request: Request,
) -> Response {
    if let Err(response) = owner_asks(
        &state,
        request.headers(),
        session_id,
        "set its approval posture",
    ) {
        return response;
    }
    let update = match decode_session_command::<UpdateRemoteParentPostureRequest>(
        &state,
        request,
        "Remote parent posture",
    )
    .await
    {
        Ok(update) => update,
        Err(response) => return response,
    };
    if update
        .spawner_posture
        .as_ref()
        .is_some_and(|posture| !posture.value.is_known())
    {
        return too_old_for_this();
    }
    match state
        .sessions
        .adopt_remote_parent_posture(session_id, update.spawner_posture)
    {
        Some(updates) => {
            super::apply_live_posture_updates(&state.providers, updates).await;
            StatusCode::NO_CONTENT.into_response()
        }
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `GET /v1/sessions/{session_id}/brokered-events`: the remote brokered
/// Subagent's stream, for the Peer owning it — a snapshot of how it stands,
/// its tree here, what waits on the user in it and what the stream kept past
/// `after_seq`, then each change as it happens, every one stamped with the
/// stream's next sequence number.
pub(super) async fn brokered_subagent_events(
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<SessionId>,
    Query(query): Query<BrokeredEventsQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = owner_asks(&state, &headers, session_id, "follow it") {
        return response;
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if let Err(error) = state.sessions.prepare_subagent_tree(session_id).await {
        tracing::warn!("Session hydration failed: {error}");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let Some(feed) = state
        .sessions
        .follow_brokered_events(session_id, query.after_seq)
    else {
        return session_not_found();
    };
    Sse::new(brokered_event_stream(
        state.sessions.clone(),
        session_id,
        feed,
        shutdown,
        state.timings.sse_keepalive_interval,
    ))
    .into_response()
}

/// What a `brokered-events` stream has told its follower so far, beyond the
/// sequence: how the Subagent last stood and what last waited in its tree,
/// so each changes is told once.
struct Followed {
    sessions: SessionStore,
    session_id: SessionId,
    reading: BrokeredSubagentReading,
    interventions: Vec<SubagentInterventions>,
    told: broadcast::Receiver<SequencedBrokeredEvent>,
    tree: broadcast::Receiver<SubagentTreeUpdate>,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive: tokio::time::Interval,
    /// Events read but not yet sent, oldest first.
    owed: std::collections::VecDeque<SequencedBrokeredEvent>,
    ended: bool,
}

impl Followed {
    /// What changed of how the Subagent stands and what waits in its tree
    /// since the follower last heard, each stamped in turn.
    fn read_again(&mut self) {
        if let Some(reading) = self.sessions.peer_owned_reading(self.session_id)
            && reading != self.reading
        {
            self.reading = reading.clone();
            self.owed.push_back(self.sessions.stamp_brokered_event(
                self.session_id,
                BrokeredSubagentEvent::ReadingChanged { reading },
            ));
        }
        let interventions = self.sessions.peer_owned_interventions(self.session_id);
        if interventions != self.interventions {
            self.interventions = interventions.clone();
            self.owed.push_back(self.sessions.stamp_brokered_event(
                self.session_id,
                BrokeredSubagentEvent::InterventionsChanged { interventions },
            ));
        }
    }
}

/// The SSE event `event` travels as.
fn sse_event(name: &'static str, seq: u64, data: &impl serde::Serialize) -> Event {
    Event::default()
        .event(name)
        .id(seq.to_string())
        .json_data(data)
        .expect("brokered event payloads always serialize")
}

/// A `brokered-events` stream: `feed`'s snapshot, then each change to the
/// Subagent `session_id` as it happens, until Shaman stops, the Subagent's
/// tree is gone, or the follower falls too far behind to be told all it
/// missed — which ends the stream, for it to open again past what it heard.
fn brokered_event_stream(
    sessions: SessionStore,
    session_id: SessionId,
    feed: BrokeredEventsFeed,
    shutdown: watch::Receiver<Option<ServerShutdown>>,
    keepalive_interval: std::time::Duration,
) -> impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>> {
    let opening = sse_event(
        BROKERED_SUBAGENT_SNAPSHOT_EVENT,
        feed.snapshot.seq,
        &feed.snapshot,
    );
    let followed = Followed {
        sessions,
        session_id,
        reading: feed.snapshot.reading.clone(),
        interventions: feed.snapshot.interventions.clone(),
        told: feed.told,
        tree: feed.tree,
        shutdown,
        keepalive: tokio::time::interval_at(
            tokio::time::Instant::now() + keepalive_interval,
            keepalive_interval,
        ),
        owed: Default::default(),
        ended: false,
    };
    stream::once(async move { Ok(opening) }).chain(stream::unfold(
        followed,
        |mut followed| async move {
            loop {
                // Every event stamped before one this follower stamped was
                // told as it was stamped, under the same lock, so taking all
                // told so far and sending in sequence keeps the stream in
                // order.
                loop {
                    match followed.told.try_recv() {
                        Ok(event) => followed.owed.push_back(event),
                        Err(broadcast::error::TryRecvError::Empty) => break,
                        Err(_) => return None,
                    }
                }
                followed
                    .owed
                    .make_contiguous()
                    .sort_unstable_by_key(|event| event.seq);
                if let Some(event) = followed.owed.pop_front() {
                    let sent = sse_event(BROKERED_SUBAGENT_EVENT, event.seq, &event);
                    return Some((Ok(sent), followed));
                }
                if followed.ended || followed.shutdown.borrow().is_some() {
                    return None;
                }
                tokio::select! {
                    biased;
                    _ = followed.shutdown.changed() => return None,
                    told = followed.told.recv() => match told {
                        Ok(event) => {
                            followed.owed.push_back(event);
                            followed.read_again();
                        }
                        Err(_) => return None,
                    },
                    update = followed.tree.recv() => match update {
                        Ok(update) => {
                            let deleted = update.change == SubagentTreeChange::TreeDeleted;
                            let event = followed.sessions.stamp_brokered_event(
                                followed.session_id,
                                BrokeredSubagentEvent::TreeChanged { update },
                            );
                            followed.owed.push_back(event);
                            if deleted {
                                followed.ended = true;
                            } else {
                                followed.read_again();
                            }
                        }
                        Err(_) => return None,
                    },
                    _ = followed.keepalive.tick() => {
                        return Some((Ok(Event::default().comment("keep-alive")), followed));
                    }
                }
            }
        },
    ))
}

/// Stops and deletes every remote brokered Subagent each Peer whose Pairing
/// ends here owns, and everything beneath each, as its Pairing ends: no Peer
/// is left to follow, delegate to or delete them, so nothing of them is left
/// working, or lying on this Server's disk, unseen (ADR-0095). Ends with the
/// Server.
pub(super) async fn forget_gone_peers(state: AppState, mut gone: broadcast::Receiver<String>) {
    loop {
        match gone.recv().await {
            Ok(peer) => forget_peer(&state, &peer).await,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

/// Stops and deletes every remote brokered Subagent the Peer `peer` owns
/// here; see [`forget_gone_peers`].
async fn forget_peer(state: &AppState, peer: &str) {
    for session_id in state.sessions.owned_by_peer(peer) {
        match state.sessions.delete_owned_by_peer(session_id, peer) {
            Ok(deleted) => super::settle_deletion(state, deleted).await,
            Err(error) => tracing::warn!(
                %session_id,
                "a remote brokered Subagent whose Peer's Pairing ended was not deleted: {error:?}"
            ),
        }
    }
}
