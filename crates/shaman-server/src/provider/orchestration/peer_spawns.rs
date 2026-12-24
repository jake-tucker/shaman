//! Remote brokered Subagents a Peer spawns here (ADR-0095): the store opens
//! the Subagent's Session beneath the Peer's, and its own Provider actor
//! starts beside it and delivers the Delegation as its first Turn's input,
//! exactly as a local spawn's does.

use super::{
    BrokeredSpawnRefusal, ProviderCommand, ProviderOrchestrator, delegated_prompt,
    fail_delegated_turn,
};
use crate::protocol::TurnId;
use crate::sessions::{PeerSpawn, PeerSpawnRefusal};

impl ProviderOrchestrator {
    /// Spawns the remote brokered Subagent `spawn` asks for beneath the
    /// Peer's Session its `remote_parent` names, delegated `delegation`, and
    /// answers its first Turn: the store opens its Session (see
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
        mut spawn: PeerSpawn,
        delegation: &str,
    ) -> Result<TurnId, PeerSpawnRefusal> {
        let (runtime, delegation) =
            self.spawnable_on(&spawn.selection, delegation)
                .map_err(|refusal| match refusal {
                    BrokeredSpawnRefusal::Capped(cap) => PeerSpawnRefusal::Capped(cap),
                    BrokeredSpawnRefusal::Refused(words) => PeerSpawnRefusal::Refused(words),
                })?;
        let delivered = delegation.content.clone();
        spawn.name = crate::ansi::normalize_provider_text(&spawn.name);
        spawn.description = crate::ansi::normalize_provider_text(&spawn.description);
        let spawned = self.sessions.spawn_peer_owned_subagent(spawn, delegation)?;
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
