//! What a Client holds of each Session it views: how far the reader has
//! opened each of its Transcript's units, on the three axes of disclosure.
//! It is the Client's own reading, never reaches the Session, and dies with
//! the view. Where the reader is scrolled to, and what a frame drew, is each
//! Client's and is held beside it there.

use std::cell::RefCell;

use shaman_protocol::TranscriptSettings;

use crate::transcript::{TranscriptFolds, TranscriptGroups, TranscriptTurnFolds};

/// One Session view's disclosure. Each axis sits in a cell, because a Client
/// drawing from the model reads and moves it while it draws, as an Active
/// Command grows into view.
#[derive(Clone, Debug)]
pub struct SessionView {
    /// How the reader presents each foldable Activity.
    folds: RefCell<TranscriptFolds>,
    /// Which Groups the reader has expanded.
    groups: RefCell<TranscriptGroups>,
    /// Which settled Turns the reader has expanded out of their Turn Fold.
    turns: RefCell<TranscriptTurnFolds>,
}

impl SessionView {
    /// A Session view the reader has not touched yet. The Fold and Group axes
    /// take their opening postures from Settings; the Turn Fold axis has no
    /// Setting of its own and always opens closed.
    pub fn opening_at(transcript: &TranscriptSettings) -> Self {
        Self {
            folds: RefCell::new(TranscriptFolds::opening_at(transcript.default_fold_posture)),
            groups: RefCell::new(TranscriptGroups::opening_at(transcript.groups)),
            turns: RefCell::new(TranscriptTurnFolds::default()),
        }
    }

    /// How the reader presents each foldable Activity.
    pub fn folds(&self) -> &RefCell<TranscriptFolds> {
        &self.folds
    }

    /// Which Groups the reader has expanded.
    pub fn groups(&self) -> &RefCell<TranscriptGroups> {
        &self.groups
    }

    /// Which settled Turns the reader has expanded out of their Turn Fold.
    pub fn turns(&self) -> &RefCell<TranscriptTurnFolds> {
        &self.turns
    }
}
