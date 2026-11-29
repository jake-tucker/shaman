//! What the open Session's work in progress shows of itself: its Working
//! Indicator, and whether a live output it shows is still owed its growth
//! into view, which a Client keeps ticks coming for.

use super::ClientModel;
use crate::working::WorkingIndicator;

impl ClientModel {
    /// What the open Session's, or the Provisional Session's, Working
    /// Indicator says, where it has one.
    pub fn working_indicator(&self) -> Option<WorkingIndicator> {
        if let Some(reference) = self.open.reference() {
            return WorkingIndicator::of(self.open.snapshot()?, self.is_moving(reference));
        }
        WorkingIndicator::provisional(self.provisional()?)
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
