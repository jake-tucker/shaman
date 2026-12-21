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

use std::collections::{HashMap, HashSet, VecDeque};

use tokio::sync::watch;

use crate::protocol::{
    ActId, AgentSelection, BrokerSettings, BrokeredStillRunning, BrokeredSubagentStatus,
    InheritedApprovalPosture, RemoteParent, SendBrokeredDelegationResponse, SessionId,
    SessionTimestamp, SpawnBrokeredSubagentResponse, TurnStatus,
};
use crate::storage::WorkspaceProvenance;

use super::{
    BrokeredLocation, BrokeredReadError, BrokeredSpawnCap, DelegatingAgent, SessionStore,
    SessionStoreState, SpawnedBrokeredSubagent,
    posture::{brokered_subagent_posture, peer_spawners_posture},
    subagents::{ChildSession, SpawnedUnder, SubagentRoute, subagent_title},
};
use crate::ansi::NormalizedText;

/// How many Sessions on its Peer may delegate to one remote brokered
/// Subagent here: more than any tree on a Peer delegates from, so a Peer
/// naming more is refused rather than held.
pub(crate) const MAX_PEER_DELEGATORS_PER_SUBAGENT: usize = 64;

/// How many answers to Peers' spawns and Delegations are kept for their
/// retries, the oldest let go first.
const KEPT_PEER_ANSWERS: usize = 1024;

/// A remote brokered Subagent a Peer asked this Server to spawn, its
/// directory already read: everything its spawn fixes but its Delegation,
/// which whoever spawns it checks and normalizes.
pub(crate) struct PeerSpawn {
    /// The Subagent's Session, as the Peer chose it ahead of asking.
    pub(crate) session_id: SessionId,
    pub(crate) remote_parent: RemoteParent,
    pub(crate) selection: AgentSelection,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) location: BrokeredLocation,
    pub(crate) spawner_posture: Option<InheritedApprovalPosture>,
}

/// Why a Peer's spawn was refused, nothing of it made.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PeerSpawnRefusal {
    /// A Session here already goes by the id the Peer chose, and is not one
    /// that Peer owns.
    Taken,
    /// The spawn would pass a cap the Peer's Broker or this Server's puts on
    /// brokered Subagents.
    Capped(BrokeredSpawnCap),
    /// Any other reason, already in words the Peer's delegating Agent reads.
    Refused(String),
}

/// A Session on a Peer that delegates to remote brokered Subagents here, as
/// that Peer named it: by the name its Agent goes by, where it gave one, the
/// Peer by its fingerprint and the name this Server knows it by, and the
/// Subagents here it delegates to, which hold it for as long as any stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PeerDelegator {
    pub(crate) name: Option<String>,
    pub(crate) peer: String,
    pub(crate) peer_name: String,
    subagents: HashSet<SessionId>,
}

/// Why a Peer may not name a Session of its own as delegating here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PeerDelegatorRefusal {
    /// The id it named is a Session's here, or another Peer's delegator's,
    /// so it names nothing of its own.
    NotItsOwn,
    /// The Subagent already has as many of the Peer's Sessions delegating to
    /// it as [`MAX_PEER_DELEGATORS_PER_SUBAGENT`] allows.
    TooMany,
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

/// A request a Peer made of a remote brokered Subagent here that a retry of
/// it is answered alike for, delivering nothing twice: by the Peer, and the
/// Subagent it spawned or the Delegation it named.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum PeerAct {
    Spawn {
        peer: String,
        session_id: SessionId,
    },
    Delegation {
        peer: String,
        session_id: SessionId,
        act: ActId,
    },
}

impl PeerAct {
    fn session_id(&self) -> SessionId {
        match self {
            Self::Spawn { session_id, .. } | Self::Delegation { session_id, .. } => *session_id,
        }
    }
}

/// What a Peer's request was answered.
#[derive(Clone, Debug)]
pub(crate) enum PeerAnswer {
    Spawn(Box<SpawnBrokeredSubagentResponse>),
    Delegation(SendBrokeredDelegationResponse),
}

/// Where a Peer's request stands among those already made.
enum ActStanding {
    /// Being answered now, by a request whose reservation this is the
    /// other end of: dropped as that request is answered or given up.
    Answering(watch::Sender<()>),
    Answered(PeerAnswer),
}

/// Every request of a Peer's being answered, or answered and kept for a
/// retry, and the order those answered were kept in.
#[derive(Default)]
pub(super) struct PeerActs {
    standing: HashMap<PeerAct, ActStanding>,
    kept: VecDeque<PeerAct>,
}

/// How a Peer's request stands as it arrives.
pub(crate) enum ActClaim {
    /// It is this request's to answer, by this reservation.
    Answering(ActReservation),
    /// It was answered already, as this.
    Answered(PeerAnswer),
    /// Another arrival of it is being answered now; this changes once that
    /// one has been answered or given up, for this one to be claimed again.
    Waiting(watch::Receiver<()>),
}

/// The one request of a Peer's answering it: kept with its answer once
/// [`Self::answer`]ed, and let go of — for a retry to answer afresh — if
/// dropped unanswered, as a refused or abandoned one is.
pub(crate) struct ActReservation {
    store: SessionStore,
    act: Option<PeerAct>,
}

impl ActReservation {
    /// Keeps `answer` for the request, for its retries.
    pub(crate) fn answer(mut self, answer: PeerAnswer) {
        if let Some(act) = self.act.take() {
            self.store
                .state
                .lock()
                .expect("Session store lock is not poisoned")
                .peer_acts
                .keep(act, answer);
        }
    }
}

impl Drop for ActReservation {
    fn drop(&mut self) {
        if let Some(act) = self.act.take() {
            self.store
                .state
                .lock()
                .expect("Session store lock is not poisoned")
                .peer_acts
                .standing
                .remove(&act);
        }
    }
}

impl PeerActs {
    fn keep(&mut self, act: PeerAct, answer: PeerAnswer) {
        self.standing
            .insert(act.clone(), ActStanding::Answered(answer));
        self.kept.push_back(act);
        while self.kept.len() > KEPT_PEER_ANSWERS {
            if let Some(oldest) = self.kept.pop_front() {
                self.standing.remove(&oldest);
            }
        }
    }

    /// Lets go of every request made of each of `deleted`.
    fn forget(&mut self, deleted: &[SessionId]) {
        self.standing
            .retain(|act, _| !deleted.contains(&act.session_id()));
        self.kept.retain(|act| !deleted.contains(&act.session_id()));
    }

    pub(super) fn shrink_sparse(&mut self) {
        super::shrink_sparse_map(&mut self.standing);
        super::shrink_sparse_deque(&mut self.kept);
    }
}

impl SessionStore {
    /// Claims the Peer's request `act` for the request arriving now, unless
    /// it was answered already or another arrival of it is being answered:
    /// so a request a Peer retries, however the arrivals race, is delivered
    /// once and answered alike each time. Only what this process answered
    /// is known, so a retry arriving after a restart is answered afresh.
    pub(crate) fn claim_peer_act(&self, act: PeerAct) -> ActClaim {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        match state.peer_acts.standing.get(&act) {
            Some(ActStanding::Answered(answer)) => ActClaim::Answered(answer.clone()),
            Some(ActStanding::Answering(answering)) => ActClaim::Waiting(answering.subscribe()),
            None => {
                state
                    .peer_acts
                    .standing
                    .insert(act.clone(), ActStanding::Answering(watch::channel(()).0));
                ActClaim::Answering(ActReservation {
                    store: self.clone(),
                    act: Some(act),
                })
            }
        }
    }

    /// Waits while the Peer `peer`'s spawn of `session_id` is being
    /// answered, so whatever that Peer asks of the Subagent next — deleting
    /// one it gave up on as its answer was lost — finds it spawned or not
    /// spawned at all, never halfway (ADR-0095).
    pub(crate) async fn peer_spawn_settled(&self, peer: &str, session_id: SessionId) {
        let act = PeerAct::Spawn {
            peer: peer.to_owned(),
            session_id,
        };
        loop {
            let mut answering = {
                let state = self
                    .state
                    .lock()
                    .expect("Session store lock is not poisoned");
                match state.peer_acts.standing.get(&act) {
                    Some(ActStanding::Answering(answering)) => answering.subscribe(),
                    _ => return,
                }
            };
            let _ = answering.changed().await;
        }
    }

    /// Spawns the remote brokered Subagent `spawn` asks for, beneath the
    /// Session on the Peer its `remote_parent` names, opened with
    /// `delegation`: a Session of its own on the Agent Selection the Peer
    /// chose, in the directory read for it, titled from its description or
    /// name, and opened with the Turn its Delegation heads, under the
    /// Approval Posture ADR-0036's table derives for its Provider from the
    /// spawner's, held to the Peer's ceiling (ADR-0107). It heads a tree of
    /// its own here, listed nowhere (ADR-0095).
    ///
    /// Refused where a Session already goes by its id — the caller answers
    /// a retry of a spawn the same Peer already made before asking — and
    /// where it would pass a cap of the Peer's or of this Server's on how
    /// deep the Peer's tree stands or how many brokered Subagents work in it
    /// at once. Nothing here reaches a Provider.
    pub(crate) fn spawn_peer_owned_subagent(
        &self,
        spawn: PeerSpawn,
        delegation: NormalizedText,
    ) -> Result<SpawnedBrokeredSubagent, PeerSpawnRefusal> {
        let settings = self.settings.borrow().settings.clone();
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.names_a_session_here(spawn.session_id) {
            return Err(PeerSpawnRefusal::Taken);
        }
        if let Some(cap) = state.peer_spawn_cap(&spawn.remote_parent, &settings.broker) {
            return Err(PeerSpawnRefusal::Capped(cap));
        }
        let mut remote_parent = spawn.remote_parent;
        // It keeps the name the Peer's Delegation gave it, which names it where it is opened apart from its row there.
        remote_parent.subagent_name =
            Some(spawn.name.trim().to_owned()).filter(|name| !name.is_empty());
        state
            .note_peer_delegator(
                remote_parent.parent_session_id,
                spawn.session_id,
                &remote_parent.peer_fingerprint,
                &remote_parent.peer_name,
                remote_parent.delegator_name.clone(),
            )
            .map_err(|_| PeerSpawnRefusal::Taken)?;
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
            spawn.spawner_posture.map(peer_spawners_posture),
            &spawn.selection.provider,
            state.setting_posture(&spawn.selection.provider, &settings),
            Some(state.ceiling_of(&remote_parent.peer_fingerprint)),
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
                delegation: Some(delegation),
                route: SubagentRoute::Brokered,
                location: Some(location),
            },
        );
        state.publish_inbound_work();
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

    /// Whether `session_id` names a Session this Server holds, its history
    /// read or not: one a Peer may not name as its own.
    pub(crate) fn names_a_session_here(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .names_a_session_here(session_id)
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

    /// Every remote brokered Subagent a Peer owns here, history read or not —
    /// a restored Session's summary names its Peer from startup, and one
    /// that cannot be read names it where its row does — beside the
    /// fingerprint of the Peer owning it.
    pub(crate) fn peer_owned(&self) -> Vec<(SessionId, String)> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .sessions
            .iter()
            .filter_map(|(session_id, record)| {
                let parent = record.snapshot.session.remote_parent.as_ref()?;
                Some((*session_id, parent.peer_fingerprint.clone()))
            })
            .chain(
                state
                    .unreadable_sessions
                    .iter()
                    .filter_map(|(session_id, unreadable)| {
                        Some((*session_id, unreadable.peer_fingerprint.clone()?))
                    }),
            )
            .collect()
    }

    pub(crate) fn inbound_work(
        &self,
    ) -> tokio::sync::watch::Receiver<Vec<crate::protocol::InboundWork>> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let receiver = state.inbound_work.subscribe();
        state.publish_inbound_work();
        receiver
    }

    /// Keep a concurrent spawn or deletion on one side of the removal.
    pub(crate) fn with_inbound_work<T>(
        &self,
        f: impl FnOnce(Vec<crate::protocol::InboundWork>) -> T,
    ) -> T {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        f(state.inbound_work_snapshot())
    }

    /// Notes that the Session `delegator` names on the Peer `peer` — known
    /// here as `peer_name` — delegates to the remote brokered Subagent
    /// `subagent`, as `name` names its Agent, so the Delegations it sends are
    /// its own and what it is owed of them reaches it. Refused where
    /// `delegator` names a Session of this Server's own or another Peer's
    /// delegator, and where the Subagent has as many delegating as it may.
    pub(crate) fn note_peer_delegator(
        &self,
        delegator: SessionId,
        subagent: SessionId,
        peer: &str,
        peer_name: &str,
        name: Option<String>,
    ) -> Result<(), PeerDelegatorRefusal> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .note_peer_delegator(delegator, subagent, peer, peer_name, name)
    }

    /// Holds every remote brokered Subagent the Peer heading `session_id`'s
    /// tree spawned here for the same tree there to `max_concurrent`
    /// brokered Subagents working at once, as that Peer allows now, from
    /// their next resume on; kept with each.
    pub(crate) fn note_peer_concurrency(&self, session_id: SessionId, max_concurrent: u32) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(caps) = state.peer_caps(session_id) else {
            return;
        };
        for head in caps.heads {
            let Some(record) = state.sessions.get_mut(&head) else {
                continue;
            };
            let mut moved = false;
            if let Some(parent) = record.snapshot.session.remote_parent.as_mut() {
                moved |= parent.origin_max_concurrent != max_concurrent;
                parent.origin_max_concurrent = max_concurrent;
            }
            if moved {
                record.unsaved.note_summary();
            }
        }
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

impl SessionStoreState {
    fn inbound_work_snapshot(&self) -> Vec<crate::protocol::InboundWork> {
        use crate::protocol::InboundWork;
        let mut work = self
            .sessions
            .iter()
            .filter_map(|(id, r)| {
                let parent = r.snapshot.session.remote_parent.as_ref()?;
                Some(InboundWork {
                    session: *id,
                    owner: parent.peer_fingerprint.clone(),
                    name: parent.subagent_name.clone().unwrap_or_default(),
                })
            })
            .chain(self.unreadable_sessions.iter().filter_map(|(id, r)| {
                Some(InboundWork {
                    session: *id,
                    owner: r.peer_fingerprint.clone()?,
                    name: String::new(),
                })
            }))
            .collect::<Vec<_>>();
        work.sort_by_cached_key(|w| w.session.to_string());
        work
    }
    fn publish_inbound_work(&self) {
        if self.inbound_work.receiver_count() > 0 {
            let work = self.inbound_work_snapshot();
            self.inbound_work.send_if_modified(|old| {
                if *old == work {
                    false
                } else {
                    *old = work;
                    true
                }
            });
        }
    }
    /// Lets go of what was held beside each of `deleted` as a remote brokered
    /// Subagent, now its Session is gone: what its Peer's requests of it were
    /// answered, and its Peer's delegators it alone held.
    pub(super) fn forget_peer_owned(&mut self, deleted: &[SessionId]) {
        self.publish_inbound_work();
        self.peer_acts.forget(deleted);
        self.peer_delegators.retain(|_, delegator| {
            delegator
                .subagents
                .retain(|subagent| !deleted.contains(subagent));
            !delegator.subagents.is_empty()
        });
    }

    /// [`SessionStore::names_a_session_here`], under the store's lock.
    pub(super) fn names_a_session_here(&self, session_id: SessionId) -> bool {
        self.sessions.contains_key(&session_id)
            || self.unreadable_sessions.contains_key(&session_id)
            || self.is_deferred(session_id)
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
            progress: self.progress(session_id),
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

    /// [`SessionStore::owning_peer`], under the store's lock: as its
    /// Session names its Peer, or — one that cannot be read — as its row
    /// does.
    pub(super) fn owning_peer(&self, session_id: SessionId) -> Option<String> {
        match self.sessions.get(&session_id) {
            Some(record) => record
                .snapshot
                .session
                .remote_parent
                .as_ref()
                .map(|parent| parent.peer_fingerprint.clone()),
            None => self
                .unreadable_sessions
                .get(&session_id)
                .and_then(|unreadable| unreadable.peer_fingerprint.clone()),
        }
    }

    /// [`SessionStore::note_peer_delegator`], under the store's lock.
    pub(super) fn note_peer_delegator(
        &mut self,
        delegator: SessionId,
        subagent: SessionId,
        peer: &str,
        peer_name: &str,
        name: Option<String>,
    ) -> Result<(), PeerDelegatorRefusal> {
        if delegator == subagent || self.names_a_session_here(delegator) {
            return Err(PeerDelegatorRefusal::NotItsOwn);
        }
        if let Some(held) = self.peer_delegators.get(&delegator)
            && held.peer != peer
        {
            return Err(PeerDelegatorRefusal::NotItsOwn);
        }
        let delegating = self
            .peer_delegators
            .values()
            .filter(|held| held.subagents.contains(&subagent))
            .count();
        let held = self
            .peer_delegators
            .entry(delegator)
            .or_insert_with(|| PeerDelegator {
                name: None,
                peer: peer.to_owned(),
                peer_name: peer_name.to_owned(),
                subagents: HashSet::new(),
            });
        if !held.subagents.contains(&subagent) {
            if delegating >= MAX_PEER_DELEGATORS_PER_SUBAGENT {
                if held.subagents.is_empty() {
                    self.peer_delegators.remove(&delegator);
                }
                return Err(PeerDelegatorRefusal::TooMany);
            }
            held.subagents.insert(subagent);
        }
        held.name = name;
        peer_name.clone_into(&mut held.peer_name);
        Ok(())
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
    /// where `caller` is one: only a remote brokered Subagent of the same
    /// Peer's here that it was noted delegating to. `None` for a caller that
    /// is a Session held here, which reaches as any does.
    pub(super) fn peer_reach(
        &self,
        caller: SessionId,
        subagent: SessionId,
    ) -> Option<Result<(), BrokeredReadError>> {
        let delegator = self.peer_delegator(caller)?;
        Some(match self.sessions.get(&subagent) {
            None => Err(BrokeredReadError::NoSuchSession),
            Some(record)
                if record
                    .snapshot
                    .session
                    .remote_parent
                    .as_ref()
                    .is_some_and(|parent| parent.peer_fingerprint == delegator.peer)
                    && delegator.subagents.contains(&subagent)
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

    /// Every Session owning a Provider actor in the trees `heads` head here:
    /// each head, and every owner beneath it.
    pub(super) fn owners_headed_by(&self, heads: &[SessionId]) -> Vec<SessionId> {
        heads
            .iter()
            .flat_map(|head| std::iter::once(*head).chain(self.actor_owners_beneath(*head)))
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
        let heads = self.peer_tree_heads(&parent.peer_fingerprint, parent.root_session_id);
        self.concurrency_cap_among(
            self.owners_headed_by(&heads),
            None,
            broker
                .max_concurrent_subagents
                .min(parent.origin_max_concurrent),
        )
    }
}
