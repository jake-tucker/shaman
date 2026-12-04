//! Remote brokered Subagents a Peer owns here (ADR-0095): the Session a
//! paired Server spawns on this one, beneath one of its own Sessions, which
//! lives here as a Subagent's Session heading a tree of its own — its
//! `remote_parent` naming that Session and the Peer — with no parent here.
//!
//! The Peer's delegating Agent is no Session this Server holds, so it is
//! known here only by the Session it names on the Peer, which this Server
//! holds as a delegator it is told of rather than one it reads: what its
//! Delegations open and steer name it, what it is owed of the work they set
//! going is followed as any delegating Agent's is, and a Report a Session
//! here would be held is put on the Subagent's `brokered-events` stream for
//! the Peer to take instead (see `brokered_events`).
//!
//! The Peer's own caps on its tree travel with the spawn: this Server holds
//! the tree to the deeper and the busier of its own and the Peer's, counting
//! as deep as the Peer counts above it, and every tree it heads here for the
//! same tree there together (see [`SessionStoreState::peer_caps`]).

use std::collections::HashMap;

use crate::protocol::{
    ActId, AgentSelection, ApprovalPostureApplication, BrokerSettings, BrokeredStillRunning,
    BrokeredSubagentStatus, InheritedApprovalPosture, RemoteParent, SendBrokeredDelegationResponse,
    SessionApprovalPosture, SessionId, SessionTimestamp, SpawnBrokeredSubagentResponse, TurnStatus,
};
use crate::storage::WorkspaceProvenance;

use super::{
    BrokeredLocation, BrokeredReadError, BrokeredSpawnCap, DelegatingAgent, SessionStore,
    SessionStoreState, SpawnedBrokeredSubagent,
    posture::brokered_subagent_posture,
    subagents::{ChildSession, SpawnedUnder, SubagentRoute, subagent_title},
};
use crate::ansi::NormalizedText;

/// A remote brokered Subagent a Peer asked this Server to spawn, its
/// directory already read and its Agent Selection checked against this
/// Server's Model Catalog.
pub(crate) struct PeerSpawn {
    /// The Subagent's Session, as the Peer chose it ahead of asking.
    pub(crate) session_id: SessionId,
    pub(crate) remote_parent: RemoteParent,
    pub(crate) selection: AgentSelection,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) delegation: NormalizedText,
    pub(crate) location: BrokeredLocation,
    pub(crate) spawner_posture: Option<InheritedApprovalPosture>,
}

/// Why a Peer's spawn was refused, nothing of it made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PeerSpawnError {
    /// A Session here already goes by the id the Peer chose, and is not one
    /// that Peer owns.
    Taken,
    /// The spawn would pass a cap the Peer's Broker or this Server's puts on
    /// brokered Subagents.
    Capped(BrokeredSpawnCap),
}

/// A Session on a Peer that delegates to a remote brokered Subagent here, as
/// that Peer named it: by the name its Agent goes by, where it gave one, and
/// the name this Server knows the Peer by.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PeerDelegator {
    pub(crate) name: Option<String>,
    pub(crate) peer_name: String,
}

/// The caps a tree a Peer heads here is held to, beside this Server's own,
/// as that Peer said them as it spawned the Subagent heading it, and every
/// tree here headed for the same tree on the Peer.
pub(super) struct PeerCaps {
    /// How many Sessions stand above the Subagent heading the tree, on the
    /// Peer.
    pub(super) ancestor_depth: u32,
    pub(super) max_depth: u32,
    pub(super) max_concurrent: u32,
    pub(super) heads: Vec<SessionId>,
}

/// Every Peer's delegating Agents this Server has been told of, by the
/// Session each names on its Peer. Held in memory alone: a Peer names its
/// delegator again with each Delegation it sends.
pub(super) type PeerDelegators = HashMap<SessionId, PeerDelegator>;

impl SessionStore {
    /// Spawns the remote brokered Subagent `spawn` asks for, beneath the
    /// Session on the Peer its `remote_parent` names: a Session of its own
    /// on the Agent Selection the Peer chose, in the directory read for it,
    /// titled from its description or name, and opened with the Turn its
    /// Delegation heads, under the Approval Posture ADR-0036's table derives
    /// for its Provider from the spawner's. It heads a tree of its own here,
    /// listed nowhere (ADR-0095).
    ///
    /// Refused where a Session already goes by its id — the caller answers
    /// a retry of a spawn the same Peer already made before asking — and
    /// where it would pass a cap of the Peer's or of this Server's on how
    /// deep the Peer's tree stands or how many brokered Subagents work in it
    /// at once. Nothing here reaches a Provider.
    pub(crate) fn spawn_peer_owned_subagent(
        &self,
        spawn: PeerSpawn,
    ) -> Result<SpawnedBrokeredSubagent, PeerSpawnError> {
        let settings = self.settings.borrow().settings.clone();
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.sessions.contains_key(&spawn.session_id)
            || state.unreadable_sessions.contains_key(&spawn.session_id)
            || state.is_deferred(spawn.session_id)
        {
            return Err(PeerSpawnError::Taken);
        }
        if let Some(cap) = state.peer_spawn_cap(&spawn.remote_parent, &settings.broker) {
            return Err(PeerSpawnError::Capped(cap));
        }
        let mut location = spawn.location;
        self.enter_workspace(
            &mut state,
            &location.workspace.id,
            Some(&location.workspace),
            WorkspaceProvenance::Session,
        );
        let inherited = self
            .retire_superseded(
                &mut state,
                &location.workspace,
                Some(&location.execution_directory.path),
                None,
            )
            .then(|| location.workspace.id.clone());
        state.dress_workspace(&mut location.workspace);
        let approval_posture = brokered_subagent_posture(
            spawn.spawner_posture.map(spawners_posture),
            &spawn.selection.provider,
            state.setting_posture(&spawn.selection.provider, &settings),
        );
        let remote_parent = spawn.remote_parent;
        state.note_peer_delegator(
            remote_parent.parent_session_id,
            PeerDelegator {
                name: remote_parent.delegator_name.clone(),
                peer_name: remote_parent.peer_name.clone(),
            },
        );
        let delegator = state.delegating_agent_of_peer(remote_parent.parent_session_id);
        let spawned = state.open_subagent_session(
            &self.storage,
            spawn.session_id,
            SpawnedUnder::Peer(remote_parent),
            ChildSession {
                title: subagent_title(&spawn.name, &spawn.description),
                selection: Some(spawn.selection),
                approval_posture,
                delegation: Some(spawn.delegation),
                route: SubagentRoute::Brokered,
                location: Some(location),
            },
        );
        drop(state);
        if let Some(workspace) = inherited {
            self.regroup_workspace(&workspace);
        }
        Ok(SpawnedBrokeredSubagent {
            session_id: spawned.session_id,
            turn_id: spawned.turn_id,
            delegator,
        })
    }

    /// The fingerprint of the Peer owning `session_id`, where it is a remote
    /// brokered Subagent a Peer spawned here; `None` for any other Session,
    /// and for one not held.
    pub(crate) fn owning_peer(&self, session_id: SessionId) -> Option<String> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .owning_peer(session_id)
    }

    /// Every remote brokered Subagent the Peer `peer` owns here, history read
    /// or not: a restored Session's summary names its Peer from startup.
    pub(crate) fn owned_by_peer(&self, peer: &str) -> Vec<SessionId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .sessions
            .iter()
            .filter(|(_, record)| {
                record
                    .snapshot
                    .session
                    .remote_parent
                    .as_ref()
                    .is_some_and(|parent| parent.peer_fingerprint == peer)
            })
            .map(|(session_id, _)| *session_id)
            .collect()
    }

    /// Notes that the Session `session_id` names on a Peer delegates to a
    /// remote brokered Subagent here, as `delegator` names it, so the
    /// Delegations it sends are its own and what it is owed of them reaches
    /// it.
    pub(crate) fn note_peer_delegator(&self, session_id: SessionId, delegator: PeerDelegator) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .note_peer_delegator(session_id, delegator);
    }

    /// Holds the remote brokered Subagent `session_id` to `max_concurrent`
    /// brokered Subagents working at once in its Peer's tree, as that Peer
    /// allows now, from its next resume on.
    pub(crate) fn note_peer_concurrency(&self, session_id: SessionId, max_concurrent: u32) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return;
        };
        for parent in [
            record.snapshot.session.remote_parent.as_mut(),
            record.summary.session.remote_parent.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            parent.origin_max_concurrent = max_concurrent;
        }
    }

    /// What `POST /v1/sessions/{session_id}/delegations` answered for the
    /// Delegation a Peer named `act`, where this process answered it, so a
    /// retry of it is answered alike and delivered no second time.
    pub(crate) fn peer_delegation_answer(
        &self,
        act: ActId,
    ) -> Option<SendBrokeredDelegationResponse> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_delegation_answers
            .get(&act)
            .cloned()
    }

    /// Keeps what a Peer's Delegation `act` was answered; see
    /// [`Self::peer_delegation_answer`].
    pub(crate) fn keep_peer_delegation_answer(
        &self,
        act: ActId,
        answer: SendBrokeredDelegationResponse,
    ) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_delegation_answers
            .insert(act, answer);
    }

    /// The fingerprint of the Peer heading the tree `session_id` stands in,
    /// where a Peer heads it here; see
    /// [`SessionStoreState::owning_peer_of_tree`].
    pub(crate) fn owning_peer_of_tree(&self, session_id: SessionId) -> Option<String> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .owning_peer_of_tree(session_id)
    }

    /// What `POST /v1/brokered-subagents` answered for the spawn of
    /// `session_id`, where this process answered it, so a retry of it is
    /// answered alike.
    pub(crate) fn peer_spawn_answer(
        &self,
        session_id: SessionId,
    ) -> Option<SpawnBrokeredSubagentResponse> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_spawn_answers
            .get(&session_id)
            .cloned()
    }

    /// Keeps what `POST /v1/brokered-subagents` answered for a spawn, for a
    /// retry of it; see [`Self::peer_spawn_answer`].
    pub(crate) fn keep_peer_spawn_answer(&self, answer: SpawnBrokeredSubagentResponse) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_spawn_answers
            .insert(answer.session_id, answer);
    }
}

impl SessionStore {
    /// How the remote brokered Subagent `session_id` a Peer owns here
    /// stands, as its owning Peer reads it: its latest stretch of work, what
    /// of the work the Peer delegated still runs, and what its entry in the
    /// Peer's tree says of it. `None` for any Session no Peer owns here.
    pub(crate) fn peer_owned_reading(
        &self,
        session_id: SessionId,
    ) -> Option<crate::protocol::BrokeredSubagentReading> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_owned_reading(session_id, SessionTimestamp::now())
    }
}

/// The posture a Peer's spawner holds, as a Session's posture reads: applied,
/// since how far its own Server has delivered it is that Server's affair.
fn spawners_posture(posture: InheritedApprovalPosture) -> SessionApprovalPosture {
    SessionApprovalPosture {
        value: posture.value,
        pinned: posture.pinned,
        application: ApprovalPostureApplication::Applied,
    }
}

impl SessionStoreState {
    /// Lets go of what was held beside each of `deleted` as a remote brokered
    /// Subagent, now its Session is gone.
    pub(super) fn forget_peer_owned(&mut self, deleted: &[SessionId]) {
        for session_id in deleted {
            self.peer_spawn_answers.remove(session_id);
        }
    }

    /// [`SessionStore::peer_owned_reading`], under the store's lock, at
    /// `now`.
    pub(super) fn peer_owned_reading(
        &self,
        session_id: SessionId,
        now: SessionTimestamp,
    ) -> Option<crate::protocol::BrokeredSubagentReading> {
        self.owning_peer(session_id)?;
        if self.is_deferred(session_id) {
            return None;
        }
        // No Session here delegates to it, so it is read for every Agent of
        // the Peer's that did, as one reading none of its own work would.
        let reading = self.brokered_subagent_reading(session_id, session_id, now);
        let tree = self.read_subagent_tree(session_id)?.top_level;
        let queued_delegations = self.sessions.get(&session_id)?.snapshot.queued_delegations;
        Some(crate::protocol::BrokeredSubagentReading {
            status: match reading.status {
                TurnStatus::Active => BrokeredSubagentStatus::Working,
                TurnStatus::Completed => BrokeredSubagentStatus::Completed,
                TurnStatus::Failed => BrokeredSubagentStatus::Failed,
                TurnStatus::Interrupted => BrokeredSubagentStatus::Stopped,
                TurnStatus::Unknown => BrokeredSubagentStatus::Unknown,
            },
            duration_ms: reading.duration_ms,
            message: reading.message,
            error: reading.error,
            still_running: BrokeredStillRunning {
                subagents: reading.still_running.subagents.len(),
                watches: reading.still_running.watches.len(),
                queued_delegations: reading.still_running.queued_delegations,
                continuation: reading.still_running.moving,
            },
            owes_more: reading.owes_more,
            model: tree.model,
            title: tree.title,
            worked_ms: tree.worked_ms,
            working_since: tree.own_working_since,
            monitoring_since: tree.monitoring_since,
            needs_intervention: tree.needs_intervention,
            waiting: tree.waiting,
            queued_delegations,
            workspace_path: tree.workspace_path,
            workspace_icon: tree.workspace_icon,
        })
    }

    /// The fingerprint of the Peer heading the tree `session_id` stands in,
    /// where a Peer heads it here: the Peer owning the remote brokered
    /// Subagent at its top.
    pub(super) fn owning_peer_of_tree(&self, session_id: SessionId) -> Option<String> {
        self.owning_peer(self.top_level_of(session_id)?)
    }

    /// [`SessionStore::owning_peer`], under the store's lock.
    pub(super) fn owning_peer(&self, session_id: SessionId) -> Option<String> {
        self.sessions
            .get(&session_id)
            .and_then(|record| record.snapshot.session.remote_parent.as_ref())
            .map(|parent| parent.peer_fingerprint.clone())
    }

    /// [`SessionStore::note_peer_delegator`], under the store's lock.
    pub(super) fn note_peer_delegator(&mut self, session_id: SessionId, delegator: PeerDelegator) {
        self.peer_delegators.insert(session_id, delegator);
    }

    /// The Peer's delegating Agent `session_id` names, where it is one this
    /// Server has been told of and no Session of its own.
    pub(super) fn peer_delegator(&self, session_id: SessionId) -> Option<&PeerDelegator> {
        if self.sessions.contains_key(&session_id) {
            return None;
        }
        self.peer_delegators.get(&session_id)
    }

    /// The Agent of the Peer's Session `session_id`, as a Delegation it sends
    /// names it.
    fn delegating_agent_of_peer(&self, session_id: SessionId) -> DelegatingAgent {
        let delegator = self.peer_delegators.get(&session_id);
        DelegatingAgent::Peer {
            name: delegator.and_then(|delegator| delegator.name.clone()),
            peer: delegator
                .map(|delegator| delegator.peer_name.clone())
                .unwrap_or_default(),
        }
    }

    /// The Delegator a Delegation `session_id` sends names, as
    /// [`super::subagents::delegator`] names one held here, or by the name
    /// the Peer gave its delegating Agent.
    pub(super) fn delegator_of(&self, session_id: SessionId) -> crate::protocol::Delegator {
        let mut named = super::subagents::delegator(&self.sessions, session_id);
        if named.name.is_none()
            && let Some(peer) = self.peer_delegator(session_id)
        {
            named.name.clone_from(&peer.name);
        }
        named
    }

    /// Whether the Peer's delegating Agent `caller` may reach `subagent`,
    /// where `caller` is one: only a remote brokered Subagent a Peer owns
    /// here, the route asked through having held it to its owning Peer. `None`
    /// for a caller that is a Session held here, which reaches as any does.
    pub(super) fn peer_reach(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Option<Result<(), BrokeredReadError>> {
        self.peer_delegator(caller)?;
        Some(match self.sessions.get(&subagent) {
            None => Err(BrokeredReadError::NoSuchSession),
            Some(record)
                if record.snapshot.session.remote_parent.is_some()
                    && record.is_brokered_subagent()
                    && !self.is_deferred(subagent) =>
            {
                Ok(())
            }
            Some(_) => Err(BrokeredReadError::NotBrokeredBeneathCaller),
        })
    }

    /// The caps of the Peer whose tree `session_id` stands in, where a Peer
    /// heads it here: as deep as the Peer counts above the Subagent heading
    /// it, the Peer's own caps, and every tree here headed for the same tree
    /// on the Peer, which its concurrency cap counts together.
    pub(super) fn peer_caps(&self, session_id: SessionId) -> Option<PeerCaps> {
        let (_, head) = self.ancestors(session_id).last()?;
        let parent = head.snapshot.session.remote_parent.as_ref()?;
        Some(PeerCaps {
            ancestor_depth: parent.ancestor_depth,
            max_depth: parent.origin_max_depth,
            max_concurrent: parent.origin_max_concurrent,
            heads: self.peer_tree_heads(&parent.peer_fingerprint, parent.root_session_id),
        })
    }

    /// Every remote brokered Subagent the Peer `peer` spawned here for its
    /// tree `root`.
    fn peer_tree_heads(&self, peer: &str, root: SessionId) -> Vec<SessionId> {
        self.sessions
            .iter()
            .filter(|(_, record)| {
                record
                    .snapshot
                    .session
                    .remote_parent
                    .as_ref()
                    .is_some_and(|parent| {
                        parent.peer_fingerprint == peer && parent.root_session_id == root
                    })
            })
            .map(|(session_id, _)| *session_id)
            .collect()
    }

    /// The cap a Peer's spawn beneath `parent` would pass, read against this
    /// Server's Broker Settings `broker` and the Peer's own caps: one placing
    /// the Subagent deeper than either allows, or one made while as many
    /// brokered Subagents as the lower of the two allows already work in the
    /// Peer's tree here.
    fn peer_spawn_cap(
        &self,
        parent: &RemoteParent,
        broker: &BrokerSettings,
    ) -> Option<BrokeredSpawnCap> {
        let depth = parent.ancestor_depth.saturating_add(1);
        let max_depth = broker.max_depth.min(parent.origin_max_depth);
        if depth > max_depth {
            return Some(BrokeredSpawnCap::Depth { max_depth, depth });
        }
        let max_concurrent_subagents = broker
            .max_concurrent_subagents
            .min(parent.origin_max_concurrent);
        let working =
            self.peer_tree_heads(&parent.peer_fingerprint, parent.root_session_id)
                .into_iter()
                .flat_map(|head| std::iter::once(head).chain(self.actor_owners_beneath(head)))
                .filter(|session_id| {
                    self.sessions.get(session_id).is_some_and(|record| {
                        record.is_brokered_subagent()
                            && record.snapshot.turns.last().is_some_and(|turn| {
                                turn.status == crate::protocol::TurnStatus::Active
                            })
                    })
                })
                .count();
        let working = u32::try_from(working).unwrap_or(u32::MAX);
        (working >= max_concurrent_subagents).then_some(BrokeredSpawnCap::Concurrency {
            max_concurrent_subagents,
            working,
        })
    }
}
