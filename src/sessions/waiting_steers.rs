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
    Prompt, PromptDelivery, PromptId, PromptOrder, PromptStatus, PromptWithdrawal, SessionChange,
    TurnId, TurnStatus,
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
                    && self
                        .live()
                        .and_then(|live| live.steer_targets.get(&prompt.id))
                        == Some(&turn_id)
                    && !self
                        .live()
                        .is_some_and(|live| live.turn_start_admissions.contains_key(&prompt.id))
            })
            .collect::<Vec<_>>();
        waiting.sort_unstable_by_key(|prompt| self.steer_order(prompt));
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
        if status != TurnStatus::Completed {
            return WaitingSteerSettlement {
                withdrawals: self.withdraw_waiting_steers(turn_id),
                opener: None,
                carried: None,
            };
        }
        let mut ids = self
            .steers_waiting_for(turn_id)
            .into_iter()
            .map(|prompt| prompt.id);
        // Steers an earlier completed Turn left still wait for the Turn their
        // first was owed, which the actor begins ahead of any other: those
        // this Turn leaves go behind them, in the order written, owed no
        // Turn of their own, and nothing carried is let go of unbegun.
        if let Some(earlier) = self
            .live()
            .and_then(|live| live.carried_steers.as_ref())
            .filter(|carried| self.is_waiting(carried.opener))
        {
            let mut carried = earlier.clone();
            carried.steers.extend(ids);
            return WaitingSteerSettlement {
                withdrawals: Vec::new(),
                opener: None,
                carried: Some(carried),
            };
        }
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

    /// The withdrawal of every steer waiting for `turn_id`, which is
    /// settling without completing: each goes back to whoever wrote it.
    pub(super) fn withdraw_waiting_steers(&self, turn_id: TurnId) -> Vec<SessionChange> {
        self.withdrawals(
            self.steers_waiting_for(turn_id)
                .into_iter()
                .map(|prompt| prompt.id),
            turn_id,
        )
    }

    /// Keeps what `settlement` carried to the next Turn, once the commit
    /// settling the Turn it was read for has landed.
    pub(super) fn carry_steers(&mut self, settlement: WaitingSteerSettlement) {
        if let Some(carried) = settlement.carried {
            self.live_mut().carried_steers = Some(carried);
        }
    }

    /// The steer a completed Turn left owed the next Turn's start, where it
    /// still waits for it. It begins the next Turn ahead of every other
    /// Prompt owed one, whatever was admitted first: the one rule the actor
    /// chooses its next start by and an interrupt reads what it would stop
    /// by, through [`Self::next_owed_start`] and
    /// [`super::SessionStore::carried_steer_opener`].
    pub(super) fn carried_opener(&self) -> Option<PromptId> {
        let opener = self.live()?.carried_steers.as_ref()?.opener;
        self.is_waiting(opener).then_some(opener)
    }

    /// The Prompt owed the Turn the Session would begin next: the carried
    /// steer, ahead of all, and otherwise the earliest admitted owed one.
    pub(super) fn next_owed_start(&self) -> Option<&Prompt> {
        self.carried_opener()
            .and_then(|opener| {
                self.snapshot
                    .prompts
                    .iter()
                    .find(|prompt| prompt.id == opener)
            })
            .or_else(|| {
                let live = self.live()?;
                super::projection::undelivered_turn_starts(
                    &self.snapshot,
                    &live.turn_start_admissions,
                )
                .next()
            })
    }

    /// What a completed Turn carried, where `opener` is the steer it left
    /// owed the next Turn's start.
    fn carried_behind(&self, opener: PromptId) -> Option<&CarriedSteers> {
        self.live()?
            .carried_steers
            .as_ref()
            .filter(|carried| carried.opener == opener)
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
        self.carried_behind(delivered)
            .map(|carried| self.withdrawals(carried.steers.iter().copied(), turn_id))
            .unwrap_or_default()
    }

    /// The withdrawal of every steer a completed Turn carried, `withdrawn`
    /// among them, where `withdrawn` is the one it left owed the next
    /// Turn's start, which an interrupt is withdrawing: what the reader
    /// stopped is not begun again with words written for the work before
    /// it, and each steer, the first as much as the rest, is one the Turn
    /// it was written to steer ended without taking, so each goes back to
    /// whoever wrote it and none to whoever interrupted (ADR 0087). `None`
    /// where `withdrawn` is no such steer, which the interrupt withdraws as
    /// it would any Prompt owed a Turn (ADR 0024). [`Self::forget_carried`]
    /// lets go of them once the withdrawal has landed.
    pub(super) fn carried_withdrawals_at_interrupt(
        &self,
        withdrawn: PromptId,
    ) -> Option<Vec<SessionChange>> {
        self.carried_behind(withdrawn).map(|carried| {
            self.withdrawals(
                std::iter::once(carried.opener).chain(carried.steers.iter().copied()),
                carried.from,
            )
        })
    }

    /// Lets go of every steer a completed Turn carried, all withdrawn.
    pub(super) fn forget_carried(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.carried_steers = None;
        }
    }

    /// Whether a steer admitted now with no Turn working that takes a steer
    /// joins the steers a completed Turn left waiting, behind the last of
    /// them: it then steers the Turn the first begins, in the order written,
    /// rather than waiting for a Turn of its own after that one, and is owed
    /// nothing more (ADR 0087). One binding a Skill does not: its Skills were
    /// judged as a Turn's start, which it begins as before.
    pub(super) fn joins_carried_steers(&self, prompt: &Prompt) -> bool {
        prompt.delivery == PromptDelivery::Steer
            && prompt.skill_invocations.is_empty()
            && self.carried_opener().is_some()
    }

    /// Carries `prompt_id`, just admitted, behind the steers a completed
    /// Turn left waiting, as [`Self::joins_carried_steers`] judged it.
    pub(super) fn carry_behind(&mut self, prompt_id: PromptId) {
        if let Some(carried) = self
            .live
            .as_mut()
            .and_then(|live| live.carried_steers.as_mut())
            && !carried.steers.contains(&prompt_id)
        {
            carried.steers.push(prompt_id);
        }
    }

    /// Binds every steer carried behind `delivered` to `turn_id`, the Turn
    /// just delivered for it, which they now steer, answering how many were
    /// bound, and lets go of what was carried, where `delivered` is the
    /// carried steer owed the next Turn's start; any other Prompt's Turn,
    /// one begun ahead of it, binds none, and they wait on for its own.
    pub(super) fn bind_carried_steers(&mut self, delivered: PromptId, turn_id: TurnId) -> usize {
        let Some(carried) = self.live.as_mut().and_then(|live| {
            live.carried_steers
                .take_if(|carried| carried.opener == delivered)
        }) else {
            return 0;
        };
        let mut bound = 0;
        for prompt_id in carried.steers {
            if self.is_waiting(prompt_id) {
                self.live_mut().steer_targets.insert(prompt_id, turn_id);
                bound += 1;
            }
        }
        bound
    }

    /// The withdrawal of each of `steers` still waiting, the Turn it was
    /// written to steer, `turn_id`, having ended without taking it.
    fn withdrawals(
        &self,
        steers: impl IntoIterator<Item = PromptId>,
        turn_id: TurnId,
    ) -> Vec<SessionChange> {
        steers
            .into_iter()
            .filter(|prompt_id| self.is_waiting(*prompt_id))
            .map(|prompt_id| withdrawal(prompt_id, turn_id))
            .collect()
    }

    /// Every steer carried, the one owed the next Turn's start first.
    #[cfg(test)]
    pub(super) fn carried_ids(&self) -> Vec<PromptId> {
        self.live()
            .and_then(|live| live.carried_steers.as_ref())
            .into_iter()
            .flat_map(|carried| std::iter::once(carried.opener).chain(carried.steers.clone()))
            .collect()
    }

    /// Where `prompt` stands among the steers of a Turn: when it became a
    /// steer, its promotion where it was promoted and its admission
    /// otherwise. Every place steers are ordered asks this, the Turn's
    /// steers asked of its Provider and the steers carried among them.
    pub(super) fn steer_order(&self, prompt: &Prompt) -> PromptOrder {
        self.live()
            .and_then(|live| live.steered_since.get(&prompt.id).copied())
            .unwrap_or(prompt.admission_order)
    }

    /// Whether `prompt_id` still waits to be delivered.
    fn is_waiting(&self, prompt_id: PromptId) -> bool {
        self.snapshot
            .prompts
            .iter()
            .any(|prompt| prompt.id == prompt_id && prompt.status == PromptStatus::Pending)
    }
}

/// The withdrawal of the steer `prompt_id`, written to steer `turn_id`,
/// which ended before its Agent took it.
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
