//! What this Server holds for a Peer whose Pairing ends — revoked by this
//! Server's user, or withdrawn by the Peer — or that may have Agents act here
//! no longer (ADR-0106), let go of (ADR-0095): every
//! remote brokered Subagent the Peer owned here is stopped and deleted with
//! its tree, so none is left working, or lying on this Server's disk, with
//! no Peer to follow, delegate to or delete it.
//!
//! Each such Peer is told of as that comes, and its Subagents
//! deleted then. Nothing that tells it is relied on alone: as the Server
//! starts, as a telling is missed, and a while after a deletion fails, every
//! Subagent whose Peer may own none here is deleted.

use tokio::sync::broadcast;

use super::AppState;
use crate::protocol::SessionId;

/// Stops and deletes every remote brokered Subagent each Peer whose Pairing
/// ends here owns, and everything beneath each, beginning with those of
/// Peers already gone as the Server starts. Ends with the Server.
pub(in crate::server) async fn forget_gone_peers(
    state: AppState,
    mut gone: broadcast::Receiver<String>,
) {
    let retry = state.timings.orphaned_subagent_retry;
    let mut retry_at =
        (!forget_peers_disallowed(&state).await).then(|| tokio::time::Instant::now() + retry);
    loop {
        let retrying = async {
            match retry_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let forgotten = tokio::select! {
            told = gone.recv() => match told {
                Ok(peer) => forget(&state, |owner| owner == peer).await,
                // A telling missed is a Peer gone unforgotten: every one that
                // may own nothing here is.
                Err(broadcast::error::RecvError::Lagged(_)) => forget_peers_disallowed(&state).await,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            () = retrying => forget_peers_disallowed(&state).await,
        };
        retry_at = match (forgotten, retry_at) {
            (true, _) => None,
            (false, Some(at)) if at > tokio::time::Instant::now() => Some(at),
            (false, _) => Some(tokio::time::Instant::now() + retry),
        };
    }
}

/// Deletes every remote brokered Subagent owned by a Peer that may own none
/// here, answering whether each was: one this Server no longer serves, or
/// whose Agents may no longer act here.
async fn forget_peers_disallowed(state: &AppState) -> bool {
    let allowed = state.serving.peers_with_agents();
    forget(state, |owner| !allowed.contains(owner)).await
}

/// Deletes every remote brokered Subagent the Peer `peer` owns here, where it
/// may own none, answering whether it may not: what a spawn under way as that
/// came may have made after the rest were let go of.
pub(super) async fn forget_if_disallowed(state: &AppState, peer: &str) -> bool {
    let disallowed = !state.serving.peers_with_agents().contains(peer);
    if disallowed {
        forget(state, |owner| owner == peer).await;
    }
    disallowed
}

/// Deletes every remote brokered Subagent owned by a Peer `gone` says has
/// gone, with its tree, closing what works there and leaving its Managed
/// Worktrees to the ordinary Reclaim; answers whether each was deleted.
async fn forget(state: &AppState, gone: impl Fn(&str) -> bool) -> bool {
    let doomed = state
        .sessions
        .peer_owned()
        .into_iter()
        .filter(|(_, owner)| gone(owner))
        .collect::<Vec<(SessionId, String)>>();
    let mut forgotten = true;
    for (session_id, owner) in doomed {
        match state.sessions.delete_owned_by_peer(session_id, &owner) {
            Ok(deleted) => crate::server::settle_deletion(state, deleted).await,
            // Deleted meanwhile, by its Peer or a sweep before this one.
            Err(crate::sessions::DeleteSessionError::SessionNotFound) => {}
            Err(error) => {
                forgotten = false;
                tracing::warn!(
                    %session_id,
                    "a remote brokered Subagent whose Peer's Pairing ended was not deleted, and \
                     will be tried again: {error:?}"
                );
            }
        }
    }
    forgotten
}
