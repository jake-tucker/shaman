//! Which of the composer's modes holds the keys: the draft itself, the
//! queued Prompts the reader walks to promote or take one back, or the
//! confirmation an interrupt asks for before it is sent; and, for a Client
//! with a Leader, the moment between the Leader and the key that follows it.
//!
//! That is the model's share of which surface holds the keys, and the rest
//! is not the model's yet: the Sidebar's focus moves with the Sidebar's own
//! issue (#861), and the Aside's, an Intervention's and whatever stands over
//! the main view move with each of those surfaces as the desktop app reaches
//! it (slice E). A Client's own focus says which control inside a surface
//! holds them.
//!
//! The Leader is a terminal's, since a window's chord is one key with
//! modifiers (ADR-0084); it sits here because it is one of the composer's
//! modes, which every other mode change gives back to the draft, and a mode
//! held in two places would let the two disagree.
//!
//! The interrupt is here too: what it would reach, the confirmation it asks
//! for, and what confirming it asks of the Session.

use std::time::{Duration, Instant};

use shaman_protocol::{PromptId, SessionReference, SessionTimestamp, TurnId};

#[cfg(test)]
mod tests;

/// How long an interrupt's confirmation stands before the next press is a
/// first press again.
pub(crate) const INTERRUPT_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(5);

/// Which of the composer's modes holds the keys.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ComposerMode {
    #[default]
    Draft,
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

/// What the composer's one button stands for, in a Client that draws one: what Return does with the draft as it
/// stands, or, with nothing typed and something to interrupt, the interrupt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComposerAct {
    /// The draft goes as a Prompt that begins a Turn, or waits for one.
    Send,
    /// The draft steers the Turn at work.
    Steer,
    /// Nothing is typed and there is something to interrupt; `armed` once the
    /// interrupt's first press stands.
    Stop { armed: bool },
    /// Nothing is typed and the Session the Landing's Prompt asked for was
    /// refused: Return asks for it again with the same Prompt.
    Retry,
    /// Nothing is typed and the reader's interrupt is held for the Session the
    /// Provisional Session asked for, which has not arrived to take it: there
    /// is nothing more to press.
    Interrupting,
}

/// The composer's one button: what it stands for, and whether it can be
/// pressed, which it cannot where the model would send nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ComposerButton {
    pub act: ComposerAct,
    pub enabled: bool,
}

/// Where the interrupt gesture stands, as a Client offers it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptStage {
    /// Nothing armed: one press arms it.
    Ready,
    /// One press stands, and a second carries the interrupt out.
    Armed,
    /// The reader has confirmed an interrupt that has nowhere to go yet: it
    /// waits for the Session being created, and is not offered again.
    Requested,
}

/// What a Client says of the interrupt at `stage`, its key said as
/// `binding`: offered as stopping, where what it reaches is a Monitoring
/// Session's Watches and nothing else, and as interrupting otherwise.
pub fn interrupt_guidance(stage: InterruptStage, stops_watches: bool, binding: &str) -> String {
    match (stage, stops_watches) {
        (InterruptStage::Ready, false) => format!("{binding} to interrupt"),
        (InterruptStage::Armed, false) => format!("{binding} again to interrupt"),
        (InterruptStage::Requested, false) => "interrupting…".to_owned(),
        (InterruptStage::Ready, true) => format!("{binding} to stop"),
        (InterruptStage::Armed, true) => format!("{binding} again to stop"),
        (InterruptStage::Requested, true) => "stopping…".to_owned(),
    }
}

/// Which neighbour a queued Prompt selection command moves to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueuedPromptStep {
    Previous,
    Next,
}

/// The moment on the Client's presentation clock an event arrives at, with
/// what the Client alone knows then, since the model has no clock and holds
/// no Subagent tree: whether any of the Sessions it lists beneath the open
/// one in a Sidekick's tree is working. The open Session's own working
/// Subagents the model reads off its snapshot itself, after the event has
/// landed; the Client's half counts only while a Session stays open.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub now: Instant,
    pub sessions_beneath_working: bool,
}

/// What confirming an interrupt came to.
#[derive(Clone, Debug)]
pub(crate) enum Interrupted {
    /// Nothing is sent: the press armed the confirmation afresh, or a claim
    /// with no Session yet holds the interrupt for when one arrives.
    Nothing,
    /// The claim was still preparing its Worktree and is given up, its Prompt
    /// back in the Landing's draft.
    Withdrew(crate::submission::ProvisionalSession),
    /// Interrupt `session`.
    Session(SessionReference),
}

/// What the composer's modes hold.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keys {
    mode: ComposerMode,
    /// The Monitoring Session whose Watches the reader has confirmed stopping,
    /// with when that Monitoring began. The stop settles nothing itself — the
    /// Session stops Monitoring once the Watches settle — so the Working
    /// Indicator says the stop is under way until then. Keyed by the reading
    /// it was confirmed against, so Monitoring that ends and begins again
    /// offers the gesture afresh.
    watch_stop: Option<(SessionReference, SessionTimestamp)>,
}

impl Keys {
    pub(crate) fn mode(&self) -> ComposerMode {
        self.mode
    }

    /// Gives the keys back to the draft.
    pub(crate) fn close(&mut self) {
        self.mode = ComposerMode::Draft;
    }

    pub(crate) fn begin_leader(&mut self) {
        self.mode = ComposerMode::Leader;
    }

    /// Hands the keys to the queued Prompts `queued`, in their order, the
    /// first selected, or back to the draft where none is queued.
    pub(crate) fn open_queue(&mut self, queued: &[PromptId]) {
        self.mode = queued.first().map_or(ComposerMode::Draft, |&selected| {
            ComposerMode::QueuedPrompts { selected }
        });
    }

    /// Selects the queued Prompt beside the one selected among `queued`.
    pub(crate) fn step_queue(&mut self, queued: &[PromptId], step: QueuedPromptStep) {
        let ComposerMode::QueuedPrompts { selected } = self.mode else {
            return;
        };
        let Some(index) = queued.iter().position(|prompt| *prompt == selected) else {
            return;
        };
        let next = match step {
            QueuedPromptStep::Previous => index.saturating_sub(1),
            QueuedPromptStep::Next => (index + 1).min(queued.len().saturating_sub(1)),
        };
        self.mode = ComposerMode::QueuedPrompts {
            selected: queued[next],
        };
    }

    /// Leaves the queued Prompts, answering the one selected.
    pub(crate) fn take_selected(&mut self) -> Option<PromptId> {
        let ComposerMode::QueuedPrompts { selected } = self.mode else {
            return None;
        };
        self.mode = ComposerMode::Draft;
        Some(selected)
    }

    /// A selection whose Prompt is no longer among `queued` moves to the
    /// first still queued, or gives the keys back to the draft; with no
    /// Session open there is no queue at all.
    pub(crate) fn settle_queue(&mut self, queued: Option<&[PromptId]>) {
        let ComposerMode::QueuedPrompts { selected } = self.mode else {
            return;
        };
        let Some(queued) = queued else {
            self.mode = ComposerMode::Draft;
            return;
        };
        if !queued.contains(&selected) {
            self.open_queue(queued);
        }
    }

    /// Arms the interrupt's confirmation for `target`, at `now`.
    pub(crate) fn arm_interrupt(&mut self, target: InterruptTarget, now: Instant) {
        self.mode = ComposerMode::InterruptConfirmation {
            turn_id: match target {
                InterruptTarget::Turn(turn_id) => Some(turn_id),
                InterruptTarget::Subagents
                | InterruptTarget::Prompt
                | InterruptTarget::Watches
                | InterruptTarget::PendingMove => None,
            },
            armed_at: now,
        };
    }

    /// Takes down the interrupt's confirmation, where it stands: what it would
    /// stop has stopped.
    pub(crate) fn disarm_interrupt(&mut self) {
        if self.confirming() {
            self.mode = ComposerMode::Draft;
        }
    }

    /// Whether the interrupt's confirmation stands.
    pub(crate) fn confirming(&self) -> bool {
        matches!(self.mode, ComposerMode::InterruptConfirmation { .. })
    }

    /// The confirmation stands only while what it would stop is still
    /// running, as `running` answers for the Turn it named (or for whatever
    /// else it reaches), and while its time has not run out at `now`.
    pub(crate) fn settle_interrupt(
        &mut self,
        running: impl FnOnce(Option<TurnId>) -> bool,
        now: Instant,
    ) {
        let ComposerMode::InterruptConfirmation { turn_id, armed_at } = self.mode else {
            return;
        };
        let expired = now.saturating_duration_since(armed_at) >= INTERRUPT_CONFIRMATION_TIMEOUT;
        if expired || !running(turn_id) {
            self.mode = ComposerMode::Draft;
        }
    }

    pub(crate) fn watch_stop_requested(
        &self,
        session: &SessionReference,
        since: SessionTimestamp,
    ) -> bool {
        self.watch_stop
            .as_ref()
            .is_some_and(|(requested, at)| requested == session && *at == since)
    }

    pub(crate) fn request_watch_stop(
        &mut self,
        stop: Option<(SessionReference, SessionTimestamp)>,
    ) {
        self.watch_stop = stop;
    }
}
