//! Delegations queued behind a brokered Subagent's work (ADR 0035): what a
//! delegating Agent sent with `send_to_subagent`'s `delivery: "queue"` while
//! the Subagent was working, to begin as a resume of its own — a fresh Turn
//! and a fresh row in that Agent's Transcript — once the work ahead of it has
//! settled, in the order the Delegations reached the Subagent.
//!
//! The Subagent's own actor decides that a Delegation queues and begins each
//! one as the work ahead of it settles; the queue itself is held here, beside
//! the Subagent's Session, because what it holds is read and ended where the
//! store follows that work: a queued Delegation is more of the work its Agent
//! is owed Reports of, so a wait on the Subagent waits across it and the
//! Report of the stretch ahead says it begins next; and it is dropped as the
//! stretch ahead of it fails or is stopped, which the Report of that stretch
//! tells. Its length is told to readers of the Subagent's Session and of the
//! tree it stands in.
//!
//! A queued Delegation is dropped, never begun, when:
//!
//! - a stop reaches the Subagent's work: its own, or one carried down from a
//!   Session above it. The Agent whose own stop it is — the delegating
//!   Agent's `stop_subagent` — and every Agent the stop interrupted too —
//!   the stopped Session's and those beneath it — are told nothing of what
//!   they queued; any other that queued one is told, by the Report of the
//!   stretch the stop settles or by a Report of its own;
//! - the stretch ahead of it fails, which the Report of that stretch tells
//!   the Agent that queued it — or a Report of its own, where that Agent is
//!   owed none of the stretch;
//! - its turn comes and it cannot begin — its Provider turned off, the
//!   concurrency cap reached, storage refusing it — after the stretch ahead
//!   was already reported, which a failed Report of its own tells, so the
//!   Agent that queued it is never left waiting on it;
//! - Shaman stops. The queue is never stored, so a restart drops it whole and
//!   tells no one: what was queued is unknowable afterwards, and the Report
//!   the restart's repair gives of the stretch ahead counts nothing behind it.

use std::collections::VecDeque;

use crate::ansi::NormalizedText;
use crate::protocol::{ActId, SessionChange, SessionId, TurnId, TurnStatus};
use crate::provider::SubagentReport;
use crate::storage::StorageSink;

use super::{
    BrokeredReadError, BrokeredSpawnCap, InterruptSessionError, InterruptTarget, SessionStore,
    SessionStoreState,
    brokered::{BrokeredResumeError, ResumedBrokeredSubagent},
    projection::active_turn_id,
    subagent_reports::DelegatingSession,
};

/// The server that delegated work owns its countdown. A peer uses
/// its act ID to apply the override when the queued work starts there.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DelegationSupervision {
    Peer(ActId),
    Interval(u64),
}

impl DelegationSupervision {
    pub(crate) fn interval(self) -> Option<u64> {
        match self {
            Self::Interval(seconds) => Some(seconds),
            Self::Peer(_) => None,
        }
    }
}

/// One Delegation queued behind a brokered Subagent's work: the Session whose
/// Agent sent it, what it asks, that Agent's few words on it for the row its
/// resume adds, where it gave any, and when it reached the Subagent among
/// every Delegation sent it, which orders it against those its actor holds.
#[derive(Debug)]
struct QueuedDelegation {
    caller: SessionId,
    text: NormalizedText,
    summary: Option<String>,
    arrived: u64,
    context: Option<DelegationSupervision>,
}

/// Why queued Delegations were dropped before they began, as the Agent that
/// queued them is told it.
#[derive(Clone, Debug, Eq, PartialEq)]
enum DropCause {
    /// The stretch ahead of them failed.
    Failed,
    /// A stop not that Agent's own reached the Subagent's work.
    Stopped,
    /// Their turn came, and none could begin, for this reason.
    Unbegun(String),
}

impl DropCause {
    /// What a Report standing alone for the dropped Delegations says they
    /// failed with.
    fn words(&self) -> &str {
        match self {
            Self::Failed => {
                "The work the subagent was doing when they were queued failed before they could \
                 begin."
            }
            Self::Stopped => "The subagent was stopped before they could begin.",
            Self::Unbegun(reason) => reason,
        }
    }
}

/// Delegations one Agent queued that were dropped, which it is yet to be told
/// of.
#[derive(Debug)]
struct Dropped {
    caller: SessionId,
    count: usize,
    cause: DropCause,
}

/// The Delegations queued behind a brokered Subagent's work, oldest first,
/// and those dropped that their Agents are yet to be told of. Held in memory
/// alone: a restart drops what was queued, and tells no one.
#[derive(Debug, Default)]
pub(super) struct DelegationQueue {
    queued: VecDeque<QueuedDelegation>,
    dropped: Vec<Dropped>,
}

impl DelegationQueue {
    /// Whether anything is queued, or owed the telling of its drop.
    pub(super) fn holds_anything(&self) -> bool {
        !self.queued.is_empty() || !self.dropped.is_empty()
    }

    /// How many Delegations sent by any of `delegators` are queued.
    pub(super) fn queued_by(&self, delegators: &[DelegatingSession]) -> usize {
        self.queued
            .iter()
            .filter(|queued| delegators.contains(&DelegatingSession(queued.caller)))
            .count()
    }

    /// The Sessions whose Agents queued what is queued, oldest first.
    pub(super) fn callers(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.queued.iter().map(|queued| queued.caller)
    }

    /// Notes that `caller` is owed the telling of one more of its queued
    /// Delegations dropped for `cause`.
    fn owe_telling(&mut self, caller: SessionId, cause: DropCause) {
        match self
            .dropped
            .iter_mut()
            .find(|dropped| dropped.caller == caller)
        {
            Some(dropped) => dropped.count += 1,
            None => self.dropped.push(Dropped {
                caller,
                count: 1,
                cause,
            }),
        }
    }

    /// Drops everything queued, owing each Agent that queued any the telling
    /// of it, for `cause`.
    fn drop_all(&mut self, cause: &DropCause) {
        for queued in std::mem::take(&mut self.queued) {
            self.owe_telling(queued.caller, cause.clone());
        }
    }

    /// How many dropped Delegations `caller` queued that it is owed the
    /// telling of, taken now that a Report it is given tells it.
    fn take_dropped(&mut self, caller: SessionId) -> usize {
        let Some(index) = self
            .dropped
            .iter()
            .position(|dropped| dropped.caller == caller)
        else {
            return 0;
        };
        self.dropped.remove(index).count
    }
}

/// A queued Delegation begun as a resume of its brokered Subagent: the resume,
/// and what the Delegation says, as its Provider is to be sent it.
pub(crate) struct QueuedResume {
    pub(crate) resumed: ResumedBrokeredSubagent,
    pub(crate) delegation: String,
}

/// What a stop took off the queues of the Sessions it reached that had a
/// Turn at work, whose settling tells what was dropped: kept by whoever
/// stops, so a stop that fails puts back what it took.
#[must_use = "a stop that fails puts back what it took"]
pub(crate) struct StoppedQueues {
    taken: Vec<TakenQueue>,
}

/// The queue a stop took from `session_id` while `turn` worked there, and
/// whom it owed the telling of it.
struct TakenQueue {
    session_id: SessionId,
    turn: TurnId,
    queued: Vec<QueuedDelegation>,
    told: Vec<SessionId>,
}

impl SessionStore {
    /// Queues the Delegation `text` the Agent of `caller` sent the brokered
    /// Subagent `subagent` — with `summary`, its few words on it for the row
    /// its resume adds, and `arrived`, when it reached the Subagent — behind
    /// the work the Subagent is doing, to begin as a resume of its own once
    /// that work has settled. The Subagent's actor asks, having found it
    /// working; nothing here reaches a Provider, and no row stands yet.
    ///
    /// Refused only for a Subagent out of `caller`'s reach: whether the
    /// resume may begin — its Provider on, room under the concurrency cap —
    /// is asked once its turn comes, since either may change meanwhile.
    pub(crate) fn queue_delegation(
        &self,
        subagent: SessionId,
        caller: SessionId,
        text: NormalizedText,
        summary: Option<String>,
        arrived: u64,
        context: Option<DelegationSupervision>,
    ) -> Result<(), BrokeredReadError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.reach_brokered_subagent(caller, subagent)?;
        let record = state
            .sessions
            .get_mut(&subagent)
            .ok_or(BrokeredReadError::NoSuchSession)?;
        record
            .live_mut()
            .queued_delegations
            .queued
            .push_back(QueuedDelegation {
                caller,
                text,
                summary,
                arrived,
                context,
            });
        state.announce_queued_delegations(&self.storage, subagent);
        Ok(())
    }

    /// When the first Delegation queued behind the brokered Subagent
    /// `subagent`'s work reached it, where any is queued: its actor begins it
    /// once that work has settled, ahead of any Delegation it holds that
    /// reached the Subagent later.
    pub(crate) fn first_queued_delegation(&self, subagent: SessionId) -> Option<u64> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&subagent)?
            .live()?
            .queued_delegations
            .queued
            .front()
            .map(|queued| queued.arrived)
    }

    /// Begins the first Delegation queued behind the brokered Subagent
    /// `subagent`'s work as a resume — its Turn and its row, as
    /// [`Self::resume_brokered_subagent`] begins one — taking it off the queue
    /// in the same moment, so nothing reads the Subagent as owing nothing
    /// between the two.
    ///
    /// One whose Agent may no longer reach the Subagent is dropped and the
    /// next tried: only a caller the store no longer holds is out of reach,
    /// the tree's shape being fixed, so no one is left to tell. Where the
    /// resume cannot begin for any other reason — the concurrency cap, or
    /// storage — every queued Delegation is dropped, and each Agent that
    /// queued any is told why in a failed Report of its own (see
    /// [`Self::drop_unbegun_delegations`]). `None` with nothing begun.
    pub(crate) fn resume_queued_delegation(&self, subagent: SessionId) -> Option<QueuedResume> {
        let settings = self.settings.borrow().settings.clone();
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        loop {
            let caller = state
                .sessions
                .get(&subagent)?
                .live()?
                .queued_delegations
                .queued
                .front()?
                .caller;
            let refusal = match state.resume_refusal(caller, subagent, &settings.broker) {
                Ok(()) => {
                    let queued = state
                        .sessions
                        .get_mut(&subagent)?
                        .live
                        .as_deref_mut()?
                        .queued_delegations
                        .queued
                        .pop_front()?;
                    state.announce_queued_delegations(&self.storage, subagent);
                    let delegation = queued.text.content.clone();
                    match state.open_resume(
                        &self.storage,
                        caller,
                        subagent,
                        queued.text.clone(),
                        queued.summary.clone(),
                    ) {
                        Ok(resumed) => {
                            state.set_interval(
                                caller,
                                subagent,
                                queued.context.and_then(DelegationSupervision::interval),
                            );
                            if let Some(DelegationSupervision::Peer(act)) = queued.context {
                                state.tell_delegation_started(subagent, act, resumed.turn_id);
                            }
                            return Some(QueuedResume {
                                resumed,
                                delegation,
                            });
                        }
                        Err(refusal) => {
                            // Dropped with the rest, and told as they are.
                            state
                                .sessions
                                .get_mut(&subagent)?
                                .live_mut()
                                .queued_delegations
                                .queued
                                .push_front(queued);
                            refusal
                        }
                    }
                }
                Err(BrokeredResumeError::Unreachable(_)) => {
                    if let Some(live) = state.sessions.get_mut(&subagent)?.live.as_deref_mut() {
                        live.queued_delegations.queued.pop_front();
                    }
                    state.announce_queued_delegations(&self.storage, subagent);
                    continue;
                }
                Err(refusal) => refusal,
            };
            state.drop_unbegun(&self.storage, subagent, unbegun_reason(&refusal));
            return None;
        }
    }

    /// Drops every Delegation queued behind the brokered Subagent
    /// `subagent`'s work, their turn having come and none able to begin for
    /// `reason` — true of every one of them, whichever Agent queued it —
    /// after the stretch ahead of them was already reported: each Agent that
    /// queued any is given a failed Report of its own saying so, so none
    /// waits on them.
    pub(crate) fn drop_unbegun_delegations(&self, subagent: SessionId, reason: &str) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .drop_unbegun(&self.storage, subagent, reason.to_owned());
    }

    /// Forgets every Delegation queued behind the brokered Subagent
    /// `subagent`'s work, telling no one, as Shaman stops: the queue is lost
    /// with the process, as a restart loses it.
    pub(crate) fn forget_queued_delegations(&self, subagent: SessionId) {
        if let Some(record) = self
            .state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get_mut(&subagent)
        {
            if let Some(live) = record.live.as_deref_mut() {
                live.queued_delegations = Default::default();
            }
        }
    }

    /// Reads what an interrupt of `session_id` stops, as
    /// `SessionStoreState::interrupt_or_withdraw` does — the stop of the Agent of `by`,
    /// where an Agent's `stop_subagent` asks it, and otherwise the user's or
    /// a Session's above — and, in the same moment, drops the Delegations
    /// queued behind the work it stops: `session_id`'s own, and those beneath
    /// it where the stop reaches their work. What a Session whose Turn works
    /// queued is told as that Turn settles, by its Report or by one of its
    /// own; what one with nothing at work queued is told now.
    ///
    /// Read and dropped under one lock, so a Turn the stop finds working is
    /// still to settle — and to tell what was dropped behind it — and nothing
    /// queued begins behind a stop the reading has made.
    pub(crate) fn interrupt_dropping_queues(
        &self,
        session_id: SessionId,
        by: Option<SessionId>,
    ) -> (
        Result<InterruptTarget, InterruptSessionError>,
        StoppedQueues,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let target = state.interrupt_or_withdraw(&self.storage, session_id);
        let reached = match &target {
            Ok(InterruptTarget::WithdrewPrompt(_) | InterruptTarget::WithdrewSteers) => Vec::new(),
            Ok(
                InterruptTarget::Turn(_) | InterruptTarget::Subagents | InterruptTarget::Subagent,
            ) => {
                let mut reached = vec![session_id];
                reached.extend(
                    state
                        .actor_owners_beneath(session_id)
                        .into_iter()
                        .filter(|owner| *owner != session_id),
                );
                reached
            }
            // Nothing at work is stopped, but nothing queued begins behind a
            // stop either.
            Ok(InterruptTarget::Watches) | Err(_) => vec![session_id],
        };
        let interrupted = state.subtree(session_id);
        let silenced = |caller: SessionId| by == Some(caller) || interrupted.contains(&caller);
        let mut taken = Vec::new();
        for stopped in reached {
            taken.extend(state.drop_for_stop(&self.storage, stopped, &silenced));
        }
        (target, StoppedQueues { taken })
    }

    /// Puts back what `stopped` took, its stop having failed: each queue
    /// whose Turn still works as it did, ahead of anything queued since, and
    /// owing the telling of none of it.
    pub(crate) fn restore_stopped_queues(&self, stopped: StoppedQueues) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        for taken in stopped.taken {
            let Some(record) = state.sessions.get_mut(&taken.session_id) else {
                continue;
            };
            if active_turn_id(&record.snapshot).ok().flatten() != Some(taken.turn) {
                // Settled since, and what was dropped told with it.
                continue;
            }
            let Some(live) = record.live.as_deref_mut() else {
                continue;
            };
            let queue = &mut live.queued_delegations;
            for caller in taken.told {
                if let Some(index) = queue
                    .dropped
                    .iter()
                    .position(|dropped| dropped.caller == caller)
                {
                    queue.dropped[index].count -= 1;
                    if queue.dropped[index].count == 0 {
                        queue.dropped.remove(index);
                    }
                }
            }
            for queued in taken.queued.into_iter().rev() {
                queue.queued.push_front(queued);
            }
            state.announce_queued_delegations(&self.storage, taken.session_id);
        }
    }
}

impl SessionStoreState {
    /// Drops everything queued behind `session_id`'s work as a stop reaches
    /// it, owing the telling of each Delegation to the Agent that queued it
    /// unless `silenced` says that Agent's own stop, or one it stood under,
    /// dropped it. With a Turn at work, its settling tells, and what was taken
    /// is answered so a failed stop can put it back; with none, the telling is
    /// given now.
    fn drop_for_stop(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        silenced: &impl Fn(SessionId) -> bool,
    ) -> Option<TakenQueue> {
        let record = self.sessions.get_mut(&session_id)?;
        let turn = active_turn_id(&record.snapshot).ok().flatten();
        let live = record.live.as_deref_mut()?;
        if live.queued_delegations.queued.is_empty() {
            return None;
        }
        let queued = std::mem::take(&mut live.queued_delegations.queued);
        let mut told = Vec::new();
        for delegation in &queued {
            if !silenced(delegation.caller) {
                live.queued_delegations
                    .owe_telling(delegation.caller, DropCause::Stopped);
                told.push(delegation.caller);
            }
        }
        self.announce_queued_delegations(storage, session_id);
        match turn {
            Some(turn) => Some(TakenQueue {
                session_id,
                turn,
                queued: queued.into(),
                told,
            }),
            None => {
                self.tell_dropped_delegations(session_id);
                None
            }
        }
    }

    /// [`SessionStore::drop_unbegun_delegations`], under the store's lock.
    fn drop_unbegun(&mut self, storage: &StorageSink, subagent: SessionId, reason: String) {
        let Some(record) = self.sessions.get_mut(&subagent) else {
            return;
        };
        if let Some(live) = record.live.as_deref_mut() {
            live.queued_delegations
                .drop_all(&DropCause::Unbegun(reason));
        }
        self.announce_queued_delegations(storage, subagent);
        self.tell_dropped_delegations(subagent);
    }

    /// Drops what is queued behind the work of the brokered Subagent
    /// `session_id` as a Turn among `settling` settles failed or stopped:
    /// what was to follow it does not begin after work that went wrong, or
    /// that someone stopped. A stop drops the queue as it is read (see
    /// [`SessionStore::interrupt_dropping_queues`]), so what is left here
    /// for a stopped Turn was queued while the stop reached its Provider, and
    /// is told, since whose stop it was is no longer known. The Reports of
    /// the stretch settling tell the rest (see
    /// [`Self::fold_dropped_delegations`]).
    pub(super) fn drop_delegations_behind_settled(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        settling: &[TurnId],
    ) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if record
            .live()
            .is_none_or(|live| live.queued_delegations.queued.is_empty())
        {
            return;
        }
        let cause = record
            .snapshot
            .turns
            .iter()
            .filter(|turn| settling.contains(&turn.id))
            .find_map(|turn| match turn.status {
                TurnStatus::Failed => Some(DropCause::Failed),
                TurnStatus::Interrupted => Some(DropCause::Stopped),
                _ => None,
            });
        let Some(cause) = cause else {
            return;
        };
        record.live_mut().queued_delegations.drop_all(&cause);
        self.announce_queued_delegations(storage, session_id);
    }

    /// `report`, telling besides how many of the Delegations its recipient
    /// `delegating` queued behind `subagent`'s work were dropped before they
    /// began, where any were that it is yet to be told of.
    pub(super) fn fold_dropped_delegations(
        &mut self,
        subagent: SessionId,
        delegating: DelegatingSession,
        report: SubagentReport,
    ) -> SubagentReport {
        let dropped = self.sessions.get_mut(&subagent).map_or(0, |record| {
            record
                .live
                .as_deref_mut()
                .map_or(0, |live| live.queued_delegations.take_dropped(delegating.0))
        });
        if dropped == 0 {
            return report;
        }
        report.dropping_queued(dropped)
    }

    /// Tells each Agent still owed the telling of Delegations it queued
    /// behind `subagent`'s work that were dropped — none of whose Reports
    /// has told it — in a failed Report of its own.
    pub(super) fn tell_dropped_delegations(&mut self, subagent: SessionId) {
        let Some(record) = self.sessions.get_mut(&subagent) else {
            return;
        };
        let Some(live) = record.live.as_deref_mut() else {
            return;
        };
        let dropped = std::mem::take(&mut live.queued_delegations.dropped);
        for dropped in dropped {
            let report = SubagentReport::queued_delegations_dropped(
                subagent,
                self.subagent_name(dropped.caller, subagent),
                dropped.count,
                dropped.cause.words(),
            );
            self.hold_or_tell_report(dropped.caller, None, report.into());
        }
    }

    /// Tells the readers of `session_id` — and of the tree it stands in —
    /// how many Delegations are queued behind its work, where that moved.
    fn announce_queued_delegations(&mut self, storage: &StorageSink, session_id: SessionId) {
        let Some(record) = self.sessions.get(&session_id) else {
            return;
        };
        let queued_delegations = record
            .live()
            .map_or(0, |live| live.queued_delegations.queued.len());
        if record.snapshot.queued_delegations == queued_delegations {
            return;
        }
        if let Err(error) = self.commit(
            storage,
            session_id,
            vec![SessionChange::QueuedDelegationsChanged { queued_delegations }],
        ) {
            tracing::warn!(
                %session_id,
                "how many Delegations are queued was not told: {error:#}"
            );
        }
    }
}

/// Why queued Delegations could not begin when their turn came, in words the
/// Agents that queued them read in the Reports telling them so: none of these
/// is particular to one Agent, so each is told the same.
fn unbegun_reason(refusal: &BrokeredResumeError) -> String {
    match refusal {
        BrokeredResumeError::Capped(BrokeredSpawnCap::Concurrency {
            max_concurrent_subagents,
            working,
        }) => format!(
            "Shaman's Broker lets at most {max_concurrent_subagents} brokered subagents work at \
             once beneath a top-level session (`broker.maxConcurrentSubagents`), and {working} \
             were working when the first of them was to begin."
        ),
        BrokeredResumeError::Capped(BrokeredSpawnCap::Depth { max_depth, .. }) => format!(
            "Shaman's Broker lets subagents stand at most {max_depth} sessions deep \
             (`broker.maxDepth`)."
        ),
        BrokeredResumeError::Storage(message) => {
            format!("Shaman could not resume the subagent: {message}.")
        }
        // Dropped on its own as it is met, never with the rest.
        BrokeredResumeError::Unreachable(_) => {
            "The subagent is no longer one you may reach through the broker.".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ansi::NormalizedText;
    use crate::protocol::{
        AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId, PromptId,
        ProviderId, SessionId, TurnId, TurnStatus,
    };
    use crate::provider::{Report, SubagentReportOutcome, SubagentStretch};
    use crate::sessions::{
        BrokeredSpawn, DeliveredTurnStatus, InterruptTarget, ProviderTurnOutcome, SessionStore,
        StoreOutcome, TrailingCommandOutput,
    };
    use crate::storage::{StorageRepository, StorageWriter};

    /// What the tests below queue.
    fn text(content: &str) -> NormalizedText {
        NormalizedText {
            content: content.to_owned(),
            truncated: false,
        }
    }

    /// A store holding a top-level Session at work and the brokered Subagent
    /// it spawned, whose first Turn works: the store's writer, the store, the
    /// Session, the Subagent and its Turn, and the directories they hold.
    async fn working_subagent() -> (
        StorageWriter,
        SessionStore,
        SessionId,
        SessionId,
        TurnId,
        [tempfile::TempDir; 2],
    ) {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(data_dir.path()).await.unwrap();
        let (writer, storage) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), storage, Vec::new(), Default::default());
        let StoreOutcome::Created(caller) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Plan the work".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("a fresh Prompt creates a Session");
        };
        let caller_id = caller.session.id;
        store
            .deliver_prompt(
                caller_id,
                caller.prompts[0].id,
                None,
                DeliveredTurnStatus::Active,
            )
            .unwrap();
        let child = store
            .spawn_brokered_subagent(
                caller_id,
                BrokeredSpawn {
                    selection: AgentSelection {
                        provider: ProviderId::new("codex"),
                        model: ModelId::new("gpt-5.5"),
                        options: Vec::new(),
                    },
                    name: "Researcher".to_owned(),
                    description: "Survey the seams".to_owned(),
                    delegation: text("Survey the seams."),
                    location: None,
                },
            )
            .unwrap();
        (
            writer,
            store,
            caller_id,
            child.session_id,
            child.turn_id,
            [data_dir, workspace],
        )
    }

    fn completes(store: &SessionStore, child: SessionId, turn_id: TurnId) {
        store
            .finish_provider_turn(
                child,
                turn_id,
                ProviderTurnOutcome::Completed {
                    trailing_output: TrailingCommandOutput::new(),
                },
            )
            .unwrap();
    }

    /// Between the stretch ahead settling and the queued Delegation's own
    /// stretch beginning, the actor has yet to begin it; a wait reading the
    /// Subagent then must not find the work done.
    #[tokio::test]
    async fn a_queued_delegation_keeps_more_owed_until_its_own_stretch_has_settled() {
        let (writer, store, caller, child, turn_id, _dirs) = working_subagent().await;
        store
            .queue_delegation(child, caller, text("Now the tests."), None, 0, None)
            .unwrap();
        assert_eq!(store.snapshot(child).unwrap().queued_delegations, 1);

        completes(&store, child, turn_id);
        let reading = store.read_brokered_subagent(caller, child).unwrap();
        assert_eq!(reading.status, TurnStatus::Completed);
        assert!(reading.owes_more, "the queued Delegation is owed still");
        assert_eq!(reading.still_running.queued_delegations, 1);
        assert_eq!(
            store.owing_brokered_children(caller).unwrap(),
            [child],
            "a wait naming no Subagent waits on it too"
        );
        let reports = store.take_held_reports(caller);
        let [Report::Subagent(report)] = reports.as_slice() else {
            panic!("one Subagent Report: {reports:?}");
        };
        assert_eq!(report.left_running.queued_delegations, 1);

        let resumed = store
            .resume_queued_delegation(child)
            .expect("one is queued");
        assert_eq!(resumed.delegation, "Now the tests.");
        assert_eq!(store.snapshot(child).unwrap().queued_delegations, 0);
        assert!(store.resume_queued_delegation(child).is_none());
        assert!(
            store
                .read_brokered_subagent(caller, child)
                .unwrap()
                .owes_more
        );

        completes(&store, child, resumed.resumed.turn_id);
        assert!(
            !store
                .read_brokered_subagent(caller, child)
                .unwrap()
                .owes_more,
            "nothing is owed once the queued stretch has settled"
        );

        writer.shutdown().await.unwrap();
    }

    /// Another Agent's queued Delegation is its own work, owed to it alone.
    #[tokio::test]
    async fn a_delegation_queued_by_another_agent_is_owed_to_that_agent_alone() {
        let (writer, store, caller, child, turn_id, _dirs) = working_subagent().await;
        // Queued as an Agent above the caller's would queue one, which this
        // store has no Session for.
        store
            .state
            .lock()
            .unwrap()
            .sessions
            .get_mut(&child)
            .unwrap()
            .live_mut()
            .queued_delegations
            .queued
            .push_back(super::QueuedDelegation {
                caller: SessionId::new(),
                text: text("Something else."),
                summary: None,
                arrived: 0,
                context: None,
            });
        completes(&store, child, turn_id);
        let reading = store.read_brokered_subagent(caller, child).unwrap();
        assert_eq!(reading.still_running.queued_delegations, 0);
        assert!(!reading.owes_more);

        writer.shutdown().await.unwrap();
    }

    /// The stop is read, and the queue dropped, while the Turn works; that
    /// Turn then completes on its own before the stop reaches its Provider.
    /// Its Report tells of the drop, and leaves nothing owed or held.
    #[tokio::test]
    async fn a_stop_overtaken_by_its_turn_completing_is_told_by_that_turns_report() {
        let (writer, store, caller, child, turn_id, _dirs) = working_subagent().await;
        store
            .queue_delegation(child, caller, text("Now the tests."), None, 0, None)
            .unwrap();

        let (target, _stopped) = store.interrupt_dropping_queues(child, None);
        assert!(matches!(target, Ok(InterruptTarget::Turn(_))));
        assert_eq!(store.snapshot(child).unwrap().queued_delegations, 0);
        completes(&store, child, turn_id);

        let reports = store.take_held_reports(caller);
        let [Report::Subagent(report)] = reports.as_slice() else {
            panic!("one Subagent Report: {reports:?}");
        };
        assert_eq!(report.outcome, SubagentReportOutcome::Completed);
        assert_eq!(report.left_running.queued_delegations, 0);
        assert_eq!(report.dropped_queued_delegations, 1);
        assert!(!report.promises_another());
        assert!(
            !store
                .read_brokered_subagent(caller, child)
                .unwrap()
                .owes_more
        );
        assert!(
            !store.state.lock().unwrap().sessions[&child]
                .live()
                .is_some_and(|live| live.queued_delegations.holds_anything()),
            "nothing is left stranded to hold the tree"
        );

        writer.shutdown().await.unwrap();
    }

    /// A stop that fails leaves the work at work, and what was queued behind
    /// it still to begin, owing no one the telling of a drop.
    #[tokio::test]
    async fn a_stop_that_fails_puts_back_what_it_dropped() {
        let (writer, store, caller, child, turn_id, _dirs) = working_subagent().await;
        store
            .queue_delegation(child, caller, text("Now the tests."), None, 0, None)
            .unwrap();
        let (_, stopped) = store.interrupt_dropping_queues(child, None);
        assert_eq!(store.snapshot(child).unwrap().queued_delegations, 0);

        store.restore_stopped_queues(stopped);
        assert_eq!(store.snapshot(child).unwrap().queued_delegations, 1);
        completes(&store, child, turn_id);
        let reports = store.take_held_reports(caller);
        let [Report::Subagent(report)] = reports.as_slice() else {
            panic!("one Subagent Report: {reports:?}");
        };
        assert_eq!(report.left_running.queued_delegations, 1);
        assert_eq!(report.dropped_queued_delegations, 0);

        writer.shutdown().await.unwrap();
    }

    /// Between the stretch ahead settling and the next beginning, a stop finds
    /// nothing at work, yet nothing queued begins behind it: the drop is told
    /// at once, to any Agent whose own stop it is not.
    #[tokio::test]
    async fn a_stop_finding_nothing_at_work_drops_the_queue_and_tells_at_once() {
        let (writer, store, caller, child, turn_id, _dirs) = working_subagent().await;
        store
            .queue_delegation(child, caller, text("Now the tests."), None, 0, None)
            .unwrap();
        completes(&store, child, turn_id);
        store.take_held_reports(caller);

        let (target, _) = store.interrupt_dropping_queues(child, Some(caller));
        assert!(target.is_err(), "nothing is at work");
        assert_eq!(store.snapshot(child).unwrap().queued_delegations, 0);
        assert!(
            store.take_held_reports(caller).is_empty(),
            "the Agent whose own stop it is is told nothing"
        );
        assert!(store.resume_queued_delegation(child).is_none());

        store
            .queue_delegation(child, caller, text("And the docs."), None, 1, None)
            .unwrap();
        let _ = store.interrupt_dropping_queues(child, None);
        let reports = store.take_held_reports(caller);
        let [Report::Subagent(report)] = reports.as_slice() else {
            panic!("one Subagent Report: {reports:?}");
        };
        assert_eq!(
            (report.stretch, report.dropped_queued_delegations),
            (SubagentStretch::Unbegun, 1),
            "anyone else's stop is told at once, in a Report of its own"
        );

        writer.shutdown().await.unwrap();
    }
}
