//! What the Peer owning a remote brokered Subagent follows of it here
//! (ADR-0095): the `brokered-events` stream of each such Subagent. Its
//! Reports, a queued Delegation beginning, and a Questionnaire asked in its
//! tree are told once, as they happen, each stamped with the next sequence
//! number of that Subagent's stream and kept among its latest few, so a Peer
//! that loses its stream for a moment is told what it missed as it opens it
//! again. What the stream otherwise says — how the Subagent's tree, its
//! reading and what waits on the user in it change — is read afresh for each
//! follower, and its opening snapshot says it whole, so none of it is kept.
//!
//! A sequence begins from this process's clock rather than from nothing, so
//! one this Server stamps after a restart still reads as later than any it
//! stamped before; nothing of the stream is stored, and a Peer reconciles
//! what a restart or an extended disconnect cut short by the opening snapshot
//! and the Turns it was told of. Once a remote brokered Subagent has settled
//! and gone unfollowed across an idle eviction window (measured at the sweep
//! cadence), its catch-up buffer is dropped to bound uptime memory while
//! keeping `last_seq` intact.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use tokio::sync::broadcast;

use crate::protocol::{
    ActId, ActivityId, BrokeredSubagentEvent, BrokeredSubagentSnapshotEvent, LeftRunning,
    SequencedBrokeredEvent, SessionId, SessionTimestamp, SessionUpdate, SubagentInterventions,
    SubagentReportOutcome, SubagentStretch, SubagentTreeUpdate, TurnId, WorkEnding,
};
use crate::provider::{self, Report, SubagentReport, SubagentWorkEnded};

use super::{LazyBroadcast, SessionStore, SessionStoreState};

/// How many of its latest Reports, dequeued Delegations and Questionnaires
/// a remote brokered Subagent's stream keeps for a Peer reconnecting before
/// the stream goes idle and its catch-up buffer is reclaimed.
pub(super) const KEPT_EVENTS: usize = 64;

/// One remote brokered Subagent's stream: the sequence number it stamped
/// last, what it keeps of what it told, its last activity time, and its
/// followers.
pub(super) struct BrokeredEventLog {
    last_seq: u64,
    last_activity: Instant,
    kept: VecDeque<SequencedBrokeredEvent>,
    followers: LazyBroadcast<SequencedBrokeredEvent>,
}

impl BrokeredEventLog {
    fn new() -> Self {
        Self {
            // Microseconds of this process's clock, so a stream begun after
            // a restart stamps later numbers than any before it.
            last_seq: SessionTimestamp::now().0.saturating_mul(1_000),
            last_activity: Instant::now(),
            kept: VecDeque::new(),
            followers: LazyBroadcast::default(),
        }
    }

    fn subscribe(&mut self) -> broadcast::Receiver<SequencedBrokeredEvent> {
        self.last_activity = Instant::now();
        self.followers.subscribe()
    }

    pub(super) fn drop_if_unsubscribed(&mut self) {
        self.followers.drop_if_unsubscribed();
    }

    pub(super) fn note_activity(&mut self, now: Instant) {
        self.last_activity = now;
    }

    /// Drops unsubscribed follower channels and, once no follower is attached
    /// and the stream has been idle for `idle`, frees the catch-up buffer while
    /// keeping `last_seq` intact for future monotonic sequence numbers.
    pub(super) fn prune_kept_if_idle(&mut self, idle: Duration, now: Instant) {
        self.followers.drop_if_unsubscribed();
        if self.followers.has_subscribers() {
            // Refresh while followed so a disconnecting peer still gets a full
            // `idle` reconnect window before its catch-up buffer drops.
            self.last_activity = now;
            return;
        }
        if !self.kept.is_empty() && now.saturating_duration_since(self.last_activity) >= idle {
            self.kept = VecDeque::new();
        }
    }

    fn stamp(&mut self, event: BrokeredSubagentEvent) -> SequencedBrokeredEvent {
        self.last_activity = Instant::now();
        self.last_seq = self.last_seq.saturating_add(1);
        SequencedBrokeredEvent {
            seq: self.last_seq,
            event,
        }
    }

    /// Tells `event` to every follower, keeping it for one opening the
    /// stream again.
    fn tell(&mut self, event: BrokeredSubagentEvent) {
        let event = self.stamp(event);
        if self.kept.len() == KEPT_EVENTS {
            self.kept.pop_front();
        }
        self.followers.send_with(|| event.clone());
        self.kept.push_back(event);
    }

    #[cfg(test)]
    pub(super) fn has_allocated_channel(&self) -> bool {
        self.followers.is_allocated()
    }
}

/// A Peer's following of one remote brokered Subagent, opened: the snapshot
/// its stream opens with, and what it is told after.
pub(crate) struct BrokeredEventsFeed {
    pub(crate) snapshot: BrokeredSubagentSnapshotEvent,
    /// What the stream tells each follower alike as it happens.
    pub(crate) told: broadcast::Receiver<SequencedBrokeredEvent>,
    /// How the Subagent's tree here changes.
    pub(crate) tree: broadcast::Receiver<SubagentTreeUpdate>,
    /// Every change to the Subagent's own Session, which moves its reading
    /// and, rolled up, what waits on the user in its tree.
    pub(crate) session: broadcast::Receiver<SessionUpdate>,
}

impl SessionStore {
    /// Opens a following of the remote brokered Subagent `session_id` a Peer
    /// owns here: its reading, its tree, what waits on the user in it, and
    /// what its stream kept past `after_seq`, all read in one moment with
    /// the subscriptions that tell what follows. `None` for a Session no
    /// Peer owns here.
    pub(crate) fn follow_brokered_events(
        &self,
        session_id: SessionId,
        after_seq: Option<u64>,
    ) -> Option<BrokeredEventsFeed> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let reading = state.peer_owned_reading(session_id, SessionTimestamp::now())?;
        let interventions = state.peer_owned_interventions(session_id);
        let (tree, tree_updates) = state.subscribe_tree_headed_by(session_id)?;
        let session = state.sessions.get_mut(&session_id)?.updates.subscribe();
        let log = state
            .brokered_event_logs
            .entry(session_id)
            .or_insert_with(BrokeredEventLog::new);
        let buffered_events = log
            .kept
            .iter()
            .filter(|event| after_seq.is_none_or(|after| event.seq > after))
            .cloned()
            .collect();
        Some(BrokeredEventsFeed {
            snapshot: BrokeredSubagentSnapshotEvent {
                seq: log.last_seq,
                reading,
                tree,
                interventions,
                buffered_events,
            },
            told: log.subscribe(),
            tree: tree_updates,
            session,
        })
    }

    /// Tells the Peer owning the remote brokered Subagent `session_id` here
    /// `event` on its stream, as each Report is told it: stamped, kept, and
    /// sent to every follower. Whether a Peer owns `session_id` here.
    pub(crate) fn tell_owning_peer(
        &self,
        session_id: SessionId,
        event: BrokeredSubagentEvent,
    ) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .tell_owning_peer(session_id, event)
    }

    /// `event`, read afresh for one follower of the remote brokered Subagent
    /// `session_id`'s stream, stamped with the stream's next sequence number
    /// and told to no other follower. `None` once the Subagent is deleted,
    /// its stream gone with it.
    pub(crate) fn stamp_brokered_event(
        &self,
        session_id: SessionId,
        event: BrokeredSubagentEvent,
    ) -> Option<SequencedBrokeredEvent> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .brokered_event_logs
            .get_mut(&session_id)
            .map(|log| log.stamp(event))
    }

    /// What waits on the user in the tree the remote brokered Subagent
    /// `session_id` heads here, as its owning Peer rolls it up: see
    /// [`SessionStoreState::peer_owned_interventions`].
    pub(crate) fn peer_owned_interventions(
        &self,
        session_id: SessionId,
    ) -> Vec<SubagentInterventions> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .peer_owned_interventions(session_id)
    }
}

impl SessionStoreState {
    /// Tells the Peer owning the remote brokered Subagent `session_id` here
    /// `event` on its stream, where a Peer owns it, saying whether one does.
    pub(super) fn tell_owning_peer(
        &mut self,
        session_id: SessionId,
        event: BrokeredSubagentEvent,
    ) -> bool {
        if self.owning_peer(session_id).is_none() {
            return false;
        }
        self.brokered_event_logs
            .entry(session_id)
            .or_insert_with(BrokeredEventLog::new)
            .tell(event);
        true
    }

    /// Lets go of the streams of each of `deleted`, now its Session is gone.
    pub(super) fn forget_brokered_events(&mut self, deleted: &[SessionId]) {
        for session_id in deleted {
            self.brokered_event_logs.remove(session_id);
        }
    }

    /// Holds `report` for `recipient`, or — where `recipient` is a Peer's
    /// delegating Agent this Server holds no Session of — tells it on the
    /// stream of the remote brokered Subagent the Report is of, naming the
    /// Turn it tells of: `turn_id` where the caller knows it, and otherwise
    /// that Subagent's latest.
    pub(super) fn hold_or_tell_report(
        &mut self,
        recipient: SessionId,
        turn_id: Option<TurnId>,
        report: Report,
    ) {
        if self.peer_delegator(recipient).is_none() {
            self.hold_report(recipient, report);
            return;
        }
        let Some((subagent, event)) = self.peer_report_event(turn_id, report) else {
            return;
        };
        self.tell_owning_peer(subagent, event);
    }

    /// The event a Report to a Peer's delegating Agent travels as, on the
    /// stream of the Subagent it is of.
    fn peer_report_event(
        &self,
        turn_id: Option<TurnId>,
        report: Report,
    ) -> Option<(SessionId, BrokeredSubagentEvent)> {
        let latest = |subagent: SessionId| {
            turn_id.or_else(|| {
                self.sessions
                    .get(&subagent)
                    .and_then(|record| record.snapshot.turns.last())
                    .map(|turn| turn.id)
            })
        };
        match report {
            Report::Subagent(report) => {
                let subagent = report.subagent;
                Some((subagent, report_event(latest(subagent)?, report)))
            }
            Report::SubagentWorkEnded(SubagentWorkEnded {
                subagent, ending, ..
            }) => Some((
                subagent,
                BrokeredSubagentEvent::SubagentWorkEnded {
                    turn_id: latest(subagent)?,
                    ending: work_ending(ending),
                },
            )),
            _ => None,
        }
    }

    /// What waits on the user in the tree the remote brokered Subagent
    /// `session_id` heads here — its own Interventions and every Session's
    /// beneath it — each named, as its owning Peer rolls them up beneath its
    /// own Session, as reached through the Subagent.
    pub(super) fn peer_owned_interventions(
        &self,
        session_id: SessionId,
    ) -> Vec<SubagentInterventions> {
        let mut interventions = self
            .subtree(session_id)
            .into_iter()
            .filter_map(|asking| {
                let inputs = &self.sessions.get(&asking)?.summary.standing_inputs;
                let questionnaires = inputs.pending_questionnaires_revision;
                let approvals = inputs.pending_approvals_revision;
                (questionnaires.0 != 0 || approvals.0 != 0).then(|| SubagentInterventions {
                    session_id: asking,
                    via_session_id: session_id,
                    revision: std::cmp::max(questionnaires, approvals),
                    pending_questionnaires: inputs.pending_questionnaires.clone(),
                    submitting_questionnaires: inputs.submitting_questionnaires.clone(),
                    pending_approvals: inputs.pending_approvals.clone(),
                    submitting_approvals: inputs.submitting_approvals.clone(),
                    origin: None,
                    origin_fingerprint: None,
                    via_origin: None,
                })
            })
            .collect::<Vec<_>>();
        interventions.sort_by_key(|entry| entry.session_id.as_uuid());
        interventions
    }

    /// Tells the Peer heading the tree `session_id` stands in, where a Peer
    /// heads it here, of each Questionnaire `asked` there, as it is asked:
    /// the Peer tells its root Sidekick, where its root is one, and no one
    /// otherwise (ADR-0095).
    pub(super) fn tell_peer_questionnaires(
        &mut self,
        session_id: SessionId,
        asked: &[(ActivityId, crate::protocol::QuestionnaireId, String)],
    ) {
        if asked.is_empty() {
            return;
        }
        let Some(head) = self.top_level_of(session_id) else {
            return;
        };
        if self.owning_peer(head).is_none() {
            return;
        }
        let asking_name = (session_id != head)
            .then(|| super::subagents::delegator(&self.sessions, session_id).name)
            .flatten();
        for (activity_id, questionnaire_id, question_summary) in asked {
            self.tell_owning_peer(
                head,
                BrokeredSubagentEvent::QuestionnaireOwed {
                    activity_id: *activity_id,
                    questionnaire_id: Some(*questionnaire_id),
                    asking_session_id: session_id,
                    asking_name: asking_name.clone(),
                    question_summary: question_summary.clone(),
                },
            );
        }
    }

    /// Tells the Peer owning the remote brokered Subagent `session_id` that
    /// the Delegation it named `act` began its Turn `turn_id`, having waited
    /// queued.
    pub(super) fn tell_delegation_started(
        &mut self,
        session_id: SessionId,
        act: ActId,
        turn_id: TurnId,
    ) {
        self.tell_owning_peer(
            session_id,
            BrokeredSubagentEvent::DelegationStarted {
                act_id: act,
                turn_id,
            },
        );
    }
}

/// A Subagent Report of the stretch `turn_id` as it travels to a Peer.
fn report_event(turn_id: TurnId, report: SubagentReport) -> BrokeredSubagentEvent {
    BrokeredSubagentEvent::SubagentReport {
        turn_id,
        outcome: match report.outcome {
            provider::SubagentReportOutcome::Completed => SubagentReportOutcome::Completed,
            provider::SubagentReportOutcome::Failed => SubagentReportOutcome::Failed,
            provider::SubagentReportOutcome::Stopped => SubagentReportOutcome::Stopped,
        },
        stretch: match report.stretch {
            provider::SubagentStretch::Delegated => SubagentStretch::Delegated,
            provider::SubagentStretch::Continuation => SubagentStretch::Continuation,
            provider::SubagentStretch::Unbegun => SubagentStretch::Unbegun,
        },
        excerpt: report.excerpt,
        error: report.error,
        left_running: LeftRunning {
            watches: report.left_running.watches,
            subagents: report.left_running.subagents,
            moving: report.left_running.moving,
            queued_delegations: report.left_running.queued_delegations,
        },
        dropped_queued_delegations: report.dropped_queued_delegations,
    }
}

/// How the last of a remote brokered Subagent's work ended, as it travels to
/// a Peer.
fn work_ending(ending: provider::WorkEnding) -> WorkEnding {
    match ending {
        provider::WorkEnding::WatchesWokeNoOne => WorkEnding::WatchesWokeNoOne,
        provider::WorkEnding::WatchesSettledWithinAnotherTurn => {
            WorkEnding::WatchesSettledWithinAnotherTurn
        }
        provider::WorkEnding::SubagentsWakeNoOne => WorkEnding::SubagentsWakeNoOne,
        provider::WorkEnding::SubagentsReportedWithinAnotherTurn => {
            WorkEnding::SubagentsReportedWithinAnotherTurn
        }
        provider::WorkEnding::MoveWakesNoOne => WorkEnding::MoveWakesNoOne,
        provider::WorkEnding::MoveTakenWithinAnotherTurn => WorkEnding::MoveTakenWithinAnotherTurn,
    }
}
