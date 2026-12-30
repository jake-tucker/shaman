//! Settling Turns and the streams they leave in flight.

use std::collections::HashMap;

use anyhow::anyhow;

use crate::ansi::NormalizedText;
use crate::protocol::{
    Activity, ActivityId, ActivityStatus, AgentIdentity, ApprovalOutcome, MessageRole,
    MessageStatus, Prompt, PromptStatus, QuestionnaireOutcome, SessionChange, SessionId,
    SessionSnapshot, SessionTimestamp, SessionUpdate, Turn, TurnId, TurnStatus,
};

use super::{
    SessionStore, SessionStoreState, output::command_output_changes, projection::active_turn_id,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InterruptSessionError {
    SessionNotFound,
    /// Nothing below the Session is running: no active Turn, no working
    /// Subagent, and no live Watch anywhere in its subtree.
    NothingToInterrupt,
    /// The interrupt named a Subagent's Session whose Provider offers no
    /// per-Subagent stop.
    SubagentStopUnsupported,
    ProviderFailure(String),
    /// The interrupt reached no Provider at all: withdrawing the Prompt the
    /// Session was Working over is a store mutation, and the store refused it.
    Storage(String),
}

/// What one interrupt of a Session did, resolved by the store so every caller
/// acts on the same reading of the same snapshot. Everything the interrupt
/// still has to reach is the Provider's; the one thing the store settles
/// itself, it has settled by the time it answers. Whatever it reaches through
/// the actor holding the Session's conversation, it reaches beneath the
/// Session too, through the actor each brokered Subagent there owns.
pub(crate) enum InterruptTarget {
    /// The Session's active Turn, on the Provider actor the Session owns. The
    /// Provider stops the Turn's background work — its native Subagents
    /// included — before the loop, in the established ordering.
    Turn(Box<Turn>),
    /// No Turn is active, but Subagents below the Session still work; the
    /// interrupt stops them all: the native ones through the Provider actor
    /// the Session owns, and the brokered ones through their own.
    Subagents,
    /// The Session's conversation rides the Provider actor of an ancestor, as
    /// a native Subagent's does, so the interrupt stops that one Subagent
    /// through the actor its nearest actor-owning ancestor owns. A lineage
    /// that left the store reaches no actor, and no actor can be running any
    /// of it.
    Subagent,
    /// Nothing is Working, but the Session is Monitoring: the interrupt asks
    /// the Provider to stop the Watches live in its subtree, and none above
    /// it — through the actor holding its conversation, which is its own
    /// where it owns one. No Turn settles and no Prompt is withdrawn; the
    /// Session goes idle as they settle.
    Watches,
    /// The Session was Working only because it owed a Turn to a Prompt it had
    /// not delivered, so the interrupt withdrew that Prompt where it stood.
    /// The Prompt is already Cancelled by the time this is returned: the
    /// decision and the mutation are one act under the store lock, so a
    /// delivery that wins the race is seen as a Turn to stop instead.
    WithdrewPrompt(Box<Prompt>),
    /// The Session was Working only because a Turn that completed left a
    /// steer owed the next Turn's start, so the interrupt withdrew it and
    /// every steer carried behind it, each to whoever wrote it: they are
    /// steers no Turn took, which go back to their writers rather than to
    /// whoever interrupted (ADR 0087). They are withdrawn by the time this
    /// is returned, and nothing is left to ask a Provider.
    WithdrewSteers,
}

/// What the store sees when it is asked what an interrupt should reach, before
/// anything acts on it. It differs from [`InterruptTarget`] in the one case the
/// store settles itself: an undelivered Prompt is something to withdraw here
/// and something already withdrawn there.
enum InterruptReading {
    Turn(Box<Turn>),
    Subagents,
    Subagent,
    Watches,
    /// No work is under way: the Session is Working only because it owes a
    /// Turn to this Prompt, which it has admitted and not delivered.
    UndeliveredPrompt(Box<Prompt>),
}

pub(crate) enum ProviderTurnOutcome {
    Completed {
        /// A Turn may reach its completion with command streams still open —
        /// a Provider that completed its Turn without settling them, a
        /// Continuation settled early by the next Prompt, or a Subagent's Turn
        /// settled by the Provider's own settle signal. The Turn's settle
        /// closes those streams, and the pending line each one's normalizer
        /// held back still deserves storing.
        trailing_output: TrailingCommandOutput,
    },
    Failed {
        trailing_output: TrailingCommandOutput,
        message: String,
    },
    Interrupted {
        trailing_output: TrailingCommandOutput,
    },
    /// The Turn a Compaction request began failed because its Compaction did
    /// (ADR 0041). The Compaction already says why, and is the Turn's only
    /// content, so nothing is added beside it.
    CompactionFailed {
        trailing_output: TrailingCommandOutput,
    },
}

/// The unterminated line each in-flight command's normalizer held back when its
/// Turn settled, keyed by the command Activity it belongs to. Only the Provider
/// actor holds those normalizers, while which streams are still in flight is the
/// store's own knowledge, so a settle path that cannot reach the actor carries
/// an empty one and still settles every stream the Turn left open.
pub(crate) type TrailingCommandOutput = HashMap<ActivityId, NormalizedText>;

/// What a settlement says of the Approvals and Questionnaires the Turn still
/// had open, and of the Prompts held behind it: whether the process that
/// could answer the one and deliver the other is still there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpenInterventions {
    /// The Turn ended while the Provider was still there to be answered: the
    /// request simply outlived its Turn.
    TurnEnded,
    /// The process that could have answered is gone — Shaman stopped, or is
    /// starting again — so a request still waiting becomes Unavailable and a
    /// decision in delivery becomes DeliveryUncertain, which no restart can
    /// tell from delivered. Nor is anything left to deliver a Prompt held
    /// behind the Turn, which is withdrawn with it.
    Abandoned,
}

impl OpenInterventions {
    /// The outcome an Approval settles to under this reading, or its own if
    /// it was not open.
    pub(super) fn approval_outcome(self, outcome: ApprovalOutcome) -> ApprovalOutcome {
        match (outcome, self) {
            (
                ApprovalOutcome::Submitting
                | ApprovalOutcome::Pending
                | ApprovalOutcome::SubmissionRejected,
                Self::TurnEnded,
            ) => ApprovalOutcome::TurnEnded,
            (ApprovalOutcome::Submitting, Self::Abandoned) => ApprovalOutcome::DeliveryUncertain,
            (ApprovalOutcome::Pending | ApprovalOutcome::SubmissionRejected, Self::Abandoned) => {
                ApprovalOutcome::Unavailable
            }
            (other, _) => other,
        }
    }

    /// The outcome a Questionnaire settles to under this reading, or its own
    /// if it was not open.
    pub(super) fn questionnaire_outcome(
        self,
        outcome: QuestionnaireOutcome,
    ) -> QuestionnaireOutcome {
        match (outcome, self) {
            (
                QuestionnaireOutcome::Submitting
                | QuestionnaireOutcome::Pending
                | QuestionnaireOutcome::SubmissionRejected,
                Self::TurnEnded,
            ) => QuestionnaireOutcome::TurnEnded,
            (QuestionnaireOutcome::Submitting, Self::Abandoned) => {
                QuestionnaireOutcome::DeliveryUncertain
            }
            (
                QuestionnaireOutcome::Pending | QuestionnaireOutcome::SubmissionRejected,
                Self::Abandoned,
            ) => QuestionnaireOutcome::Unavailable,
            (other, _) => other,
        }
    }
}

impl SessionStore {
    pub(crate) fn fail_turn(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        trailing_output: TrailingCommandOutput,
        message: String,
        interventions: OpenInterventions,
    ) -> anyhow::Result<SessionUpdate> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let record = state
            .sessions
            .get(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        let mut changes = fail_turn_changes(
            &record.snapshot,
            turn_id,
            trailing_output,
            message,
            None,
            interventions,
        );
        changes.extend(record.held_prompt_withdrawals(turn_id, TurnStatus::Failed, interventions));
        // A steer still waiting for the Turn goes back to whoever wrote it,
        // a Turn its lost connection failed among the rest (ADR 0087). One
        // a stop leaves waiting is withdrawn as the stop withdraws every
        // Prompt waiting, naming no reason, as the next Server reads it
        // (ADR 0029).
        if interventions == OpenInterventions::TurnEnded {
            changes.extend(record.withdraw_waiting_steers(turn_id));
        }
        state.commit(&self.storage, session_id, changes)
    }

    /// Begins a Continuation: the one kind of Turn that starts without a
    /// Prompt, begun by Shaman itself when Provider output arrives while no Turn
    /// is active — a native loop resumed, or earlier Subagents still owed
    /// output past their Turn's settle (ADR 0015). It settles like any Turn,
    /// so nothing else about settlement knows it exists.
    pub(crate) fn begin_continuation(
        &self,
        session_id: SessionId,
        agent: AgentIdentity,
    ) -> anyhow::Result<TurnId> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            if active_turn_id(&record.snapshot)?.is_some() {
                return Err(anyhow!(
                    "A Continuation cannot begin while a Turn is active"
                ));
            }
        }
        let turn = Turn::unprompted(Some(agent));
        let turn_id = turn.id;
        state.commit(
            &self.storage,
            session_id,
            vec![SessionChange::TurnAdded { turn }],
        )?;
        Ok(turn_id)
    }

    /// Settles only this Turn. The Provider actor delivers queued Prompts separately, after
    /// giving any buffered native Continuation its own Turn and interrupt boundary, and
    /// begins the next Turn with a steer this one left waiting ahead of them.
    pub(crate) fn finish_provider_turn(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        outcome: ProviderTurnOutcome,
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let (trailing_output, failure_message, status) = match outcome {
            ProviderTurnOutcome::Completed { trailing_output } => {
                (trailing_output, None, TurnStatus::Completed)
            }
            ProviderTurnOutcome::Failed {
                trailing_output,
                message,
            } => (trailing_output, Some(message), TurnStatus::Failed),
            ProviderTurnOutcome::Interrupted { trailing_output } => {
                (trailing_output, None, TurnStatus::Interrupted)
            }
            ProviderTurnOutcome::CompactionFailed { trailing_output } => {
                (trailing_output, None, TurnStatus::Failed)
            }
        };
        let (steers, held_withdrawals, settle_changes) = {
            let record = state
                .sessions
                .get(&session_id)
                .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
            if active_turn_id(&record.snapshot)? != Some(turn_id) {
                // The store has moved past this Turn, so another settle path reached it
                // first. Settling a Turn settles its in-flight streams in the same commit,
                // and a Provider actor stays reachable until it has settled the Turn it
                // was running, so the flushed output arriving here should find nothing
                // left to land on. Store what it does still find rather than trusting
                // that and discarding it unseen.
                let salvaged = settle_in_flight_changes(
                    &record.snapshot,
                    turn_id,
                    status,
                    trailing_output,
                    OpenInterventions::TurnEnded,
                );
                if salvaged.is_empty() {
                    return Ok(());
                }
                state.commit(&self.storage, session_id, salvaged)?;
                return Ok(());
            }
            (
                // A steer still waiting is never recorded in this Turn: it
                // begins the next where this one completed, and is withdrawn
                // where it did not (ADR 0087).
                record.settle_waiting_steers(turn_id, status),
                record.held_prompt_withdrawals(turn_id, status, OpenInterventions::TurnEnded),
                settle_in_flight_changes(
                    &record.snapshot,
                    turn_id,
                    status,
                    trailing_output,
                    OpenInterventions::TurnEnded,
                ),
            )
        };

        let mut changes = Vec::with_capacity(
            steers.withdrawals.len() + held_withdrawals.len() + settle_changes.len() + 2,
        );
        changes.extend(steers.withdrawals.iter().cloned());
        changes.extend(held_withdrawals);
        changes.extend(settle_changes);
        if let Some(message) = failure_message {
            changes.push(SessionChange::ActivityAdded {
                activity: Activity::Error {
                    id: ActivityId::new(),
                    turn_id,
                    text: message,
                },
            });
        }
        changes.push(SessionChange::TurnStatusChanged {
            turn_id,
            status,
            settled_at: None,
        });

        // The steer that begins the next Turn is owed it from this commit, so
        // the Session works on across the settling without a break.
        state.commit_admission(&self.storage, session_id, changes, steers.opener)?;
        state
            .sessions
            .get_mut(&session_id)
            .expect("Session existence was checked while holding the store lock")
            .carry_steers(steers);
        Ok(())
    }

    /// [`SessionStoreState::interrupt_or_withdraw`], under the store's lock.
    #[cfg(test)]
    pub(crate) fn interrupt_or_withdraw(
        &self,
        session_id: SessionId,
    ) -> Result<InterruptTarget, InterruptSessionError> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .interrupt_or_withdraw(&self.storage, session_id)
    }

    /// Marks the Turn each of `sessions` is working in as the one an
    /// interrupt of a Session above it found working, before the interrupt
    /// carried down to them reaches their Providers, so a Turn that then
    /// settles as stopped is known to have been stopped from above rather
    /// than on its own (see [`SessionStoreState::stopped_by_ancestor`]). A
    /// Session with no Turn working has nothing there for the interrupt to
    /// stop, and gains no mark. Each is recorded as interrupted all the same,
    /// at the one moment the interrupt reached them, since it reaches
    /// whatever its own actor runs.
    pub(crate) fn mark_stopped_by_ancestor(&self, sessions: &[SessionId]) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let interrupted_at = state.next_timestamp();
        for session_id in sessions {
            let Some(record) = state.sessions.get_mut(session_id) else {
                continue;
            };
            let live = record.live_mut();
            live.work_interrupted_at = Some(interrupted_at);
            if let Some(turn) = record
                .snapshot
                .turns
                .iter()
                .find(|turn| turn.status == TurnStatus::Active)
            {
                record.live_mut().stopped_by_ancestor = Some(turn.id);
            }
        }
    }
}

impl SessionStoreState {
    /// What one interrupt of a Session should reach, deciding and — where the
    /// answer is a Prompt — acting under the one lock.
    ///
    /// Stopping work comes first: a Session running a Turn, or with Subagents
    /// outliving one, is interrupted the way it always was, and a Session
    /// that is only Monitoring has its Watches stopped. Only a Session
    /// Working solely because it owes a Turn to an undelivered Prompt has that
    /// Prompt withdrawn, and because the delivery that would end that state
    /// takes this same lock, the race resolves one way or the other rather
    /// than into a failure: delivery first leaves a Turn here to stop, and the
    /// withdrawal first leaves the actor a Cancelled Prompt it declines to
    /// deliver.
    ///
    /// An interrupt that reaches the work of the Provider actor the Session
    /// owns — its Turn, or the Subagents outliving one — is recorded as it is
    /// read, so the output that actor's Provider still owed brokered
    /// Subagents is owed no longer, and a scheduled Compaction's Turn it
    /// reached withdraws the Prompts held behind it unless its Compaction
    /// completes, however the Provider answers the stop.
    pub(super) fn interrupt_or_withdraw(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
    ) -> Result<InterruptTarget, InterruptSessionError> {
        let state = self;
        let prompt = match state.interrupt_reading(session_id)? {
            // Work under way ahead of the Turn a completed Turn's waiting
            // steers were owed, a Continuation of the Provider's own loop or
            // the Subagents still working after that Turn, is stopped with
            // them: each goes back to whoever wrote it rather than beginning
            // the Agent again after the stop (ADR 0087). Withdrawn as the
            // interrupt is read, since an interrupt its Provider then fails
            // fails the Turn and lets go of the connection all the same, so
            // the work the reader stopped ends either way.
            InterruptReading::Turn(turn) => {
                state.record_work_interrupted(session_id);
                state.withdraw_carried_steers(storage, session_id, None)?;
                return Ok(InterruptTarget::Turn(turn));
            }
            InterruptReading::Subagents => {
                state.record_work_interrupted(session_id);
                state.withdraw_carried_steers(storage, session_id, None)?;
                return Ok(InterruptTarget::Subagents);
            }
            InterruptReading::Subagent => return Ok(InterruptTarget::Subagent),
            InterruptReading::Watches => return Ok(InterruptTarget::Watches),
            InterruptReading::UndeliveredPrompt(prompt) => prompt,
        };
        let prompt_id = prompt.id;
        // The steer a completed Turn left owed the next Turn's start goes,
        // with the steers waiting behind it, to whoever wrote each, and is
        // handed to no one who interrupted (ADR 0087).
        if state.withdraw_carried_steers(storage, session_id, Some(prompt_id))? {
            return Ok(InterruptTarget::WithdrewSteers);
        }
        state
            .commit(
                storage,
                session_id,
                vec![SessionChange::PromptStatusChanged {
                    prompt_id,
                    status: PromptStatus::Cancelled,
                }],
            )
            .map_err(|error| InterruptSessionError::Storage(error.to_string()))?;
        let mut withdrawn = *prompt;
        withdrawn.status = PromptStatus::Cancelled;
        Ok(InterruptTarget::WithdrewPrompt(Box::new(withdrawn)))
    }

    /// Withdraws every steer a completed Turn of `session_id` left waiting,
    /// each to whoever wrote it, as an interrupt stops the Session before
    /// the Turn they were owed took them, answering whether there were any.
    /// Where `opener` names a Prompt, only if it is the one they left owed
    /// that Turn's start.
    fn withdraw_carried_steers(
        &mut self,
        storage: &crate::storage::StorageSink,
        session_id: SessionId,
        opener: Option<crate::protocol::PromptId>,
    ) -> Result<bool, InterruptSessionError> {
        let Some(withdrawals) = self.sessions.get(&session_id).and_then(|record| {
            let carried = record.carried_opener()?;
            if opener.is_some_and(|opener| opener != carried) {
                return None;
            }
            record.carried_withdrawals_at_interrupt(carried)
        }) else {
            return Ok(false);
        };
        self.commit(storage, session_id, withdrawals)
            .map_err(|error| InterruptSessionError::Storage(error.to_string()))?;
        if let Some(record) = self.sessions.get_mut(&session_id) {
            record.forget_carried();
        }
        Ok(true)
    }

    /// The reading itself, taken off a locked store so both the question that
    /// only looks and the one that acts ask it of the same state.
    fn interrupt_reading(
        &self,
        session_id: SessionId,
    ) -> Result<InterruptReading, InterruptSessionError> {
        let record = self
            .sessions
            .get(&session_id)
            .ok_or(InterruptSessionError::SessionNotFound)?;
        if self.actor_owner_of(session_id) != Some(session_id) {
            // The Session's conversation rides an ancestor's Provider actor,
            // as a native Subagent's does, so what the interrupt reaches is
            // that one Subagent, through that actor. A Subagent whose own
            // work has settled, with nothing below it Working either, can
            // only be Monitoring: its Watches outlive it, and stopping them —
            // its subtree's, never those of the Sessions above — is the whole
            // interrupt (ADR 0030). Anything still Working is that Subagent
            // to stop.
            let session = &record.snapshot.session;
            if session.working_since.is_none() && session.monitoring_since.is_some() {
                return Ok(InterruptReading::Watches);
            }
            return Ok(InterruptReading::Subagent);
        }
        // From here the Session owns the Provider actor its work runs on, so
        // whatever the interrupt stops, it stops through that actor.
        if let Some(turn) = record
            .snapshot
            .turns
            .iter()
            .find(|turn| turn.status == TurnStatus::Active)
        {
            return Ok(InterruptReading::Turn(Box::new(turn.clone())));
        }
        if self.subtree_working_since(session_id).is_some() {
            // Work below the Session outranks a Prompt waiting above it: an
            // interrupt reaches what is running, and only a Session Working
            // solely because it owes a Turn has that Prompt withdrawn instead
            // (ADR 0024).
            let subagents_working =
                self.subtree(session_id)
                    .into_iter()
                    .skip(1)
                    .any(|descendant| {
                        self.sessions
                            .get(&descendant)
                            .is_some_and(|record| record.snapshot.session.working_since.is_some())
                    });
            // What the actor would begin next, by the order it keeps: the
            // steer a completed Turn left waiting ahead of an older Prompt
            // owed a Turn of its own (ADR 0087).
            if !subagents_working && let Some(prompt) = record.next_owed_start() {
                return Ok(InterruptReading::UndeliveredPrompt(Box::new(
                    prompt.clone(),
                )));
            }
            return Ok(InterruptReading::Subagents);
        }
        if record.snapshot.session.pending_move.is_some()
            && self.continuations_awaited.contains(&session_id)
        {
            // All that is left is what a Move waits on, which reads as nothing
            // at work, and the interrupt stands it down.
            return Ok(InterruptReading::Subagents);
        }
        if record.snapshot.session.monitoring_since.is_some() {
            // Only Watches are left, and nothing a Turn owns: stopping them
            // is the whole interrupt (ADR 0030).
            return Ok(InterruptReading::Watches);
        }
        Err(InterruptSessionError::NothingToInterrupt)
    }

    /// Whether `turn_id` of `session_id` settled as stopped by an interrupt
    /// of a Session above it — the parent's, or any ancestor's, carried down
    /// the tree — rather than on its own. A brokered Subagent stopped on its
    /// own is reported to its delegating Agent as stopped, since that Agent
    /// planned on the result; one stopped from above is reported nothing, the
    /// Agent that would hear of it having been interrupted too (CONTEXT.md:
    /// Subagent Report). Only a Turn that has settled Interrupted was
    /// stopped at all: one the interrupt found working that then completed
    /// or failed on its own, or one still working, reads false.
    pub(super) fn stopped_by_ancestor(&self, session_id: SessionId, turn_id: TurnId) -> bool {
        self.sessions.get(&session_id).is_some_and(|record| {
            record.live().and_then(|live| live.stopped_by_ancestor) == Some(turn_id)
                && record
                    .snapshot
                    .turns
                    .iter()
                    .any(|turn| turn.id == turn_id && turn.status == TurnStatus::Interrupted)
        })
    }
}

/// The changes that settle everything a Turn left in flight: its streaming Agent
/// Message completes, and each command, file-change, Tool Call, Reasoning, or
/// Compaction Activity still Active settles with it — interrupted if the Turn
/// was, failed otherwise (ADR 0039) — every command first storing the trailing
/// output its normalizer flushed. Reading the in-flight set from the Session's own snapshot rather
/// than from the caller keeps every settle path equivalent, including the ones
/// that never reach the Provider actor holding that Turn. A Turn the Provider
/// completes has nothing in flight — a Provider that leaves a stream open is
/// refused its completion — so this settles nothing on that path; a
/// Continuation settled early by the next delivered Prompt is the completion
/// that can still find streams open.
pub(super) fn settle_in_flight_changes(
    snapshot: &SessionSnapshot,
    turn_id: TurnId,
    turn_status: TurnStatus,
    mut trailing_output: TrailingCommandOutput,
    interventions: OpenInterventions,
) -> Vec<SessionChange> {
    // Work an interrupt cut off was asked to stop; work a Turn left running
    // when it settled any other way went wrong with it (ADR 0039).
    let settled = if turn_status == TurnStatus::Interrupted {
        ActivityStatus::Interrupted
    } else {
        ActivityStatus::Failed
    };
    let mut changes = Vec::new();
    changes.extend(
        snapshot
            .messages
            .iter()
            .filter(|message| {
                message.turn_id == turn_id
                    && message.role == MessageRole::Agent
                    && message.status == MessageStatus::Streaming
            })
            .map(|message| SessionChange::MessageCompleted {
                message_id: message.id,
            }),
    );
    for activity in &snapshot.activities {
        if activity.turn_id() != Some(turn_id) {
            continue;
        }
        match activity {
            Activity::Approval {
                id,
                outcome:
                    outcome @ (ApprovalOutcome::Pending
                    | ApprovalOutcome::SubmissionRejected
                    | ApprovalOutcome::Submitting),
                ..
            } => changes.push(SessionChange::ApprovalSettled {
                activity_id: *id,
                outcome: interventions.approval_outcome(*outcome),
                decision: None,
            }),
            Activity::Questionnaire {
                id,
                outcome:
                    outcome @ (QuestionnaireOutcome::Pending
                    | QuestionnaireOutcome::SubmissionRejected
                    | QuestionnaireOutcome::Submitting),
                ..
            } => changes.push(SessionChange::QuestionnaireSettled {
                activity_id: *id,
                outcome: interventions.questionnaire_outcome(*outcome),
                answer: None,
                author: None,
                settled_at: None,
            }),
            Activity::Command {
                id,
                status: ActivityStatus::Active,
                ..
            } => {
                if let Some(output) = trailing_output.remove(id) {
                    changes.extend(command_output_changes(*id, output));
                }
                changes.push(SessionChange::CommandStatusChanged {
                    activity_id: *id,
                    status: settled,
                    exit_status: None,
                });
            }
            Activity::FileChange {
                id,
                status: ActivityStatus::Active,
                ..
            } => changes.push(SessionChange::FileChangeStatusChanged {
                activity_id: *id,
                status: settled,
            }),
            Activity::ToolCall {
                id,
                status: ActivityStatus::Active,
                ..
            } => changes.push(SessionChange::ToolCallStatusChanged {
                activity_id: *id,
                status: settled,
                // No result came back, so no part of one was left out, and
                // it holds no Picture (ADR-0088).
                omitted_parts: 0,
                pictures: Vec::new(),
            }),
            Activity::Reasoning {
                id,
                status: ActivityStatus::Active,
                ..
            } => changes.push(SessionChange::ReasoningStatusChanged {
                activity_id: *id,
                status: settled,
                // Only the Provider actor timed the block, and a Turn that
                // settles this way never reported the block finishing, so
                // there is no duration to record.
                duration_ms: None,
            }),
            Activity::Compaction {
                id,
                status: ActivityStatus::Active,
                ..
            } => changes.push(SessionChange::CompactionSettled {
                activity_id: *id,
                status: settled,
                // The Provider never reported how it ended, so it reports no
                // Context Fill either: the commit keeps what the Compaction
                // already knew, as it does for any settle that reports none. It
                // left no summary.
                before_tokens: None,
                after_tokens: None,
                error: None,
                summary: None,
                summary_truncated: false,
            }),
            // A Subagent row is deliberately left standing: a Subagent may
            // outlive the Turn that spawned it (ADR 0015), so its row settles
            // only on the Provider's own settle signal — or when the
            // connection carrying it is torn down, which the orchestrator
            // settles route by route.
            _ => {}
        }
    }
    changes
}

/// The one record of a Turn that failed: every stream it left in flight
/// settled, an Error Activity saying why, and the Turn itself Failed. A live
/// failure leaves `settled_at` to the commit's clock; a Turn found still open
/// at the next start carries the moment it last showed work, since the commit
/// that settles it runs long after the work ended (ADR 0029).
pub(super) fn fail_turn_changes(
    snapshot: &SessionSnapshot,
    turn_id: TurnId,
    trailing_output: TrailingCommandOutput,
    message: String,
    settled_at: Option<SessionTimestamp>,
    interventions: OpenInterventions,
) -> Vec<SessionChange> {
    let mut changes = settle_in_flight_changes(
        snapshot,
        turn_id,
        TurnStatus::Failed,
        trailing_output,
        interventions,
    );
    changes.extend([
        SessionChange::ActivityAdded {
            activity: Activity::Error {
                id: ActivityId::new(),
                turn_id,
                text: message,
            },
        },
        SessionChange::TurnStatusChanged {
            turn_id,
            status: TurnStatus::Failed,
            settled_at,
        },
    ]);
    changes
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::protocol::{
        Message, MessageId, ModelAvailability, PromptId, Session, SessionId, SessionRevision,
        SessionStatus, TranscriptItem, Workspace,
    };

    use super::*;

    fn settling_snapshot(
        turn_id: TurnId,
        activities: Vec<Activity>,
        messages: Vec<Message>,
    ) -> SessionSnapshot {
        SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            title: String::new(),
            title_pending: false,
            icon: None,
            session: Session {
                pending_move: None,
                checkout: None,
                context_fill: None,
                prompt_cache: None,
                id: SessionId::new(),
                execution_directory: crate::protocol::ExecutionDirectory {
                    path: PathBuf::from("/workspace"),
                },
                workspace: Workspace::directory(PathBuf::from("/workspace")),
                agent_selection: None,
                agent_selection_availability: ModelAvailability::Available,
                approval_posture: None,
                status: SessionStatus::Active,
                working_since: None,
                monitoring_since: None,
                parent: None,
                remote_parent: None,
            },
            revision: SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: vec![Turn {
                id: turn_id,
                prompt_id: Some(PromptId::new()),
                compaction_requested: None,
                agent: None,
                status: TurnStatus::Active,
                started_at: None,
                settled_at: None,
                last_output_at: None,
                usage: None,
                cost: None,
                cost_basis: None,
                cost_details: None,
                model_shares: Vec::new(),
            }],
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: crate::protocol::SessionRevision(0),
            watches: Vec::new(),
            waiting_on_subagents: None,
            running_subagents: 0,
            current_model: None,
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            transcript: messages
                .iter()
                .map(|message| TranscriptItem::Message {
                    message_id: message.id,
                })
                .chain(activities.iter().map(|activity| TranscriptItem::Activity {
                    activity_id: activity.id(),
                }))
                .collect(),
            messages,
            activities,
            attachments: Vec::new(),
            queued_delegations: 0,
        }
    }

    fn command(turn_id: TurnId, status: ActivityStatus) -> Activity {
        Activity::Command {
            read: None,
            id: ActivityId::new(),
            turn_id,
            status,
            command: "report progress".to_owned(),
            cwd: None,
            output: String::new(),
            output_truncated: false,
            exit_status: None,
        }
    }

    #[test]
    fn settling_a_turn_terminates_the_in_flight_streams_its_snapshot_still_shows() {
        let turn_id = TurnId::new();
        let running = command(turn_id, ActivityStatus::Active);
        let file_change = Activity::FileChange {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            changes: Vec::new(),
            diff_summary: None,
        };
        let streaming = Message {
            id: MessageId::new(),
            turn_id,
            role: MessageRole::Agent,
            status: MessageStatus::Streaming,
            content: String::new(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        };
        let snapshot = settling_snapshot(
            turn_id,
            vec![running.clone(), file_change.clone()],
            vec![streaming.clone()],
        );

        let changes = settle_in_flight_changes(
            &snapshot,
            turn_id,
            TurnStatus::Completed,
            TrailingCommandOutput::new(),
            OpenInterventions::TurnEnded,
        );

        assert_eq!(
            changes,
            vec![
                SessionChange::MessageCompleted {
                    message_id: streaming.id,
                },
                SessionChange::CommandStatusChanged {
                    activity_id: running.id(),
                    status: ActivityStatus::Failed,
                    exit_status: None,
                },
                SessionChange::FileChangeStatusChanged {
                    activity_id: file_change.id(),
                    status: ActivityStatus::Failed,
                },
            ]
        );
    }

    #[test]
    fn settling_an_interrupted_turn_interrupts_the_work_it_left_running() {
        let turn_id = TurnId::new();
        let running = command(turn_id, ActivityStatus::Active);
        let file_change = Activity::FileChange {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            changes: Vec::new(),
            diff_summary: None,
        };
        let tool_call = Activity::ToolCall {
            read: None,
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            name: "search".to_owned(),
            server: None,
            input: String::new(),
            input_truncated: false,
            output: String::new(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            progress: None,
        };
        let reasoning = Activity::Reasoning {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            title: None,
            content: "Reading it.".to_owned(),
            content_truncated: false,
            duration_ms: None,
        };
        let snapshot = settling_snapshot(
            turn_id,
            vec![
                running.clone(),
                file_change.clone(),
                tool_call.clone(),
                reasoning.clone(),
            ],
            Vec::new(),
        );

        let changes = settle_in_flight_changes(
            &snapshot,
            turn_id,
            TurnStatus::Interrupted,
            TrailingCommandOutput::new(),
            OpenInterventions::TurnEnded,
        );

        assert_eq!(
            changes,
            vec![
                SessionChange::CommandStatusChanged {
                    activity_id: running.id(),
                    status: ActivityStatus::Interrupted,
                    exit_status: None,
                },
                SessionChange::FileChangeStatusChanged {
                    activity_id: file_change.id(),
                    status: ActivityStatus::Interrupted,
                },
                SessionChange::ToolCallStatusChanged {
                    activity_id: tool_call.id(),
                    status: ActivityStatus::Interrupted,
                    omitted_parts: 0,
                    pictures: Vec::new(),
                },
                SessionChange::ReasoningStatusChanged {
                    activity_id: reasoning.id(),
                    status: ActivityStatus::Interrupted,
                    duration_ms: None,
                },
            ]
        );
    }

    #[test]
    fn settling_a_turn_stores_flushed_command_output_before_the_command_settles() {
        let turn_id = TurnId::new();
        let running = command(turn_id, ActivityStatus::Active);
        let snapshot = settling_snapshot(turn_id, vec![running.clone()], Vec::new());

        let changes = settle_in_flight_changes(
            &snapshot,
            turn_id,
            TurnStatus::Completed,
            TrailingCommandOutput::from([(
                running.id(),
                NormalizedText {
                    content: "progress 90%".to_owned(),
                    truncated: false,
                },
            )]),
            OpenInterventions::TurnEnded,
        );

        assert_eq!(
            changes,
            vec![
                SessionChange::CommandOutputAppended {
                    activity_id: running.id(),
                    content: "progress 90%".to_owned(),
                },
                SessionChange::CommandStatusChanged {
                    activity_id: running.id(),
                    status: ActivityStatus::Failed,
                    exit_status: None,
                },
            ]
        );
    }

    #[test]
    fn settling_a_turn_stores_the_truncation_its_flushed_output_reached() {
        let turn_id = TurnId::new();
        let running = command(turn_id, ActivityStatus::Active);
        let snapshot = settling_snapshot(turn_id, vec![running.clone()], Vec::new());

        let changes = settle_in_flight_changes(
            &snapshot,
            turn_id,
            TurnStatus::Completed,
            TrailingCommandOutput::from([(
                running.id(),
                NormalizedText {
                    content: "as much as the cap held".to_owned(),
                    truncated: true,
                },
            )]),
            OpenInterventions::TurnEnded,
        );

        assert_eq!(
            changes,
            vec![
                SessionChange::CommandOutputAppended {
                    activity_id: running.id(),
                    content: "as much as the cap held".to_owned(),
                },
                SessionChange::CommandOutputTruncated {
                    activity_id: running.id(),
                },
                SessionChange::CommandStatusChanged {
                    activity_id: running.id(),
                    status: ActivityStatus::Failed,
                    exit_status: None,
                },
            ]
        );
    }

    #[test]
    fn settling_a_turn_settles_the_compaction_it_left_running_reporting_no_context_fill() {
        let turn_id = TurnId::new();
        let compaction = Activity::Compaction {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            trigger: crate::protocol::CompactionTrigger::Automatic,
            instructions: None,
            before_tokens: Some(182_000),
            after_tokens: None,
            error: None,
            summary: None,
            summary_truncated: false,
        };
        let snapshot = settling_snapshot(turn_id, vec![compaction.clone()], Vec::new());

        for (turn_status, settled) in [
            (TurnStatus::Interrupted, ActivityStatus::Interrupted),
            (TurnStatus::Failed, ActivityStatus::Failed),
            (TurnStatus::Completed, ActivityStatus::Failed),
        ] {
            assert_eq!(
                settle_in_flight_changes(
                    &snapshot,
                    turn_id,
                    turn_status,
                    TrailingCommandOutput::new(),
                    OpenInterventions::TurnEnded,
                ),
                vec![SessionChange::CompactionSettled {
                    activity_id: compaction.id(),
                    status: settled,
                    // What it keeps of the reading it began from is the
                    // commit's to say, as for any settle reporting none.
                    before_tokens: None,
                    after_tokens: None,
                    error: None,
                    summary: None,
                    summary_truncated: false,
                }],
                "a Turn settling {turn_status:?} settles its Compaction {settled:?}"
            );
        }
    }

    #[test]
    fn settling_a_turn_fails_the_reasoning_it_left_unfinished_without_a_duration() {
        let turn_id = TurnId::new();
        let reasoning = Activity::Reasoning {
            id: ActivityId::new(),
            turn_id,
            status: ActivityStatus::Active,
            title: Some("Inspecting the seam".to_owned()),
            content: "Reading it.".to_owned(),
            content_truncated: false,
            duration_ms: None,
        };
        let snapshot = settling_snapshot(turn_id, vec![reasoning.clone()], Vec::new());

        let changes = settle_in_flight_changes(
            &snapshot,
            turn_id,
            TurnStatus::Completed,
            TrailingCommandOutput::new(),
            OpenInterventions::TurnEnded,
        );

        assert_eq!(
            changes,
            vec![SessionChange::ReasoningStatusChanged {
                activity_id: reasoning.id(),
                status: ActivityStatus::Failed,
                duration_ms: None,
            }]
        );
    }

    #[test]
    fn settling_a_turn_leaves_settled_streams_and_other_turns_alone() {
        let turn_id = TurnId::new();
        let other_turn_id = TurnId::new();
        let settled = command(turn_id, ActivityStatus::Completed);
        let elsewhere = command(other_turn_id, ActivityStatus::Active);
        let completed = Message {
            id: MessageId::new(),
            turn_id,
            role: MessageRole::Agent,
            status: MessageStatus::Completed,
            content: "done".to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        };
        let user = Message {
            id: MessageId::new(),
            turn_id,
            role: MessageRole::User,
            status: MessageStatus::Completed,
            content: "report progress".to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        };
        let snapshot = settling_snapshot(
            turn_id,
            vec![settled.clone(), elsewhere.clone()],
            vec![user, completed],
        );

        let changes = settle_in_flight_changes(
            &snapshot,
            turn_id,
            TurnStatus::Completed,
            TrailingCommandOutput::from([(
                settled.id(),
                NormalizedText {
                    content: "lost".to_owned(),
                    truncated: false,
                },
            )]),
            OpenInterventions::TurnEnded,
        );

        assert!(
            changes.is_empty(),
            "a Turn with nothing in flight settles nothing: {changes:?}"
        );
    }

    #[tokio::test]
    async fn only_a_turn_an_interrupt_from_above_found_working_and_that_settled_stopped_reads_as_stopped_by_it()
     {
        use crate::protocol::{
            AgentId, AgentSelection, CreateSessionRequest, InitialPrompt, ModelId, ProviderId,
        };
        use crate::sessions::{BrokeredSpawn, DeliveredTurnStatus, StoreOutcome};
        use crate::storage::{StorageRepository, StorageWriter};

        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(data_dir.path()).await.unwrap();
        let (writer, storage) = StorageWriter::spawn(repository);
        let sessions =
            SessionStore::new(Default::default(), storage, Vec::new(), Default::default());
        let StoreOutcome::Created(caller) = sessions
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: crate::protocol::ExecutionDirectory {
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
        let caller_turn = sessions
            .deliver_prompt(
                caller_id,
                caller.prompts[0].id,
                None,
                DeliveredTurnStatus::Active,
            )
            .unwrap()
            .expect("the caller has no other Turn")
            .turn_id;
        let selection = AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-5.5"),
            options: Vec::new(),
        };
        let spawn = |name: &str| {
            sessions
                .spawn_brokered_subagent(
                    caller_id,
                    BrokeredSpawn {
                        selection: selection.clone(),
                        name: name.to_owned(),
                        description: "Survey the seams".to_owned(),
                        delegation: NormalizedText {
                            content: "Survey the seams.".to_owned(),
                            truncated: false,
                        },
                        location: None,
                    },
                )
                .unwrap()
        };
        let stopped = spawn("Researcher");
        let finished = spawn("Reviewer");
        let settle = |session_id, turn_id, outcome| {
            sessions
                .finish_provider_turn(session_id, turn_id, outcome)
                .unwrap();
        };
        let stopped_by_ancestor = |session_id, turn_id| {
            sessions
                .state
                .lock()
                .unwrap()
                .stopped_by_ancestor(session_id, turn_id)
        };

        sessions.mark_stopped_by_ancestor(&[stopped.session_id, finished.session_id]);
        assert!(
            !stopped_by_ancestor(stopped.session_id, stopped.turn_id),
            "a Turn still working has not been stopped yet"
        );
        assert!(
            !stopped_by_ancestor(caller_id, caller_turn),
            "and only the Sessions the interrupt was carried down to are marked"
        );

        settle(
            stopped.session_id,
            stopped.turn_id,
            ProviderTurnOutcome::Interrupted {
                trailing_output: TrailingCommandOutput::new(),
            },
        );
        settle(
            finished.session_id,
            finished.turn_id,
            ProviderTurnOutcome::Completed {
                trailing_output: TrailingCommandOutput::new(),
            },
        );
        assert!(
            stopped_by_ancestor(stopped.session_id, stopped.turn_id),
            "the Turn the interrupt found working, settled stopped, was stopped from above"
        );
        assert!(
            !stopped_by_ancestor(finished.session_id, finished.turn_id),
            "one that completed on its own before the stop reached it was stopped by nothing"
        );

        let continuation = sessions
            .begin_continuation(
                stopped.session_id,
                AgentIdentity {
                    agent: AgentId::new("codex-agent"),
                    selection: selection.clone(),
                },
            )
            .unwrap();
        settle(
            stopped.session_id,
            continuation,
            ProviderTurnOutcome::Interrupted {
                trailing_output: TrailingCommandOutput::new(),
            },
        );
        assert!(
            !stopped_by_ancestor(stopped.session_id, continuation),
            "a later Turn stopped on its own was not stopped from above"
        );
        assert!(
            stopped_by_ancestor(stopped.session_id, stopped.turn_id),
            "and the earlier Turn keeps its answer"
        );
        writer.shutdown().await.unwrap();
    }
}
