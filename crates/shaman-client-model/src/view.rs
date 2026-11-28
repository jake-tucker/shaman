//! What a Client holds of each Session it views: how far the reader has
//! opened each of its Transcript's units, on the three axes of disclosure.
//! It is the Client's own reading, never reaches the Session, and dies with
//! the view. Where the reader is scrolled to, and what a frame drew, is each
//! Client's and is held beside it there.
//!
//! What the reader, a landing or a tick does to a view is one act on it each,
//! so whatever comes to drive the view calls the act rather than reaching
//! into the axes.

use std::{cell::RefCell, collections::HashSet};

use shaman_protocol::{ActivityId, TranscriptSettings, TurnId};

use crate::transcript::{FoldStep, TranscriptFolds, TranscriptGroups, TranscriptTurnFolds};

/// One Session view's disclosure. Each axis sits in a cell, because a Client
/// drawing from the model reads and moves it while it draws, as an Active
/// Command grows into view; the cells are the view's own.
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
    pub(crate) fn opening_at(transcript: &TranscriptSettings) -> Self {
        Self {
            folds: RefCell::new(TranscriptFolds::opening_at(transcript.default_fold_posture)),
            groups: RefCell::new(TranscriptGroups::opening_at(transcript.groups)),
            turns: RefCell::new(TranscriptTurnFolds::default()),
        }
    }

    /// Reads the view's three axes at once, as a plan of the Transcript is
    /// drawn from them.
    pub fn read<T>(
        &self,
        read: impl FnOnce(&TranscriptFolds, &TranscriptGroups, &TranscriptTurnFolds) -> T,
    ) -> T {
        read(
            &self.folds.borrow(),
            &self.groups.borrow(),
            &self.turns.borrow(),
        )
    }

    /// The step an Activity presents at, `default` where nothing set one.
    pub fn fold_step(&self, activity_id: ActivityId, default: FoldStep) -> FoldStep {
        self.folds.borrow().resolve(activity_id, default)
    }

    /// Whether an Activity presents folded.
    #[cfg(test)]
    pub(crate) fn is_folded(&self, activity_id: ActivityId) -> bool {
        self.folds.borrow().is_folded(activity_id)
    }

    /// The reader sets an Activity to `step`, which no promotion overrides.
    pub fn set_fold_step(&self, activity_id: ActivityId, step: FoldStep) {
        self.folds.borrow_mut().set_step(activity_id, step);
    }

    /// The reader opens an Activity in full.
    pub fn expand_activity(&self, activity_id: ActivityId) {
        self.folds.borrow_mut().expand(activity_id);
    }

    /// The reader folds an Activity.
    pub fn fold_activity(&self, activity_id: ActivityId) {
        self.folds.borrow_mut().fold(activity_id);
    }

    /// The reader flips every Activity's opening posture.
    pub fn toggle_fold_posture(&self) {
        self.folds.borrow_mut().toggle_posture();
    }

    /// Whether an Active Command or Tool Call is still owed its growth: no
    /// promotion and no step the reader set stands for it yet.
    pub fn can_auto_promote(&self, activity_id: ActivityId) -> bool {
        self.folds.borrow().can_auto_promote(activity_id)
    }

    /// An Active Command or Tool Call grows into view, having run long
    /// enough to be watched.
    pub fn auto_promote(&self, activity_id: ActivityId) {
        self.folds.borrow_mut().auto_promote(activity_id);
    }

    /// Lets go of the growth of every Activity no longer among `active`.
    pub fn retain_automatic_promotions(&self, active: &HashSet<ActivityId>) {
        self.folds.borrow_mut().retain_automatic_promotions(active);
    }

    /// Takes every growth back, as Settings that stop Commands growing do.
    pub(crate) fn clear_automatic_promotions(&self) {
        self.folds.borrow_mut().clear_automatic_promotions();
    }

    /// Whether a Group stands collapsed.
    pub fn is_collapsed(&self, group_id: ActivityId) -> bool {
        self.groups.borrow().is_collapsed(group_id)
    }

    /// The reader expands a Group.
    pub fn expand_group(&self, group_id: ActivityId) {
        self.groups.borrow_mut().expand(group_id);
    }

    /// The reader collapses a Group.
    pub fn collapse_group(&self, group_id: ActivityId) {
        self.groups.borrow_mut().collapse(group_id);
    }

    /// The reader flips every Group's opening posture.
    pub fn toggle_group_posture(&self) {
        self.groups.borrow_mut().toggle_posture();
    }

    /// Whether a settled Turn stands behind its Turn Fold.
    #[cfg(test)]
    pub(crate) fn is_turn_folded(&self, turn_id: TurnId) -> bool {
        self.turns.borrow().is_folded(turn_id)
    }

    /// The reader flips one Turn between its marker and its work.
    pub fn toggle_turn(&self, turn_id: TurnId) {
        self.turns.borrow_mut().toggle(turn_id);
    }

    /// Opens one Turn against the axis, as an interrupt does.
    pub fn expand_turn(&self, turn_id: TurnId) {
        self.turns.borrow_mut().expand(turn_id);
    }

    /// The reader flips every Turn's opening posture.
    pub fn toggle_turn_posture(&self) {
        self.turns.borrow_mut().toggle_posture();
    }

    /// Folds back every Turn the reader had opened, as a Turn beginning does.
    pub(crate) fn refold_expanded_turns(&self) {
        self.turns.borrow_mut().refold_expanded_turns();
    }
}
