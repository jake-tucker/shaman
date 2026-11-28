//! Which of the composer's modes holds the keys: the draft itself, the
//! queued Prompts the reader walks to promote or take one back, or the
//! confirmation an interrupt asks for before it is sent; and, for a Client
//! with a Leader, the moment between the Leader and the key that follows it.
//! Which surface holds the keys beyond the composer — the Sidebar, the Aside,
//! whatever stands over the main view — is still each surface's own, until
//! each moves to the model; a Client's own focus says which control inside a
//! surface does.
//!
//! The interrupt is here too: what it would reach, the confirmation it asks
//! for, and what confirming it asks of the Session.

use std::time::{Duration, Instant};

use shaman_protocol::{
    ActivityStatus, PromptId, SessionReference, SessionTimestamp, TurnId, TurnStatus,
};

use crate::{client::ClientModel, submission::ProvisionalSession, transcript::streams_live_output};

#[cfg(test)]
mod tests;

/// How long an interrupt's confirmation stands before the next press is a
/// first press again.
pub const INTERRUPT_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(5);

/// Which of the composer's modes holds the keys.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CommandMode {
    #[default]
    Composer,
    /// The Leader was pressed and the key that follows it is awaited.
    Leader,
    QueuedPrompts {
        selected: PromptId,
    },
    InterruptConfirmation {
        /// The active Turn the interrupt will reach, kept so the reader's
        /// place in it survives the settle — or `None` when only working
        /// Subagents keep the Session going and the interrupt is theirs.
        turn_id: Option<TurnId>,
        armed_at: Instant,
    },
}

/// What the interrupt gesture would reach.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptTarget {
    Turn(TurnId),
    Subagents,
    /// A Prompt admitted and not yet delivered — including one this client has
    /// only claimed, with no Session to send anything to yet. Interrupting
    /// withdraws it instead of stopping a Turn.
    Prompt,
    /// Nothing is Working, but the Session is Monitoring: interrupting stops
    /// the Watches it waits on, and settles nothing (ADR 0030).
    Watches,
    /// Nothing reads as at work, but a Move is pending: all that can hold it
    /// is a Continuation owed, which interrupting stands down (ADR 0059).
    PendingMove,
}

/// Which neighbour a queued Prompt selection command moves to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueuedPromptStep {
    Previous,
    Next,
}

/// What the work an interrupt would reach stands on beyond the open
/// Session's own snapshot, which a Client hands in with each act that reads
/// it: whether the Sessions it lists beneath the open one, its Subagents
/// among them, have any working, and the moment the act is asked at.
#[derive(Clone, Copy, Debug)]
pub struct InterruptReach {
    pub subagents_working: bool,
    pub now: Instant,
}

/// What confirming an interrupt came to.
#[derive(Clone, Debug)]
pub(crate) enum Interrupted {
    /// Nothing is sent: the press armed the confirmation afresh, or a claim
    /// with no Session yet holds the interrupt for when one arrives.
    Nothing,
    /// The claim was still preparing its Worktree and is given up, its Prompt
    /// back in the Landing's draft.
    Withdrew(ProvisionalSession),
    /// Interrupt `session`.
    Session(SessionReference),
}

/// What the composer's modes hold of the open Session.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keys {
    mode: CommandMode,
    /// The Monitoring Session whose Watches the reader has confirmed stopping,
    /// with when that Monitoring began. The stop settles nothing itself — the
    /// Session stops Monitoring once the Watches settle — so the Working
    /// Indicator says the stop is under way until then. Keyed by the reading
    /// it was confirmed against, so Monitoring that ends and begins again
    /// offers the gesture afresh.
    watch_stop: Option<(SessionReference, SessionTimestamp)>,
}

impl ClientModel {
    /// Which of the composer's modes holds the keys.
    pub fn command_mode(&self) -> CommandMode {
        self.keys.mode
    }

    /// Gives the keys back to the draft.
    pub fn close_command_mode(&mut self) {
        self.keys.mode = CommandMode::Composer;
    }

    /// The Leader was pressed.
    pub(crate) fn begin_leader(&mut self) {
        self.keys.mode = CommandMode::Leader;
    }

    /// Hands the keys to the open Session's queued Prompts, the first of them
    /// selected, or back to the draft where none is queued.
    pub(crate) fn open_queued_prompts(&mut self) {
        let Some(session_id) = self.open.route().map(|route| route.session_id) else {
            self.keys.mode = CommandMode::Composer;
            return;
        };
        self.keys.mode =
            self.queued_prompts(session_id)
                .first()
                .map_or(CommandMode::Composer, |prompt| CommandMode::QueuedPrompts {
                    selected: prompt.id,
                });
    }

    /// Selects the queued Prompt beside the one selected.
    pub(crate) fn select_queued_prompt(&mut self, step: QueuedPromptStep) {
        let (Some(session_id), CommandMode::QueuedPrompts { selected }) = (
            self.open.route().map(|route| route.session_id),
            self.keys.mode,
        ) else {
            return;
        };
        let queued = self.queued_prompts(session_id);
        let Some(index) = queued.iter().position(|prompt| prompt.id == selected) else {
            return;
        };
        let next = match step {
            QueuedPromptStep::Previous => index.saturating_sub(1),
            QueuedPromptStep::Next => (index + 1).min(queued.len().saturating_sub(1)),
        };
        self.keys.mode = CommandMode::QueuedPrompts {
            selected: queued[next].id,
        };
    }

    /// Leaves the queued Prompts, answering the one selected and the open
    /// Session it is queued in, for the act the reader asked of it.
    pub(crate) fn take_selected_prompt(&mut self) -> Option<(SessionReference, PromptId)> {
        let (Some(session), CommandMode::QueuedPrompts { selected }) =
            (self.open.reference().cloned(), self.keys.mode)
        else {
            return None;
        };
        self.keys.mode = CommandMode::Composer;
        Some((session, selected))
    }

    fn active_turn_id(&self) -> Option<TurnId> {
        self.open
            .snapshot()?
            .turns
            .iter()
            .find(|turn| turn.status == TurnStatus::Active)
            .map(|turn| turn.id)
    }

    /// What an interrupt would reach here, and `None` where the gesture has
    /// nothing to stop and the key stays inert.
    ///
    /// A Session Working for a Prompt it has not delivered is one of them: the
    /// interrupt withdraws that Prompt rather than stopping a Turn that does not
    /// exist. So is a Provisional Session, whose claim the reader may give up
    /// before the Server has answered at all.
    pub fn interrupt_target(&self, subagents_working: bool) -> Option<InterruptTarget> {
        if let Some(turn_id) = self.active_turn_id() {
            return Some(InterruptTarget::Turn(turn_id));
        }
        if subagents_working {
            return Some(InterruptTarget::Subagents);
        }
        if self.provisional().is_some_and(|claim| !claim.refused()) {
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
    pub(crate) fn request_interrupt(&mut self, reach: InterruptReach) {
        // A claim that has already taken the reader's confirmation is waiting
        // on the Session to send it to; asking again would arm a gesture that
        // has nothing left to say.
        if self
            .provisional()
            .is_some_and(ProvisionalSession::interrupt_intent)
        {
            return;
        }
        let Some(target) = self.interrupt_target(reach.subagents_working) else {
            return;
        };
        self.keys.mode = CommandMode::InterruptConfirmation {
            turn_id: match target {
                InterruptTarget::Turn(turn_id) => Some(turn_id),
                InterruptTarget::Subagents
                | InterruptTarget::Prompt
                | InterruptTarget::Watches
                | InterruptTarget::PendingMove => None,
            },
            armed_at: reach.now,
        };
    }

    /// The second press of the interrupt, which carries it out where its
    /// confirmation still stands, and is a first press again where it does
    /// not.
    pub(crate) fn confirm_interrupt(&mut self, reach: InterruptReach) -> Interrupted {
        // Validate at the action boundary as well as on presentation ticks: a
        // delayed second Esc must not interrupt merely because the run loop
        // had no opportunity to draw between the two presses.
        self.reconcile_command_mode(reach);
        let confirming = matches!(self.keys.mode, CommandMode::InterruptConfirmation { .. });
        // Worktree preparation precedes Prompt admission. Confirming Escape in
        // this phase cancels only this client attempt: Git may safely finish in
        // its spawned task, but its late result no longer has a matching
        // submission and therefore cannot dispatch Session creation.
        if confirming && let Some(claim) = self.withdraw_preparing_claim() {
            self.keys.mode = CommandMode::Composer;
            return Interrupted::Withdrew(claim);
        }
        // A claim has no Session to interrupt yet. The intent is recorded and
        // travels with the Session's arrival, so the reader's second Escape
        // means what it said even though nothing could be sent when they made
        // it.
        if self.provisional().is_some() {
            if confirming {
                self.keys.mode = CommandMode::Composer;
                self.hold_claim_interrupt();
            } else {
                self.request_interrupt(reach);
            }
            return Interrupted::Nothing;
        }
        let (Some(session), CommandMode::InterruptConfirmation { turn_id, .. }) =
            (self.open.reference().cloned(), self.keys.mode)
        else {
            // This press was routed as a confirmation from the mode visible
            // before expiry was reconciled. It becomes the first press of a
            // fresh two-step gesture instead of interrupting late.
            self.request_interrupt(reach);
            return Interrupted::Nothing;
        };
        let target = self.interrupt_target(reach.subagents_working);
        self.keys.mode = CommandMode::Composer;
        if let Some(turn_id) = turn_id {
            self.keep_interrupted_turn_open(turn_id);
        } else if target == Some(InterruptTarget::Watches) {
            self.request_watch_stop(&session);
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
                view.set_fold_step(activity_id, crate::transcript::FoldStep::Peek);
            } else {
                view.expand_activity(activity_id);
            }
        }
    }

    /// Gives the keys back to the draft where what held them no longer
    /// stands: a queued Prompt no longer queued gives way to the first still
    /// queued, and an interrupt's confirmation stands only while what it
    /// would stop is still running and its time has not run out.
    pub fn reconcile_command_mode(&mut self, reach: InterruptReach) {
        match self.keys.mode {
            CommandMode::QueuedPrompts { selected } => {
                let Some(session_id) = self.open.projection().map(|open| open.session_id()) else {
                    self.keys.mode = CommandMode::Composer;
                    return;
                };
                let queued = self.queued_prompts(session_id);
                if !queued.iter().any(|prompt| prompt.id == selected) {
                    self.keys.mode = queued.first().map_or(CommandMode::Composer, |prompt| {
                        CommandMode::QueuedPrompts {
                            selected: prompt.id,
                        }
                    });
                }
            }
            CommandMode::InterruptConfirmation { turn_id, armed_at } => {
                // The confirmation stands only while what it would stop is
                // still running: the Turn it named, or — for the interrupt
                // owed to Subagents alone — any Subagent still working.
                let still_running = match turn_id {
                    Some(turn_id) => self.active_turn_id() == Some(turn_id),
                    None => matches!(
                        self.interrupt_target(reach.subagents_working),
                        Some(
                            InterruptTarget::Subagents
                                | InterruptTarget::Prompt
                                | InterruptTarget::Watches
                                | InterruptTarget::PendingMove
                        )
                    ),
                };
                let expired =
                    reach.now.saturating_duration_since(armed_at) >= INTERRUPT_CONFIRMATION_TIMEOUT;
                if !still_running || expired {
                    self.keys.mode = CommandMode::Composer;
                }
            }
            CommandMode::Composer | CommandMode::Leader => {}
        }
    }

    /// Whether the reader has confirmed stopping the Watches of the Monitoring
    /// `session` has been doing since `since`, so its Working Indicator says
    /// the stop is under way rather than offering it again.
    pub fn watch_stop_requested(
        &self,
        session: &SessionReference,
        since: SessionTimestamp,
    ) -> bool {
        self.keys
            .watch_stop
            .as_ref()
            .is_some_and(|(requested, at)| requested == session && *at == since)
    }

    /// Remembers that the reader confirmed stopping the open Session's
    /// Watches, against the Monitoring reading they stop.
    fn request_watch_stop(&mut self, session: &SessionReference) {
        self.keys.watch_stop = self
            .open
            .snapshot()
            .and_then(|snapshot| snapshot.monitoring_since())
            .map(|since| (session.clone(), since));
    }

    /// A Watch stop that failed stopped nothing, so the gesture is offered
    /// again.
    pub fn forget_watch_stop(&mut self) {
        self.keys.watch_stop = None;
    }
}
