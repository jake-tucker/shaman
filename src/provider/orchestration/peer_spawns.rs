//! Remote brokered Subagents a Peer spawns here (ADR-0095): the store opens
//! the Subagent's Session beneath the Peer's, and its own Provider actor
//! starts beside it and delivers the Delegation as its first Turn's input,
//! exactly as a local spawn's does.

use super::{
    BrokeredSpawnRefusal, ProviderCommand, ProviderOrchestrator, delegated_prompt,
    fail_delegated_turn,
};
use crate::protocol::{AgentSelection, InheritedApprovalPosture, RemoteParent, SessionId, TurnId};
use crate::sessions::{BrokeredLocation, PeerSpawn, PeerSpawnError};

/// What a Peer asks this Server to spawn, its directory already read here.
pub(crate) struct PeerSpawnRequest {
    pub(crate) session_id: SessionId,
    pub(crate) remote_parent: RemoteParent,
    pub(crate) selection: AgentSelection,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) delegation: String,
    pub(crate) location: BrokeredLocation,
    pub(crate) spawner_posture: Option<InheritedApprovalPosture>,
}

/// Why a Peer's spawn was refused, nothing of it made.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PeerSpawnRefusal {
    /// A Session here already goes by the id the Peer chose, and is not one
    /// that Peer owns.
    Taken,
    /// As a local spawn is refused: a cap, or in words the Peer passes on.
    Refused(BrokeredSpawnRefusal),
}

impl ProviderOrchestrator {
    /// Spawns the remote brokered Subagent `request` asks for beneath the
    /// Peer's Session its `remote_parent` names, and answers its first Turn:
    /// the store opens its Session (see
    /// [`crate::sessions::SessionStore::spawn_peer_owned_subagent`]) and its
    /// own Provider actor starts and delivers the Delegation. Whatever
    /// becomes of it after that, its Provider failing to start included,
    /// settles its Turn rather than the answer.
    ///
    /// Refused as a local spawn is, for a Provider this Server does not host
    /// or the user has turned off, an empty Delegation and a cap it would
    /// pass, and for a Session id already taken.
    pub(crate) fn spawn_peer_owned_subagent(
        &self,
        request: PeerSpawnRequest,
    ) -> Result<TurnId, PeerSpawnRefusal> {
        let (runtime, delegation) = self
            .spawnable_on(&request.selection, &request.delegation)
            .map_err(PeerSpawnRefusal::Refused)?;
        let delivered = delegation.content.clone();
        let spawned = self
            .sessions
            .spawn_peer_owned_subagent(PeerSpawn {
                session_id: request.session_id,
                remote_parent: request.remote_parent,
                selection: request.selection,
                name: crate::ansi::normalize_provider_text(&request.name),
                description: crate::ansi::normalize_provider_text(&request.description),
                delegation,
                location: request.location,
                spawner_posture: request.spawner_posture,
            })
            .map_err(|error| match error {
                PeerSpawnError::Taken => PeerSpawnRefusal::Taken,
                PeerSpawnError::Capped(cap) => {
                    PeerSpawnRefusal::Refused(BrokeredSpawnRefusal::Capped(cap))
                }
            })?;
        let input = delegated_prompt(&spawned.delegator, &delivered);
        let started = self
            .get_or_spawn_actor_commands(spawned.session_id, runtime)
            .and_then(|commands| {
                commands
                    .send(ProviderCommand::StartDelegation {
                        turn_id: spawned.turn_id,
                        input,
                    })
                    .map_err(|_| anyhow::anyhow!("the Subagent's Provider actor stopped"))
            });
        if let Err(error) = started {
            let _ = fail_delegated_turn(
                &self.sessions,
                &self.updates,
                spawned.session_id,
                spawned.turn_id,
                format!("Provider startup failed: {error}"),
            );
        }
        Ok(spawned.turn_id)
    }
}
