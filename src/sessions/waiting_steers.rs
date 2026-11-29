//! What becomes of a steer its Provider has not taken when the Turn it was to
//! steer settles (ADR 0087).
//!
//! A steer is bound to the working Turn it was admitted or promoted into
//! until that Turn takes it, and it may still be waiting as the Turn
//! settles: its Provider refused it, the Provider's closing event was read
//! ahead of it, or the Turn's start had not been answered when it came. Such
//! a steer is never recorded in a Turn that did not take it. Where the Turn
//! completes, the earliest waiting begins the next Turn ahead of every queued
//! Prompt, by the path the queue takes, and the rest steer that Turn in the
//! order they were written. Where it fails or is interrupted, a lost
//! connection among the ways, each is withdrawn in the commit that settles
//! it, saying the Turn it was to steer ended first, so whoever wrote it has
//! it back.

use crate::protocol::{
    Prompt, PromptDelivery, PromptId, PromptStatus, PromptWithdrawal, SessionChange, TurnId,
    TurnStatus,
};

use super::SessionRecord;

/// The steers a Turn that completed left waiting, between that Turn's
/// settling and the delivery of the next.
#[derive(Clone, Debug)]
pub(super) struct CarriedSteers {
    /// The Turn that completed without taking them.
    from: TurnId,
    /// The earliest of them, owed the next Turn's start.
    opener: PromptId,
    /// The rest, in the order written, which steer the Turn the opener
    /// begins.
    steers: Vec<PromptId>,
}

/// What settling a Turn does with the steers waiting for it.
pub(super) struct WaitingSteerSettlement {
    /// The withdrawal of each, where the Turn did not complete.
    pub(super) withdrawals: Vec<SessionChange>,
    /// The steer owed the next Turn's start, where the Turn completed.
    pub(super) opener: Option<PromptId>,
    carried: Option<CarriedSteers>,
}

impl SessionRecord {
    /// The steers waiting for `turn_id`: still pending and bound to it, the
    /// one its Provider refused among them, earliest written first. A steer
    /// owed a Turn of its own is no steer of this Turn's.
    fn steers_waiting_for(&self, turn_id: TurnId) -> Vec<&Prompt> {
        let mut waiting = self
            .snapshot
            .prompts
            .iter()
            .filter(|prompt| {
                prompt.status == PromptStatus::Pending
                    && prompt.delivery == PromptDelivery::Steer
                    && self.steer_targets.get(&prompt.id) == Some(&turn_id)
                    && !self.turn_start_admissions.contains_key(&prompt.id)
            })
            .collect::<Vec<_>>();
        waiting.sort_unstable_by_key(|prompt| prompt.admission_order);
        waiting
    }

    /// What settling `turn_id` as `status` does with the steers waiting for
    /// it: carries them to the next Turn where it completed, and withdraws
    /// them otherwise. Read before the settling commits, which lets go of
    /// every binding to the Turn; [`Self::carry_steers`] keeps what it
    /// carries once it has landed.
    pub(super) fn settle_waiting_steers(
        &self,
        turn_id: TurnId,
        status: TurnStatus,
    ) -> WaitingSteerSettlement {
        let waiting = self.steers_waiting_for(turn_id);
        if status != TurnStatus::Completed {
            return WaitingSteerSettlement {
                withdrawals: waiting
                    .iter()
                    .map(|prompt| withdrawal(prompt.id, turn_id))
                    .collect(),
                opener: None,
                carried: None,
            };
        }
        let mut ids = waiting.iter().map(|prompt| prompt.id);
        let Some(opener) = ids.next() else {
            return WaitingSteerSettlement {
                withdrawals: Vec::new(),
                opener: None,
                carried: None,
            };
        };
        WaitingSteerSettlement {
            withdrawals: Vec::new(),
            opener: Some(opener),
            carried: Some(CarriedSteers {
                from: turn_id,
                opener,
                steers: ids.collect(),
            }),
        }
    }

    /// Keeps what `settlement` carried to the next Turn, once the commit
    /// settling the Turn it was read for has landed.
    pub(super) fn carry_steers(&mut self, settlement: WaitingSteerSettlement) {
        if let Some(carried) = settlement.carried {
            self.carried_steers = Some(carried);
        }
    }

    /// The steer a completed Turn left owed the next Turn's start, where it
    /// still waits for it.
    pub(super) fn carried_opener(&self) -> Option<PromptId> {
        let opener = self.carried_steers.as_ref()?.opener;
        self.is_waiting(opener).then_some(opener)
    }

    /// The withdrawal of every steer carried behind `delivered`, where it is
    /// the carried steer owed the next Turn's start and its Turn, `turn_id`,
    /// was settled as failed as it was delivered: the steers that Turn was
    /// to take go back to whoever wrote them, as from any Turn that failed
    /// under them. Any other Prompt's delivery leaves them carried.
    pub(super) fn carried_steer_withdrawals(
        &self,
        delivered: PromptId,
        turn_id: TurnId,
    ) -> Vec<SessionChange> {
        self.carried_steers
            .iter()
            .filter(|carried| carried.opener == delivered)
            .flat_map(|carried| carried.steers.iter())
            .copied()
            .filter(|prompt_id| self.is_waiting(*prompt_id))
            .map(|prompt_id| withdrawal(prompt_id, turn_id))
            .collect()
    }

    /// Binds every steer carried behind `delivered` to `turn_id`, the Turn
    /// just delivered for it, which they now steer, answering how many were
    /// bound, and lets go of what was carried, where `delivered` is the
    /// carried steer owed the next Turn's start; any other Prompt's Turn,
    /// one begun ahead of it, binds none, and they wait on for its own.
    pub(super) fn bind_carried_steers(&mut self, delivered: PromptId, turn_id: TurnId) -> usize {
        if self
            .carried_steers
            .as_ref()
            .is_none_or(|carried| carried.opener != delivered)
        {
            return 0;
        }
        let carried = self
            .carried_steers
            .take()
            .expect("the carried steers were just read");
        let mut bound = 0;
        for prompt_id in carried.steers {
            if self.is_waiting(prompt_id) {
                self.steer_targets.insert(prompt_id, turn_id);
                bound += 1;
            }
        }
        bound
    }

    /// The withdrawal of the steers carried behind `withdrawn`, the steer a
    /// completed Turn left owed the next Turn's start, which an interrupt
    /// has just withdrawn: what the reader stopped is not begun again with
    /// words written for it, so each goes back to whoever wrote it, as from
    /// a Turn interrupted under them. Lets go of what was carried.
    pub(super) fn withdraw_carried_behind(&mut self, withdrawn: PromptId) -> Vec<SessionChange> {
        if self
            .carried_steers
            .as_ref()
            .is_none_or(|carried| carried.opener != withdrawn)
        {
            return Vec::new();
        }
        let carried = self
            .carried_steers
            .take()
            .expect("the carried steers were just read");
        carried
            .steers
            .into_iter()
            .filter(|prompt_id| self.is_waiting(*prompt_id))
            .map(|prompt_id| withdrawal(prompt_id, carried.from))
            .collect()
    }

    /// Whether `prompt_id` still waits to be delivered.
    fn is_waiting(&self, prompt_id: PromptId) -> bool {
        self.snapshot
            .prompts
            .iter()
            .any(|prompt| prompt.id == prompt_id && prompt.status == PromptStatus::Pending)
    }
}

/// The withdrawal of the steer `prompt_id`, whose Turn `turn_id` ended
/// before its Agent took it.
fn withdrawal(prompt_id: PromptId, turn_id: TurnId) -> SessionChange {
    SessionChange::PromptWithdrawn {
        prompt_id,
        withdrawal: PromptWithdrawal::TurnEndedFirst { turn_id },
    }
}

impl super::SessionStore {
    /// The steer a completed Turn of `session_id` left owed the next Turn's
    /// start, which begins it ahead of every queued Prompt (ADR 0087).
    pub(crate) fn carried_steer_opener(
        &self,
        session_id: crate::protocol::SessionId,
    ) -> Option<PromptId> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.sessions.get(&session_id)?.carried_opener()
    }
}
