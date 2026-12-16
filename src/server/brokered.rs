//! The routes a Peer owning a remote brokered Subagent asks of the Serving
//! Server holding it (ADR-0095): spawning it, reading how it stands, sending
//! it more work, keeping its inherited Approval Posture current, and
//! following it (see `events`). Only the Peer that spawned a Subagent is
//! answered on them, as the Serving listener names and proves that Peer on
//! everything it carries here; a local Client, or another Peer, is refused.
//! What this Server holds for a Peer whose Pairing ends is let go of in
//! `cleanup`, and what runs past a Posture Ceiling lowered meanwhile is
//! brought down to it in `ceilings`.
//!
//! A Peer chooses the ids its requests name — the Subagent's Session, the
//! Sessions above it on the Peer, the Delegation — so none may name a Session
//! of this Server's own, and a retry of a spawn or a Delegation, however its
//! arrivals race, is delivered once and answered alike. What was answered is
//! known to this process alone: a Delegation the Peer retries after this
//! Server restarted, having delivered it before, is delivered again, opening
//! a Turn of its own, since nothing stored ties the Turn it opened to the
//! name the Peer gave it. A spawn retried after a restart finds its Subagent
//! standing, and is answered with it.

mod ceilings;
mod cleanup;
mod events;

pub(super) use ceilings::hold_to_lowered_ceilings;
pub(super) use cleanup::forget_gone_peers;
pub(super) use events::brokered_subagent_events;

use axum::{
    Json,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use ceilings::adopt_spawners_posture;
use cleanup::forget_if_disallowed;

use super::{
    AppState, decode_session_command, is_authenticated, session_error_response, too_old_for_this,
};
use crate::pairing::ForwardedPeer;
use crate::protocol::{
    BrokeredDelegationDelivery, BrokeredDelegationOutcome, InheritedApprovalPosture,
    PeerCapability, RemoteParent, SendBrokeredDelegationRequest, SendBrokeredDelegationResponse,
    SessionErrorCode, SessionId, SpawnBrokeredSubagentRequest, SpawnBrokeredSubagentResponse,
    SpawnedWorktree, UpdateRemoteParentPostureRequest,
};
use crate::provider::{BrokeredSendRefusal, BrokeredSpawnRefusal, DeliveryMode, DeliveryOutcome};
use crate::server::operations::SubagentWorktree;
use crate::serving::{ForgedAuthor, capability_refusal};
use crate::sessions::{
    ActClaim, ActReservation, MAX_PEER_DELEGATORS_PER_SUBAGENT, PeerAct, PeerAnswer,
    PeerDelegatorRefusal, PeerSpawn, PeerSpawnRefusal,
};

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

/// Refuses the Peer asking where its Grant does not allow `capability`, which
/// what it asked takes beside its route's own: a route judges what is asked of
/// it past whether a Peer may ask it at all, as the Serving listener vouches
/// what the Peer may do (ADR-0106).
#[allow(clippy::result_large_err)]
pub(super) fn refuse_peer_lacking(
    state: &AppState,
    headers: &HeaderMap,
    capability: crate::protocol::PeerCapability,
) -> Result<(), Response> {
    match asking_peer(state, headers)? {
        Some(peer) if !peer.grant.allows(capability) => Err(super::error_response(
            StatusCode::FORBIDDEN,
            crate::protocol::SessionError::capability_required(capability),
        )),
        _ => Ok(()),
    }
}

/// The fingerprint of the Peer asking, as [`asking_peer`] tells it.
#[allow(clippy::result_large_err)]
pub(super) fn asking_fingerprint(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<String>, Response> {
    Ok(asking_peer(state, headers)?.map(|peer| peer.fingerprint))
}

/// The Peer whose Agents a request is made for, where it is one that may have
/// them act here; refused for anyone else, as a request to `what`. The Serving
/// listener lets no other Peer's through, and it is refused here all the same.
#[allow(clippy::result_large_err)]
fn peer_with_agents(
    state: &AppState,
    headers: &HeaderMap,
    what: &str,
) -> Result<ForwardedPeer, Response> {
    let peer = asking_peer(state, headers)?.ok_or_else(|| not_owning_peer(what))?;
    if !peer.grant.allows(PeerCapability::AgentsRemote) {
        return Err(capability_refusal(PeerCapability::AgentsRemote));
    }
    Ok(peer)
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

/// What a Peer's request is refused with that names, as one of its own
/// Sessions on the Peer, `named`: a Session of this Server's own, or one
/// it may not name so.
fn names_no_session_of_its_own(named: &str) -> Response {
    session_error_response(
        StatusCode::UNPROCESSABLE_ENTITY,
        SessionErrorCode::InvalidCommand,
        format!(
            "The {named} named is a session of this server's own, or one this request may not \
             name, so nothing was done."
        ),
    )
}

/// What a request carrying an Approval Posture of a kind this Server does
/// not know is refused with, where it carries one.
#[allow(clippy::result_large_err)]
fn posture_known(posture: Option<&InheritedApprovalPosture>) -> Result<(), Response> {
    match posture {
        Some(posture) if !posture.value.is_known() => Err(too_old_for_this()),
        _ => Ok(()),
    }
}

/// The Peer's request `act`, claimed for this arrival of it: answered with
/// what an arrival of it was answered already, or — while another arrival
/// is being answered — once that one is.
async fn claim(state: &AppState, act: PeerAct) -> Result<ActReservation, PeerAnswer> {
    loop {
        match state.sessions.claim_peer_act(act.clone()) {
            ActClaim::Answering(reservation) => return Ok(reservation),
            ActClaim::Answered(answer) => return Err(answer),
            ActClaim::Waiting(mut answering) => {
                let _ = answering.changed().await;
            }
        }
    }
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
    let peer = match peer_with_agents(&state, request.headers(), "spawn it") {
        Ok(peer) => peer,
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
    if let Err(response) = posture_known(spawn.spawner_posture.as_ref()) {
        return response;
    }
    // The Sessions above it are the Peer's, never this Server's, nor the
    // Subagent itself: a Report owed to one of them is told the Peer.
    if spawn.parent_session_id == spawn.session_id
        || spawn.root_session_id == spawn.session_id
        || state.sessions.names_a_session_here(spawn.parent_session_id)
        || state.sessions.names_a_session_here(spawn.root_session_id)
    {
        return names_no_session_of_its_own("parent or root session");
    }
    let reservation = match claim(
        &state,
        PeerAct::Spawn {
            peer: peer.fingerprint.clone(),
            session_id: spawn.session_id,
        },
    )
    .await
    {
        Ok(reservation) => reservation,
        Err(PeerAnswer::Spawn(answer)) => return Json(answer).into_response(),
        Err(PeerAnswer::Delegation(_)) => unreachable!("a spawn is answered as a spawn"),
    };
    let _in_use = match state.sessions.hydrate(spawn.session_id).await {
        Ok(in_use) => in_use,
        Err(error) => {
            tracing::warn!("Session hydration failed: {error}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let retried = match state.sessions.owning_peer(spawn.session_id) {
        Some(owner) if owner == peer.fingerprint => true,
        Some(_) => return not_owning_peer("spawn it"),
        None if state.sessions.names_a_session_here(spawn.session_id) => {
            return session_id_taken();
        }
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
                .worktree_for_peer_subagent(
                    &named,
                    name,
                    spawn
                        .spawner_posture
                        .as_ref()
                        .is_some_and(|posture| crate::sessions::runs_unrestricted(&posture.value)),
                )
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
        let spawned = state.providers.spawn_peer_owned_subagent(
            PeerSpawn {
                session_id: spawn.session_id,
                remote_parent: RemoteParent {
                    peer_fingerprint: peer.fingerprint.clone(),
                    peer_name: peer.name.clone(),
                    parent_session_id: spawn.parent_session_id,
                    root_session_id: spawn.root_session_id,
                    delegator_name: spawn.delegator_name.clone(),
                    subagent_name: None,
                    ancestor_depth: spawn.ancestor_depth,
                    origin_max_depth: spawn.origin_max_depth,
                    origin_max_concurrent: spawn.origin_max_concurrent,
                    forge: Box::new(spawn.spawner_forge),
                },
                // Only the user chooses a Mode, and no Agent spawns under one
                // (ADR-0093): the Peer's own Server leaves none in, and none
                // is taken from one that did.
                selection: state.model_catalog.without_mode(spawn.selection),
                name: spawn.name,
                description: spawn.description,
                location,
                spawner_posture: spawn.spawner_posture,
            },
            &spawn.delegation,
        );
        match spawned {
            Ok(turn_id) => turn_id,
            Err(PeerSpawnRefusal::Taken) => return session_id_taken(),
            Err(PeerSpawnRefusal::Capped(cap)) => {
                return spawn_refused(BrokeredSpawnRefusal::Capped(cap));
            }
            Err(PeerSpawnRefusal::Refused(words)) => {
                return spawn_refused(BrokeredSpawnRefusal::Refused(words));
            }
        }
    };
    // The Peer's Agents may have been stopped acting here while this was under
    // way, after what they own here was let go of.
    if forget_if_disallowed(&state, &peer.fingerprint).await {
        return capability_refusal(PeerCapability::AgentsRemote);
    }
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
    reservation.answer(PeerAnswer::Spawn(Box::new(answer.clone())));
    Json(answer).into_response()
}

/// The Worktree a Peer's spawn named, as it was found for it.
fn spawned_worktree(name: &str, found: &SubagentWorktree<'_>) -> SpawnedWorktree {
    SpawnedWorktree {
        name: name.to_owned(),
        directory: found.location.execution_directory.path.clone(),
        branch: found.branch.clone().unwrap_or_default(),
        outcome: found.outcome.into(),
        not_run: found.not_run.clone(),
    }
}

/// What a spawn naming a Session id a Session here already goes by, not one
/// the Peer asking owns, is refused with.
fn session_id_taken() -> Response {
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
/// `session_id` here; refused for anyone else, as a request to `what`. The
/// Subagent's tree is read into memory first, as it may not be after this
/// Server restarted or let it go unused, so it is answered as it stands
/// rather than as one gone.
#[allow(clippy::result_large_err)]
pub(super) async fn owner_asks(
    state: &AppState,
    headers: &HeaderMap,
    session_id: SessionId,
    what: &str,
) -> Result<ForwardedPeer, Response> {
    let peer = peer_with_agents(state, headers, what)?;
    if let Err(error) = state.sessions.prepare_subagent_tree(session_id).await {
        tracing::warn!("Session hydration failed: {error}");
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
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
    if let Err(response) = owner_asks(&state, &headers, session_id, "read how it stands").await {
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
    let peer = match owner_asks(&state, request.headers(), session_id, "send it work").await {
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
    let mode = match sent.delivery {
        BrokeredDelegationDelivery::Steer => DeliveryMode::Steer,
        BrokeredDelegationDelivery::Queue => DeliveryMode::Queue,
        BrokeredDelegationDelivery::Unknown => return too_old_for_this(),
    };
    if let Err(response) = posture_known(sent.spawner_posture.as_ref()) {
        return response;
    }
    let reservation = match claim(
        &state,
        PeerAct::Delegation {
            peer: peer.fingerprint.clone(),
            session_id,
            act: sent.act_id,
        },
    )
    .await
    {
        Ok(reservation) => reservation,
        Err(PeerAnswer::Delegation(answer)) => return Json(answer).into_response(),
        Err(PeerAnswer::Spawn(_)) => unreachable!("a Delegation is answered as a Delegation"),
    };
    match state.sessions.note_peer_delegator(
        sent.delegator_session_id,
        session_id,
        &peer.fingerprint,
        &peer.name,
        sent.delegator_name.clone(),
    ) {
        Ok(()) => {}
        Err(PeerDelegatorRefusal::NotItsOwn) => {
            return names_no_session_of_its_own("delegating session");
        }
        Err(PeerDelegatorRefusal::TooMany) => {
            return session_error_response(
                StatusCode::CONFLICT,
                SessionErrorCode::InvalidCommand,
                format!(
                    "At most {MAX_PEER_DELEGATORS_PER_SUBAGENT} sessions may delegate to one \
                     subagent, so the message was not delivered."
                ),
            );
        }
    }
    state
        .sessions
        .note_peer_concurrency(session_id, sent.origin_max_concurrent);
    // The posture its spawner holds now reaches it before anything it is
    // sent does, so a resume begins under it.
    adopt_spawners_posture(
        &state,
        session_id,
        sent.spawner_posture.clone(),
        sent.spawner_forge,
    )
    .await;
    let delivered = state
        .providers
        .send_to_brokered_subagent(
            sent.delegator_session_id,
            session_id,
            &sent.message,
            None,
            mode,
            Some(crate::sessions::DelegationSupervision::Peer(sent.act_id)),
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
    reservation.answer(PeerAnswer::Delegation(answer.clone()));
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
    )
    .await
    {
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
    if let Err(response) = posture_known(update.spawner_posture.as_ref()) {
        return response;
    }
    if adopt_spawners_posture(
        &state,
        session_id,
        update.spawner_posture,
        update.spawner_forge,
    )
    .await
    {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}
