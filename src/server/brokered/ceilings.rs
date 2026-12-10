//! Holding the remote brokered Subagents a Peer owns here to its Posture
//! Ceiling as that is lowered, and as they take up what their spawners hold
//! (ADR-0107).
//!
//! What each of them, and everything beneath it here, is to hold is brought
//! down at once, and told each Provider at work. One that takes it as it
//! works goes on. One that takes it only from its next Turn, or not at all,
//! is interrupted, for the Turn at work would otherwise go on past the
//! ceiling for as long as it cared to; what it is to hold stands, so the next
//! Delegation to it begins under that.
//!
//! A ceiling raised moves none of them: what is spawned, delegated or told
//! its spawner's posture after that is held to the ceiling it finds.

use futures_util::future::join_all;
use tokio::sync::broadcast;

use super::AppState;
use crate::protocol::{InheritedApprovalPosture, SessionId, SpawnerForgeReach};
use crate::sessions::{ApprovalPostureUpdate, InterruptSessionError};

/// Holds what each Peer whose ceiling `lowered` tells of owns here to it, as
/// each is told. Ends with the Server.
pub(in crate::server) async fn hold_to_lowered_ceilings(
    state: AppState,
    mut lowered: broadcast::Receiver<String>,
) {
    loop {
        let peer = match lowered.recv().await {
            Ok(peer) => Some(peer),
            // A telling missed may be any Peer's, so every one's is held.
            Err(broadcast::error::RecvError::Lagged(_)) => None,
            Err(broadcast::error::RecvError::Closed) => return,
        };
        let owned =
            move |_: SessionId, owner: &str| peer.as_deref().is_none_or(|peer| peer == owner);
        let updates = state.sessions.hold_to_ceilings(&owned);
        // Beside the next telling, since a Provider that does not answer is
        // waited on.
        let state = state.clone();
        tokio::spawn(async move { bring_down(&state, updates, &owned).await });
    }
}

/// Has the remote brokered Subagent `session_id`, and everything beneath it
/// here, take up what its spawner on its Peer holds now, `spawner`, as far as
/// that Peer's ceiling allows, before this answers: whether it did.
pub(super) async fn adopt_spawners_posture(
    state: &AppState,
    session_id: SessionId,
    spawner: Option<InheritedApprovalPosture>,
    forge: SpawnerForgeReach,
) -> bool {
    let Some(updates) = state
        .sessions
        .adopt_remote_parent_posture(session_id, spawner, forge)
    else {
        return false;
    };
    // Where the ceiling was lowered just ahead of this, what is sent the
    // Subagent next is not to join a Turn still running past it.
    bring_down(state, updates, &|head, _: &str| head == session_id).await;
    true
}

/// Tells each Provider actor owed one of `updates` of it, and then stops
/// what still works past its Peer's ceiling among the Subagents `which`
/// names and everything beneath them.
async fn bring_down(
    state: &AppState,
    updates: Vec<ApprovalPostureUpdate>,
    which: &(impl Fn(SessionId, &str) -> bool + Sync),
) {
    crate::server::apply_live_posture_updates(&state.providers, updates).await;
    let past = state.sessions.working_past_ceilings(which);
    join_all(past.into_iter().map(|session_id| async move {
        match state.providers.interrupt_session(session_id).await {
            Ok(_) => {
                tracing::info!(
                    %session_id,
                    "a remote brokered Subagent was interrupted, its Turn running past its Peer's \
                     Posture Ceiling"
                );
            }
            // It ended by itself, or with what stood above it.
            Err(
                InterruptSessionError::NothingToInterrupt | InterruptSessionError::SessionNotFound,
            ) => {}
            // The Turn fails with the interrupt, and its Provider is let go.
            Err(error) => tracing::warn!(
                %session_id,
                "a remote brokered Subagent running past its Peer's Posture Ceiling could not be \
                 interrupted: {error:?}"
            ),
        }
    }))
    .await;
}
