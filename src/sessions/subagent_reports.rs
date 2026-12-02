//! Subagent Reports owed, and raised (CONTEXT.md: Subagent Report).
//!
//! A delegating Agent is owed Reports of the work its Delegation set going in
//! a brokered Subagent's Session until all of it has settled: the Turn the
//! Delegation began, reported as it settles, and — past that — the Watches
//! it left running, the Subagents it set working, the Move its Subagent's
//! Agent asked for, and every Continuation any of those wake, each reported
//! once as it settles and carrying the work on through what it leaves going
//! in its turn. The rule that follows it is written once, in
//! `followed_work`, beside the Sidekick Reports it was first written for;
//! here is what a delegating Agent's Reports add to it:
//!
//! - what sets work going: a Turn a Delegation began — a spawn or a resume —
//!   which is held as its delegating Agent's work from the first moment the
//!   store sees it working, or settling, so a Turn a restart settled is still
//!   reported;
//! - whose it is: the delegating Agent's own Session, the recipient, which
//!   is owed only what happens in its Subagent's own Session — a Subagent
//!   that Subagent delegated to in turn reports to it, not past it;
//! - and the words: a [`SubagentReport`] of each stretch that settles,
//!   saying whether it was a Continuation and what of the work it left
//!   running, and a [`SubagentWatchesEnded`] where the last Watch of that
//!   work ends with nothing more to come of it — unless the delegating
//!   Agent's own stop or interrupt ended it.
//!
//! A stretch an interrupt of a Session above the Subagent stopped reports
//! nothing, the Agent that would hear of it having been interrupted too. A
//! Continuation of the work adds no row to the delegating Agent's Transcript:
//! the row records the stretch its Delegation began (see `brokered`).
//!
//! Nothing here is stored: like everything else held beside a Session, it is
//! lost when Shaman stops.

use crate::protocol::{
    Activity, SessionChange, SessionId, SessionSnapshot, Turn, TurnId, TurnStatus,
};
use crate::provider::{Report, SubagentReport, SubagentReportOutcome, SubagentWatchesEnded};

use super::{
    SessionStoreState,
    brokered::{delegating_session, latest_agent_message, turn_failure},
    followed_work::{
        Followed, WatchEnd, Work, WorkTree, hold_work, is_continuation, let_go_of_settled_branches,
        let_go_of_spent_moves, owes_more, subagents_working_for, turn_began, turns_settled,
        watch_ended,
    },
    session_moves::AgentMove,
    sidekick_reports::settled_turns,
};

/// A delegating Agent, by its own Session: who a Subagent Report is owed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct DelegatingSession(pub(super) SessionId);

/// One piece of work a Delegation set going in a brokered Subagent's
/// Session, of which its delegating Agent is owed Reports for as long as it
/// lasts.
pub(super) type DelegatedWork = Work<DelegatingSession>;

impl WorkTree<DelegatingSession> for SessionStoreState {
    fn snapshot(&self, session_id: SessionId) -> Option<&SessionSnapshot> {
        self.sessions
            .get(&session_id)
            .map(|record| &record.snapshot)
    }

    fn works_now(&self, session_id: SessionId) -> Option<bool> {
        Some(
            self.sessions
                .get(&session_id)
                .is_some_and(|record| record.summary.session.working_since.is_some()),
        )
    }

    fn watches_live(&self, session_id: SessionId, delegating: DelegatingSession) -> Option<bool> {
        Some(self.sessions.get(&session_id).is_some_and(|record| {
            record
                .watches
                .values()
                .any(|watch| watch.delegators.contains(&delegating))
        }))
    }

    fn works(&self, session_id: SessionId) -> &[DelegatedWork] {
        self.sessions
            .get(&session_id)
            .map_or(&[], |record| &record.delegated_work)
    }

    fn works_mut(&mut self, session_id: SessionId) -> Option<&mut Vec<DelegatedWork>> {
        self.sessions
            .get_mut(&session_id)
            .map(|record| &mut record.delegated_work)
    }

    fn recipient_held(&self, delegating: DelegatingSession) -> bool {
        self.sessions.contains_key(&delegating.0)
    }

    fn opened_by(&self, session_id: SessionId, turn: &Turn) -> Option<DelegatingSession> {
        delegating_session(&self.sessions.get(&session_id)?.snapshot, turn.id)
            .map(DelegatingSession)
    }

    /// A Move its Agent asked for in that Turn, pending still or applied
    /// with its Continuation yet to begin. One a native Subagent asked with
    /// no Turn of the Session's open stands for the Session's latest Turn.
    fn wakes_after_move(&self, session_id: SessionId, turn_id: TurnId) -> bool {
        match self.agent_moves.get(&session_id) {
            Some(AgentMove::Continues) => true,
            Some(AgentMove::Asked {
                turn: Some(asked), ..
            }) => *asked == turn_id,
            Some(AgentMove::Asked { turn: None, .. }) => self
                .sessions
                .get(&session_id)
                .and_then(|record| record.snapshot.turns.last())
                .is_some_and(|turn| turn.id == turn_id),
            None => false,
        }
    }

    /// A delegating Agent is owed only its Subagent's own Session's work: a
    /// Subagent that Subagent delegated to reports to it in turn.
    fn follows_branch(&self) -> bool {
        false
    }

    fn bound(&self) -> usize {
        self.sessions.len()
    }
}

impl SessionStoreState {
    /// Holds each Turn of the brokered Subagent `session_id` a Delegation
    /// began — still working, or among `settling` — as the work of the
    /// Agent that sent it, where it is not held already: from the first
    /// moment the store sees it, whether that is its spawn's first commit, a
    /// Watch it started, or the repair a restart settled it with.
    pub(super) fn hold_delegations(&mut self, session_id: SessionId, settling: &[TurnId]) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if !record.is_brokered_subagent() {
            return;
        }
        let delegated = record
            .snapshot
            .turns
            .iter()
            .filter(|turn| turn.status == TurnStatus::Active || settling.contains(&turn.id))
            .filter_map(|turn| {
                delegating_session(&record.snapshot, turn.id)
                    .map(|holder| Work::working(DelegatingSession(holder), turn.id))
            })
            .collect::<Vec<_>>();
        for work in delegated {
            hold_work(&mut record.delegated_work, work);
        }
    }

    /// Follows the work Delegations set going in `session_id` through a
    /// commit of `changes` there: the Turns it began and settled, reporting
    /// each owed one to its delegating Agent — those in `repaired`, which a
    /// restart settled, told with neither a duration nor an excerpt — and
    /// lets go of the branches beneath that have settled, wherever in the
    /// tree `session_id` stands.
    pub(super) fn follow_delegated_work(
        &mut self,
        session_id: SessionId,
        changes: &[SessionChange],
        repaired: &[TurnId],
    ) {
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|record| record.is_brokered_subagent())
        {
            let settling = settled_turns(changes, &[]);
            self.hold_delegations(session_id, &settling);
            let mut owed = Vec::new();
            for change in changes {
                if let SessionChange::TurnAdded { turn } = change {
                    owed.extend(turn_began::<DelegatingSession>(
                        self, session_id, turn.id, None,
                    ));
                }
            }
            owed.extend(turns_settled::<DelegatingSession>(
                self, session_id, &settling, None,
            ));
            let_go_of_spent_moves::<DelegatingSession>(self, session_id);
            self.hold_delegated_reports(owed, repaired);
        }
        let_go_of_settled_branches::<DelegatingSession>(self, session_id);
    }

    /// Follows the work Delegations set going in `session_id` through a
    /// Watch of its ending as `end`, which no commit tells of: reporting to
    /// each delegating Agent whose Watches there have all ended, with no
    /// Continuation of its work to come of them, that nothing more is owed —
    /// but for those among `stopped_by`, whose own stop was stopping it.
    pub(super) fn follow_delegated_watch_end(
        &mut self,
        session_id: SessionId,
        end: WatchEnd,
        stopped_by: &[DelegatingSession],
    ) {
        let owed = watch_ended::<DelegatingSession>(self, session_id, end, stopped_by);
        self.hold_delegated_reports(owed, &[]);
    }

    /// Whether more is owed of the work Delegations set going in the brokered
    /// Subagent `session_id`: a Turn of it working, or anything it left
    /// going that may yet bring a Continuation.
    pub(super) fn owes_delegated_work(&self, session_id: SessionId) -> bool {
        owes_more::<DelegatingSession>(self, session_id)
    }

    /// What each Watch the work `delegating` set going left running in
    /// `session_id`, live still, is doing, earliest first.
    fn delegated_watches(
        &self,
        session_id: SessionId,
        delegating: DelegatingSession,
    ) -> Vec<String> {
        let Some(record) = self.sessions.get(&session_id) else {
            return Vec::new();
        };
        let mut watches = record
            .watches
            .values()
            .filter(|watch| watch.delegators.contains(&delegating))
            .collect::<Vec<_>>();
        watches.sort_by_key(|watch| watch.started_at);
        watches
            .into_iter()
            .map(|watch| watch.description.clone())
            .collect()
    }

    /// Holds the Report each of `owed` is told in for its delegating Agent.
    fn hold_delegated_reports(
        &mut self,
        owed: Vec<Followed<DelegatingSession>>,
        repaired: &[TurnId],
    ) {
        for owed in owed {
            let (recipient, report) = match owed {
                Followed::Settled {
                    recipient,
                    session_id,
                    turn_id,
                } => (
                    recipient,
                    self.settled_report(recipient, session_id, turn_id, repaired)
                        .map(Report::from),
                ),
                Followed::WatchesEnded {
                    recipient,
                    session_id,
                    within_another_turn,
                } => (
                    recipient,
                    Some(Report::from(SubagentWatchesEnded {
                        subagent: session_id,
                        name: self.subagent_name(recipient.0, session_id),
                        within_another_turn,
                    })),
                ),
            };
            if let Some(report) = report {
                self.hold_report(recipient.0, report);
            }
        }
    }

    /// The Subagent Report `delegating`'s Agent is owed now that the
    /// brokered Subagent `child`'s Turn `turn_id` — a stretch of the work it
    /// delegated — has settled: named as its rows name it, with the outcome
    /// the Turn settled with, how long it worked, what it failed with, the
    /// final Message it wrote there, whether it was a Continuation, and what
    /// of the work it left running. A stretch the user stopped on its own is
    /// reported as stopped; one an interrupt from above stopped reports
    /// nothing. A Turn a restart settled, among `repaired`, was timed by
    /// nothing and ended by nothing it said, so its Report carries neither a
    /// duration nor an excerpt (ADR 0029).
    fn settled_report(
        &self,
        delegating: DelegatingSession,
        child: SessionId,
        turn_id: TurnId,
        repaired: &[TurnId],
    ) -> Option<SubagentReport> {
        let snapshot = &self.sessions.get(&child)?.snapshot;
        let turn = snapshot.turns.iter().find(|turn| turn.id == turn_id)?;
        let outcome = match turn.status {
            TurnStatus::Active => return None,
            TurnStatus::Completed => SubagentReportOutcome::Completed,
            TurnStatus::Failed => SubagentReportOutcome::Failed,
            TurnStatus::Interrupted if self.stopped_by_ancestor(child, turn.id) => return None,
            TurnStatus::Interrupted => SubagentReportOutcome::Stopped,
            // A status only a newer Server knows says nothing settled.
            TurnStatus::Unknown => return None,
        };
        let (duration_ms, final_message) = if repaired.contains(&turn.id) {
            (None, None)
        } else {
            (
                turn.worked_ms(),
                latest_agent_message(snapshot, turn.id).map(|message| message.content.as_str()),
            )
        };
        let subagents_working = subagents_working_for(self, child, delegating)
            .into_iter()
            .map(|subagent| self.subagent_name(child, subagent))
            .collect();
        Some(
            SubagentReport::new(
                child,
                self.subagent_name(delegating.0, child),
                outcome,
                duration_ms,
                final_message,
                turn_failure(snapshot, turn),
            )
            .left_working(
                is_continuation(snapshot, turn),
                self.delegated_watches(child, delegating),
                subagents_working,
            ),
        )
    }

    /// The name `holder`'s rows give the Subagent `subagent`, as its spawn
    /// gave it: its latest row's, or — where `holder` holds none, as for a
    /// Subagent another Agent delegated to — its Session's Title.
    fn subagent_name(&self, holder: SessionId, subagent: SessionId) -> String {
        self.sessions
            .get(&holder)
            .and_then(|record| {
                record
                    .snapshot
                    .activities
                    .iter()
                    .rev()
                    .find_map(|activity| match activity {
                        Activity::Subagent {
                            session_id, name, ..
                        } if *session_id == subagent => Some(name.clone()),
                        _ => None,
                    })
            })
            .or_else(|| {
                self.sessions
                    .get(&subagent)
                    .map(|record| record.snapshot.title.clone())
            })
            .unwrap_or_default()
    }
}
