//! The open Session's Transcript as a Client draws it row by row: the rows
//! the model keeps of it, and the unit each row draws.

use std::cell::Ref;

use super::ClientModel;
use crate::transcript::{
    ActivityVisibility, Grouping, PendingPrompt, TranscriptDisclosure, TranscriptRows,
    TranscriptUnit,
};

impl ClientModel {
    /// The rows the open Session's Transcript is drawn as, in reading order,
    /// with the Prompts not yet delivered at the foot: one a unit, each with
    /// its key and revision (see [`TranscriptRows`]). They are kept, and read
    /// again only once the Transcript, the reader's disclosure of it or those
    /// Prompts move. `None` until the Session the main view has open has
    /// landed.
    pub fn transcript_rows(&self) -> Option<Ref<'_, TranscriptRows>> {
        let projection = self.open.projection()?;
        let view = self.views.get(self.open.reference()?)?;
        let provisional = self.pending_prompts(projection.session_id());
        let provisional = provisional.iter().collect::<Vec<_>>();
        Some(view.read(|folds, groups, turns| {
            self.transcript_plan.rows(
                self.transcript_generation,
                projection.snapshot(),
                projection.revisions(),
                &provisional,
                TranscriptDisclosure {
                    folds,
                    groups,
                    turns,
                    visibility: ActivityVisibility::of(&self.settings.transcript),
                    grouping: Grouping::of(&self.settings.transcript),
                },
            )
        }))
    }

    /// Reads the unit the row at `index` of [`Self::transcript_rows`] draws,
    /// found by its place, without walking the Transcript again.
    pub fn read_transcript_unit<T>(
        &self,
        index: usize,
        read: impl FnOnce(&TranscriptUnit<'_>) -> T,
    ) -> Option<T> {
        let projection = self.open.projection()?;
        let view = self.views.get(self.open.reference()?)?;
        let provisional: Vec<PendingPrompt> = self.pending_prompts(projection.session_id());
        let provisional = provisional.iter().collect::<Vec<_>>();
        view.read(|folds, groups, turns| {
            self.transcript_plan
                .unit(
                    self.transcript_generation,
                    projection.snapshot(),
                    &provisional,
                    TranscriptDisclosure {
                        folds,
                        groups,
                        turns,
                        visibility: ActivityVisibility::of(&self.settings.transcript),
                        grouping: Grouping::of(&self.settings.transcript),
                    },
                    index,
                )
                .map(|unit| read(&unit))
        })
    }
}
