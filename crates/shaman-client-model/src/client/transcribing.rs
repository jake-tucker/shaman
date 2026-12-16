//! The open Session's Transcript as a Client draws it row by row: the rows
//! the model keeps of it, and the unit each row draws.

use std::cell::Ref;

use shaman_protocol::SessionSnapshot;

use super::ClientModel;
use crate::{
    session::EntryRevisions,
    transcript::{
        Grouping, PendingPrompt, TranscriptDisclosure, TranscriptRows, TranscriptUnit,
        TranscriptVisibility,
    },
};

impl ClientModel {
    /// The rows the open Session's Transcript is drawn as, in reading order,
    /// with the Prompts not yet delivered at the foot: one a unit, but for a
    /// Turn Fold's work, which opens into the fold's own row and into a row
    /// for each later run of it, there open or shut, each with its key and
    /// revision (see [`TranscriptRows`]). They are kept, and read
    /// again only once the Transcript, the reader's disclosure of it or those
    /// Prompts move. `None` until the Session the main view has open has
    /// landed.
    pub fn transcript_rows(&self) -> Option<Ref<'_, TranscriptRows>> {
        let unreachable = self.open_session_unreachable_remote().is_some();
        self.reading_transcript(|snapshot, revisions, provisional, disclosure| {
            self.transcript_plan.rows_with_diffs(
                self.transcript_generation,
                snapshot,
                revisions,
                provisional,
                disclosure,
                self.file_diffs.version(),
                unreachable,
                |activity_id| self.file_diffs.entry_version(activity_id),
            )
        })
    }

    /// Reads the unit at the place `index` among the Transcript's units, as
    /// [`crate::transcript::TranscriptRows::units_of`] names a row's units,
    /// without walking the Transcript again.
    pub fn read_transcript_unit<T>(
        &self,
        index: usize,
        read: impl FnOnce(&TranscriptUnit<'_>) -> T,
    ) -> Option<T> {
        self.reading_transcript(|snapshot, _, provisional, disclosure| {
            self.transcript_plan
                .unit(
                    self.transcript_generation,
                    snapshot,
                    provisional,
                    disclosure,
                    index,
                )
                .map(|unit| read(&unit))
        })
        .flatten()
    }

    /// Reads the units the row at `index` of [`Self::transcript_rows`] draws,
    /// in reading order, found by their places without walking the
    /// Transcript again: one; a Turn Fold's marker and, while it stands open,
    /// the units it opens onto before what it keeps outside it; or a later
    /// run of those units, none while the fold stands shut.
    pub fn read_transcript_row<T>(
        &self,
        index: usize,
        read: impl FnOnce(&[TranscriptUnit<'_>]) -> T,
    ) -> Option<T> {
        let units = {
            let rows = self.transcript_rows()?;
            rows.units_of(rows.get(index)?).to_vec()
        };
        self.reading_transcript(|snapshot, _, provisional, disclosure| {
            let units = units
                .into_iter()
                .map(|at| {
                    self.transcript_plan.unit(
                        self.transcript_generation,
                        snapshot,
                        provisional,
                        disclosure,
                        at,
                    )
                })
                .collect::<Option<Vec<_>>>()?;
            Some(read(&units))
        })
        .flatten()
    }

    /// Reads what the open Session's Transcript is drawn from: its snapshot,
    /// how far each entry has moved, the Prompts not yet delivered, and the
    /// reader's disclosure under the Settings in force. `None` until the
    /// Session the main view has open has landed.
    pub(super) fn reading_transcript<'a, T>(
        &'a self,
        read: impl FnOnce(
            &'a SessionSnapshot,
            &'a EntryRevisions,
            &[&PendingPrompt],
            TranscriptDisclosure<'_>,
        ) -> T,
    ) -> Option<T> {
        let projection = self.open.projection()?;
        let view = self.views.get(self.open.reference()?)?;
        let provisional: Vec<PendingPrompt> = self.pending_prompts(projection.session_id());
        let provisional = provisional.iter().collect::<Vec<_>>();
        let transcript = &self.settings.transcript;
        Some(view.read(|folds, groups, turns| {
            read(
                projection.snapshot(),
                projection.revisions(),
                &provisional,
                TranscriptDisclosure {
                    folds,
                    groups,
                    turns,
                    visibility: TranscriptVisibility::of(transcript),
                    grouping: Grouping::of(transcript),
                },
            )
        }))
    }
}
