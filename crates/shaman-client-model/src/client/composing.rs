//! The composer's modes and the interrupt, as the model sequences them over
//! the open Session and the claim.

use std::time::Instant;

use shaman_protocol::{
    ActivityStatus, PromptId, SessionReference, SessionTimestamp, TurnId, TurnStatus,
};

use super::ClientModel;
use crate::{
    keys::{
        ComposerAct, ComposerButton, ComposerMode, INTERRUPT_CONFIRMATION_TIMEOUT, InterruptStage,
        InterruptTarget, Interrupted, Moment, QueuedPromptStep, interrupt_guidance,
    },
    submission::ProvisionalSession,
    transcript::{FoldStep, streams_live_output},
};

#[cfg(test)]
mod tests;

impl ClientModel {
    /// Which of the composer's modes holds the keys.
    pub fn composer_mode(&self) -> ComposerMode {
        self.keys.mode()
    }

    /// Whether the interrupt's first press stands, waiting on its second.
    pub fn interrupt_armed(&self) -> bool {
        self.keys.confirming()
    }

    /// When the interrupt's first press lapses unless the second comes, where
    /// one stands: a Client hands the model a tick at or after it, and the
    /// confirmation is gone.
    pub fn interrupt_lapses_at(&self) -> Option<Instant> {
        match self.keys.mode() {
            ComposerMode::InterruptConfirmation { armed_at, .. } => {
                Some(armed_at + INTERRUPT_CONFIRMATION_TIMEOUT)
            }
            _ => None,
        }
    }

    /// What the reader is told of an interrupt armed, its key said as
    /// `binding`, where one is: offered as stopping where it reaches a
    /// Monitoring Session's Watches alone. `sessions_beneath_working` is the
    /// Client's half of what keeps the Session going, as for
    /// [`Self::interrupt_target`].
    pub fn interrupt_armed_said(
        &self,
        binding: &str,
        sessions_beneath_working: bool,
    ) -> Option<String> {
        self.interrupt_armed().then(|| {
            let stops_watches =
                self.interrupt_target(sessions_beneath_working) == Some(InterruptTarget::Watches);
            interrupt_guidance(InterruptStage::Armed, stops_watches, binding)
        })
    }

    /// Whether the reader's interrupt is held for the Session the Provisional
    /// Session asked for: confirmed while there was nothing yet to send it to,
    /// it travels with that Session's arrival.
    fn interrupt_held_for_claim(&self) -> bool {
        self.provisional()
            .is_some_and(ProvisionalSession::interrupt_intent)
    }

    /// What the reader is told of an interrupt asked for and not yet carried
    /// out, where one is: the one held for the Session the Provisional
    /// Session asked for, said as the interrupt's last stage.
    pub fn interrupt_requested_said(&self) -> Option<String> {
        self.interrupt_held_for_claim()
            .then(|| interrupt_guidance(InterruptStage::Requested, false, ""))
    }

    /// What the composer's one button stands for and whether it can be
    /// pressed. With nothing typed it is Stop wherever there is something to
    /// interrupt, as Esc is, "interrupting" and not to be pressed once that
    /// interrupt is held for a claim, and Retry where the Provisional Session was
    /// refused, since Return asks for it again with the same Prompt; otherwise
    /// it is what Return does with the draft: it steers where a Turn is at
    /// work, and is sent otherwise. It cannot be
    /// pressed where a submission would send nothing: the Session in view is
    /// on its way or failed to open, is a Subagent's, or a Prompt is already
    /// on its way unanswered.
    pub fn composer_button(&self, sessions_beneath_working: bool) -> ComposerButton {
        let target_origin = match self.open.route() {
            Some(route) => &route.origin,
            None => &self.outlook,
        };
        if self.connection.is_unreachable(target_origin) {
            return ComposerButton {
                act: ComposerAct::Send,
                enabled: false,
            };
        }
        let typed = !self.drafts.text(&self.draft_in_view()).trim().is_empty();
        if !typed && self.interrupt_held_for_claim() {
            return ComposerButton {
                act: ComposerAct::Interrupting,
                enabled: false,
            };
        }
        if !typed && self.interrupt_target(sessions_beneath_working).is_some() {
            return ComposerButton {
                act: ComposerAct::Stop {
                    armed: self.interrupt_armed(),
                },
                enabled: true,
            };
        }
        if !typed
            && self
                .provisional()
                .is_some_and(ProvisionalSession::can_manual_retry)
        {
            return ComposerButton {
                act: ComposerAct::Retry,
                enabled: true,
            };
        }
        let act = match self.active_turn_id() {
            Some(_) if self.open_session_steers() => ComposerAct::Steer,
            Some(_) => ComposerAct::Queue,
            None => ComposerAct::Send,
        };
        let subagents = self
            .open
            .snapshot()
            .is_some_and(|snapshot| snapshot.session.parent.is_some());
        let waiting_for_remote = self
            .provisional()
            .is_some_and(|claim| claim.waiting_for_remote().is_some() && !claim.can_manual_retry());
        let enabled = !self.open.is_loading()
            && !subagents
            && !waiting_for_remote
            && self.submissions.pending_prompt_id().is_none();
        ComposerButton { act, enabled }
    }

    /// Gives the keys back to the draft.
    pub(crate) fn close_composer_mode(&mut self) {
        self.keys.close();
    }

    /// The Leader was pressed.
    pub(crate) fn begin_leader(&mut self) {
        self.keys.begin_leader();
    }

    /// The ids of the open route's queued Prompts, in their order.
    pub(super) fn queued_ids(&self) -> Option<Vec<PromptId>> {
        let session_id = self.open.route()?.session_id;
        Some(
            self.queued_prompts(session_id)
                .iter()
                .map(|prompt| prompt.id)
                .collect(),
        )
    }

    /// Hands the keys to the open Session's queued Prompts, the first of them
    /// selected, or back to the draft where none is queued.
    pub(crate) fn open_queued_prompts(&mut self) {
        let queued = self.queued_ids().unwrap_or_default();
        self.keys.open_queue(&queued);
    }

    /// Selects the queued Prompt beside the one selected.
    pub(crate) fn select_queued_prompt(&mut self, step: QueuedPromptStep) {
        let Some(queued) = self.queued_ids() else {
            return;
        };
        self.keys.step_queue(&queued, step);
    }

    /// Leaves the queued Prompts, answering the one selected and the open
    /// Session it is queued in, for the act the reader asked of it.
    pub(crate) fn take_selected_prompt(&mut self) -> Option<(SessionReference, PromptId)> {
        let session = self.open.reference().cloned()?;
        let selected = self.keys.take_selected()?;
        Some((session, selected))
    }

    /// Leaves the queued Prompts as [`Self::take_selected_prompt`] does, for
    /// cancelling: checks that the selected Prompt has been admitted and
    /// clears any stale refusal on the composer line.
    pub(crate) fn take_selected_to_cancel(&mut self) -> Option<(SessionReference, PromptId)> {
        let (_, selected) = self.take_selected_prompt()?;
        self.cancel_queued_prompt(selected)
    }

    /// Leaves the queued Prompts as [`Self::take_selected_prompt`] does, for
    /// editing: cancels the selected Prompt and puts it back into the
    /// composer once cancelled, pushing whatever was being typed into Prompt
    /// history.
    pub(crate) fn take_selected_to_edit(&mut self) -> Option<(SessionReference, PromptId)> {
        let (_, selected) = self.take_selected_prompt()?;
        self.edit_queued_prompt(selected)
    }

    /// Leaves the queued Prompts as [`Self::take_selected_prompt`] does, for
    /// a promotion to steer, answering nothing where the one selected is a
    /// steer its Provider refused: it steers already, and is asked again only
    /// by being taken back and sent anew (ADR 0087).
    pub(crate) fn take_selected_to_promote(&mut self) -> Option<(SessionReference, PromptId)> {
        let (session, selected) = self.take_selected_prompt()?;
        let can_promote = self
            .queued_prompts(session.session_id)
            .iter()
            .any(|prompt| prompt.id == selected && prompt.steerable());
        if can_promote {
            self.clear_composer_line();
            Some((session, selected))
        } else {
            self.say_no_steer();
            None
        }
    }

    /// Whether Subagents keep the open Session going: the working Subagents
    /// its snapshot shows, or, while a Session is open, those of the Sessions
    /// the Client lists beneath it.
    pub(super) fn subagents_working(&self, sessions_beneath_working: bool) -> bool {
        if self.open.route().is_none() {
            return false;
        }
        sessions_beneath_working
            || self.open.snapshot().is_some_and(|snapshot| {
                snapshot.activities.iter().any(|activity| {
                    matches!(
                        activity,
                        shaman_protocol::Activity::Subagent {
                            status: ActivityStatus::Active,
                            ..
                        }
                    )
                })
            })
    }

    /// Says why nothing steers, where the open Session's Provider takes no
    /// steer at all.
    pub(crate) fn say_no_steer(&mut self) {
        if self.open_session_steers() {
            return;
        }
        let provider = self
            .open_session_provider_name()
            .unwrap_or_else(|| "This session's provider".to_owned());
        self.say(format!(
            "{provider} takes no steer, so queued prompts wait for the turn to end"
        ));
    }

    /// Whether a Prompt may steer one of the open Session's Turns already
    /// running, as its Provider's catalog declares; where none says, it may,
    /// leaving its Server to answer.
    pub fn open_session_steers(&self) -> bool {
        self.open_session_capabilities()
            .is_none_or(|capabilities| capabilities.supports_steer)
    }

    pub(crate) fn active_turn_id(&self) -> Option<TurnId> {
        self.open
            .snapshot()?
            .turns
            .iter()
            .find(|turn| turn.status == TurnStatus::Active)
            .map(|turn| turn.id)
    }

    /// What an interrupt would reach here, and `None` where the gesture has
    /// nothing to stop and the key stays inert — including while the open
    /// Session's Remote is Unreachable, since nothing of its work is known to
    /// be current and no stop can reach it.
    ///
    /// A Session Working for a Prompt it has not delivered is one of them: the
    /// interrupt withdraws that Prompt rather than stopping a Turn that does not
    /// exist. So is a Provisional Session, whose claim the reader may give up
    /// before the Server has answered at all.
    /// `sessions_beneath_working` is the Client's half of whether Subagents
    /// keep the Session going: the Sessions it lists beneath the open one,
    /// which count only while a Session is open.
    pub fn interrupt_target(&self, sessions_beneath_working: bool) -> Option<InterruptTarget> {
        if self.open_session_unreachable_remote().is_some() {
            return None;
        }
        if let Some(turn_id) = self.active_turn_id() {
            return Some(InterruptTarget::Turn(turn_id));
        }
        if self.subagents_working(sessions_beneath_working) {
            return Some(InterruptTarget::Subagents);
        }
        if self
            .provisional()
            .is_some_and(|claim| !claim.refused() && claim.waiting_for_remote().is_none())
            && !self.connection.is_unreachable(&self.outlook)
        {
            return Some(InterruptTarget::Prompt);
        }
        let snapshot = self.open.snapshot()?;
        if snapshot.working_since().is_some() {
            return Some(InterruptTarget::Prompt);
        }
        if snapshot.monitoring_since().is_some() {
            return Some(InterruptTarget::Watches);
        }
        snapshot
            .session
            .pending_move
            .is_some()
            .then_some(InterruptTarget::PendingMove)
    }

    /// The first press of the interrupt: the confirmation is armed where there
    /// is anything to stop. The gesture reaches whatever the Session is
    /// Working for: the active Turn, the Subagents that outlived it, or the
    /// Prompt it has admitted and not delivered; or else its Watches, or what
    /// a pending Move waits on. With none of them there is nothing to stop and
    /// the key stays inert.
    pub(crate) fn request_interrupt(&mut self, moment: Moment) {
        // A claim that has already taken the reader's confirmation is waiting
        // on the Session to send it to; asking again would arm a gesture that
        // has nothing left to say.
        if self
            .provisional()
            .is_some_and(ProvisionalSession::interrupt_intent)
        {
            return;
        }
        if let Some(target) = self.interrupt_target(moment.sessions_beneath_working) {
            self.keys.arm_interrupt(target, moment.now);
        }
    }

    /// The second press of the interrupt, which carries it out where its
    /// confirmation still stands, and is a first press again where it does
    /// not.
    pub(crate) fn confirm_interrupt(&mut self, moment: Moment) -> Interrupted {
        // Validate at the action boundary as well as on presentation ticks: a
        // delayed second Esc must not interrupt merely because the run loop
        // had no opportunity to draw between the two presses.
        self.settle_composer_mode(moment);
        let confirming = self.keys.confirming();
        // Worktree preparation precedes Prompt admission. Confirming Escape in
        // this phase cancels only this client attempt: Git may safely finish in
        // its spawned task, but its late result no longer has a matching
        // submission and therefore cannot dispatch Session creation.
        if confirming && let Some(claim) = self.withdraw_preparing_claim() {
            self.keys.close();
            return Interrupted::Withdrew(claim);
        }
        // A claim has no Session to interrupt yet. The intent is recorded and
        // travels with the Session's arrival, so the reader's second Escape
        // means what it said even though nothing could be sent when they made
        // it.
        if self.provisional().is_some() {
            if confirming {
                self.keys.close();
                self.submissions.hold_claim_interrupt();
            } else {
                self.request_interrupt(moment);
            }
            return Interrupted::Nothing;
        }
        let (Some(session), ComposerMode::InterruptConfirmation { turn_id, .. }) =
            (self.open.reference().cloned(), self.keys.mode())
        else {
            // This press was routed as a confirmation from the mode visible
            // before expiry was reconciled. It becomes the first press of a
            // fresh two-step gesture instead of interrupting late.
            self.request_interrupt(moment);
            return Interrupted::Nothing;
        };
        let target = self.interrupt_target(moment.sessions_beneath_working);
        self.keys.close();
        if let Some(turn_id) = turn_id {
            self.keep_interrupted_turn_open(turn_id);
        } else if target == Some(InterruptTarget::Watches) {
            let stop = self
                .open
                .snapshot()
                .and_then(|snapshot| snapshot.monitoring_since())
                .map(|since| (session.clone(), since));
            self.keys.request_watch_stop(stop);
        } else if target != Some(InterruptTarget::PendingMove) {
            self.await_withdrawal(&session, None);
        }
        Interrupted::Session(session)
    }

    /// Keeps the reader's place in the Turn they just interrupted. They were
    /// watching that work, so neither disclosure axis may close over it: the
    /// Turn Fold the Turn is about to settle into opens ahead of the Settle,
    /// and every Activity still Active opens behind it — a command or Tool
    /// Call to its Peek, the tail the reader was watching stream, and
    /// everything else in full. A member of a collapsed Group stays behind its
    /// header, and opens at that step once the reader opens it.
    fn keep_interrupted_turn_open(&mut self, turn_id: TurnId) {
        let Some(reference) = self.open.reference().cloned() else {
            return;
        };
        let active = self
            .open
            .snapshot()
            .map(|snapshot| {
                snapshot
                    .activities
                    .iter()
                    .filter(|activity| {
                        activity.turn_id() == Some(turn_id)
                            && activity.status() == Some(ActivityStatus::Active)
                    })
                    .map(|activity| (activity.id(), streams_live_output(activity)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let view = self.hold_view(reference);
        view.expand_turn(turn_id);
        for (activity_id, streams_output) in active {
            if streams_output {
                view.set_fold_step(activity_id, FoldStep::Peek);
            } else {
                view.expand_activity(activity_id);
            }
        }
    }

    /// Gives the keys back to the draft where what held them no longer
    /// stands: a queued Prompt no longer queued gives way to the first still
    /// queued, and an interrupt's confirmation stands only while what it
    /// would stop is still running and its time has not run out. A Client
    /// whose clock comes round on an interrupt armed too long hands it the
    /// moment, settling nothing else, as a tick would besides.
    pub fn settle_composer_mode(&mut self, moment: Moment) {
        let queued = self.open.projection().map(|open| {
            self.queued_prompts(open.session_id())
                .iter()
                .map(|prompt| prompt.id)
                .collect::<Vec<_>>()
        });
        self.keys.settle_queue(queued.as_deref());
        let target = self.interrupt_target(moment.sessions_beneath_working);
        // The confirmation stands only while what it would stop is still
        // running and reachable: the Turn it named, or — for the interrupt
        // owed to Subagents alone — any Subagent still working.
        self.keys.settle_interrupt(
            |turn_id| match turn_id {
                Some(turn_id) => target == Some(InterruptTarget::Turn(turn_id)),
                None => matches!(
                    target,
                    Some(
                        InterruptTarget::Subagents
                            | InterruptTarget::Prompt
                            | InterruptTarget::Watches
                            | InterruptTarget::PendingMove
                    )
                ),
            },
            moment.now,
        );
    }

    /// Whether the reader has confirmed stopping the Watches of the Monitoring
    /// `session` has been doing since `since`, so its Working Indicator says
    /// the stop is under way rather than offering it again.
    pub fn watch_stop_requested(
        &self,
        session: &SessionReference,
        since: SessionTimestamp,
    ) -> bool {
        self.keys.watch_stop_requested(session, since)
    }

    /// A Watch stop that failed stopped nothing, so the gesture is offered
    /// again.
    pub(crate) fn forget_watch_stop(&mut self) {
        self.keys.request_watch_stop(None);
    }
}
