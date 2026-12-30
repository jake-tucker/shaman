//! What the open Session's work in progress shows of itself: its Working
//! Indicator (stilled while its Remote is Unreachable), what interrupt
//! guidance it offers, whether its Interventions (including its Subagents')
//! are held out of sight, and whether a live output it shows is still owed
//! its growth into view, which a Client keeps ticks coming for.

use super::ClientModel;
use crate::{
    keys::InterruptStage,
    working::{WorkingIndicator, WorkingState},
};

/// Pending Interventions owed by Subagents beneath the open Session, as the
/// open Session's snapshot reports them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SubagentInterventionCounts {
    pub questionnaires: usize,
    pub approvals: usize,
}

impl ClientModel {
    /// What the open Session's, or the Provisional Session's, Working
    /// Indicator says, where it has one. While the open Session's Remote is
    /// Unreachable the indicator is stilled: elapsed time stops counting and
    /// its label reads `"<state> when <remote> last answered"`.
    pub fn working_indicator(&self) -> Option<WorkingIndicator> {
        if let Some(reference) = self.open.reference() {
            let indicator = WorkingIndicator::of(self.open.snapshot()?, self.is_moving(reference))?;
            return Some(match self.open_session_unreachable_remote() {
                Some(remote) => indicator.still(remote),
                None => indicator,
            });
        }
        WorkingIndicator::provisional(self.provisional()?)
    }

    /// The interrupt guidance the Working Indicator offers, where it offers
    /// any. Offers none while the open Session's Remote is Unreachable (a
    /// stilled Turn offers no stop), while a Move ask is in flight to the
    /// Server, or in a Subagent's Session except when only its Watches are
    /// left (ADR 0030).
    pub fn working_indicator_interrupt(&self) -> Option<InterruptStage> {
        let stage = if self.interrupt_armed() {
            InterruptStage::Armed
        } else {
            InterruptStage::Ready
        };
        if let Some(reference) = self.open.reference() {
            let indicator = self.working_indicator()?;
            if indicator.is_stilled() {
                return None;
            }
            let subagent_view = self
                .open
                .snapshot()
                .is_some_and(|snapshot| snapshot.session.is_subagent());
            return match (indicator.state, indicator.since) {
                (state, Some(since))
                    if state.stops_watches() && self.watch_stop_requested(reference, since) =>
                {
                    Some(InterruptStage::Requested)
                }
                (state, _) if state.stops_watches() => Some(stage),
                (WorkingState::Moving, _) => None,
                _ => (!subagent_view).then_some(stage),
            };
        }
        let claim = self.provisional()?;
        WorkingIndicator::provisional(claim)?;
        Some(if claim.interrupt_intent() {
            InterruptStage::Requested
        } else {
            stage
        })
    }

    /// Pending Interventions owed by Subagents beneath the open Session,
    /// where any are pending and the Session's Origin is answering. Held out
    /// of sight (`None`) while the Remote is Unreachable, returning as soon
    /// as the Remote answers.
    pub fn subagent_intervention_counts(&self) -> Option<SubagentInterventionCounts> {
        if self.interventions_are_held() {
            return None;
        }
        let snapshot = self.open.snapshot()?;
        let questionnaires = snapshot.subagent_questionnaire_count();
        let approvals = snapshot.subagent_approval_count();
        (questionnaires > 0 || approvals > 0).then_some(SubagentInterventionCounts {
            questionnaires,
            approvals,
        })
    }

    /// Whether a running command or Tool Call the reader can see in the open
    /// Session is still owed the growth into its live tail that
    /// `transcript.commandAutoExpand` gives one, which a tick past its delay
    /// gives it ([`crate::entrance::ClientEvent::Tick`]). One hidden in a
    /// collapsed Group or a folded Turn is owed nothing until it is shown,
    /// and one the reader set a step for is owed nothing at all.
    pub fn owes_live_output_growth(&self) -> bool {
        if self
            .settings
            .transcript
            .command_auto_expand
            .after_millis()
            .is_none()
        {
            return false;
        }
        self.reading_transcript(|snapshot, _, _, disclosure| {
            let folds = disclosure.folds;
            self.transcript_plan
                .live_outputs(self.transcript_generation, snapshot, disclosure)
                .into_iter()
                .any(|activity_id| folds.can_auto_promote(activity_id))
        })
        .unwrap_or(false)
    }
}
