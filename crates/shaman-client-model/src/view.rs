//! What a Client holds of each Session it views: how far the reader has
//! opened each of its Transcript's units, on the three axes of disclosure.
//! It is the Client's own reading, never reaches the Session, and dies with
//! the view. Where the reader is scrolled to, and what a frame drew, is each
//! Client's and is held beside it there.
//!
//! What the reader, a landing or a tick does to a view is one act on it each,
//! so whatever comes to drive the view calls the act rather than reaching
//! into the axes.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    time::Instant,
};

use shaman_protocol::{ActivityId, FoldPosture, GroupPosture, TranscriptSettings, TurnId};

use crate::transcript::{FoldStep, TranscriptFolds, TranscriptGroups, TranscriptTurnFolds};

/// The disclosure grammar and state a unit was drawn with, which a Client
/// reads off the unit as it draws it: the step a Fold stands at is the
/// model's, but whether a drawn row offers a staged Fold, a binary one or
/// none is decided by the drawing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FoldDisclosure {
    Binary { folded: bool },
    Staged(FoldStep),
}

impl FoldDisclosure {
    /// A press on the line an Activity drawn with this grammar stands as,
    /// for a Client that draws it a line: on its header, holding its content
    /// back while it stands shut, so a shut one opens one step and an open
    /// one shuts.
    pub fn header_press(self) -> UnitPress {
        UnitPress {
            on_marker: false,
            on_header: true,
            hides_content: match self {
                Self::Staged(step) => step == FoldStep::Folded,
                Self::Binary { folded } => folded,
            },
        }
    }

    /// A press on what opens a Peek the rest of the way: its fold marker.
    pub fn marker_press(self) -> UnitPress {
        UnitPress {
            on_marker: true,
            on_header: false,
            hides_content: true,
        }
    }
}

/// Where in a drawn unit the reader pressed, resolved by the Client that drew
/// it: whether on the row its fold marker was drawn on, whether among its
/// header rows, and whether the unit as drawn holds content back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnitPress {
    pub on_marker: bool,
    pub on_header: bool,
    pub hides_content: bool,
}

/// When each Active Command or Tool Call a Client shows first appeared to it,
/// at the moments the Client handed in. Time stays out of the projection:
/// a tick reads these ages, and a view's Fold grows only when a threshold is
/// crossed.
#[derive(Clone, Debug, Default)]
pub(crate) struct LiveOutputs {
    started_at: HashMap<ActivityId, Instant>,
}

impl LiveOutputs {
    /// Records the first sighting of each of `active` at `now`, and forgets
    /// those no longer among them.
    pub(crate) fn sight(&mut self, active: &HashSet<ActivityId>, now: Instant) {
        self.started_at
            .retain(|activity_id, _| active.contains(activity_id));
        for activity_id in active.iter().copied() {
            self.started_at.entry(activity_id).or_insert(now);
        }
    }

    /// The live outputs first sighted at least `threshold_ms` before `now`.
    pub(crate) fn aged(
        &self,
        now: Instant,
        threshold_ms: u64,
    ) -> impl Iterator<Item = ActivityId> + '_ {
        self.started_at
            .iter()
            .filter(move |(_, started_at)| {
                now.saturating_duration_since(**started_at).as_millis() >= u128::from(threshold_ms)
            })
            .map(|(activity_id, _)| *activity_id)
    }
}

/// A unit of the open Session's Transcript a reader pressed, with how it was
/// drawn and where in it the press fell, as the Client that drew it resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PressedUnit {
    /// An Activity, drawn with `fold`, pressed at `press`.
    Activity {
        activity_id: ActivityId,
        fold: FoldDisclosure,
        press: UnitPress,
    },
    /// A Group's unit, pressed at `press`.
    Group {
        group_id: ActivityId,
        press: UnitPress,
    },
}

/// What a reader does to how far the open Session's Transcript is opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unfolding {
    /// The reader pressed a unit.
    Press(PressedUnit),
    /// The reader flips one settled Turn between its marker and its work.
    ToggleTurn(TurnId),
    /// The reader flips every Activity between folded and expanded by
    /// default.
    ToggleFoldPosture,
    /// The reader flips every Group between collapsed and expanded by
    /// default. With grouping off there is no Group to flip, and a posture
    /// flipped unseen would only surprise the reader when grouping came back,
    /// so it does nothing.
    ToggleGroupPosture,
    /// The reader flips every settled Turn between folded and expanded by
    /// default.
    ToggleTurnPosture,
}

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
    pub(crate) fn set_fold_step(&self, activity_id: ActivityId, step: FoldStep) {
        self.folds.borrow_mut().set_step(activity_id, step);
    }

    /// The reader opens an Activity in full.
    pub(crate) fn expand_activity(&self, activity_id: ActivityId) {
        self.folds.borrow_mut().expand(activity_id);
    }

    /// The reader folds an Activity.
    pub fn fold_activity(&self, activity_id: ActivityId) {
        self.folds.borrow_mut().fold(activity_id);
    }

    /// The reader pressed the Activity `activity_id`, drawn with `fold`, at
    /// `press`: a folded one holding content back opens to its Peek, a Peek
    /// opens the rest of the way at its marker and folds at its header, an
    /// expanded one folds at its header; a binary Fold opens where it holds
    /// content back and folds at the header of one standing open.
    pub(crate) fn press_activity(
        &self,
        activity_id: ActivityId,
        fold: FoldDisclosure,
        press: UnitPress,
    ) {
        match fold {
            FoldDisclosure::Staged(FoldStep::Folded) => {
                if press.hides_content {
                    self.set_fold_step(activity_id, FoldStep::Peek);
                }
            }
            FoldDisclosure::Staged(FoldStep::Peek) => {
                if press.on_marker {
                    self.set_fold_step(activity_id, FoldStep::Expanded);
                } else if press.on_header {
                    self.set_fold_step(activity_id, FoldStep::Folded);
                }
            }
            FoldDisclosure::Staged(FoldStep::Expanded) => {
                if press.on_header {
                    self.set_fold_step(activity_id, FoldStep::Folded);
                }
            }
            FoldDisclosure::Binary { folded } => {
                if press.hides_content {
                    self.expand_activity(activity_id);
                } else if press.on_header && !folded {
                    self.fold_activity(activity_id);
                }
            }
        }
    }

    /// The reader pressed the Group `group_id` at `press`: one holding
    /// members back opens, and one standing open collapses at its header.
    pub(crate) fn press_group(&self, group_id: ActivityId, press: UnitPress) {
        if press.hides_content {
            self.expand_group(group_id);
        } else if press.on_header && !self.is_collapsed(group_id) {
            self.collapse_group(group_id);
        }
    }

    /// The reader flips every Activity's opening posture.
    pub fn toggle_fold_posture(&self) {
        self.folds.borrow_mut().toggle_posture();
    }

    /// Refolds the Fold axis to `posture`, giving up every per-Activity fold
    /// the reader had made (and any automatic promotion).
    pub(crate) fn refold_activities(&self, posture: FoldPosture) {
        self.folds.borrow_mut().reset_to(posture);
    }

    /// Whether this view's fold posture is currently expanded-by-default.
    pub fn fold_posture_is_open(&self) -> bool {
        self.folds.borrow().is_open()
    }

    /// Whether an Active Command or Tool Call is still owed its growth: no
    /// promotion and no step the reader set stands for it yet.
    pub(crate) fn can_auto_promote(&self, activity_id: ActivityId) -> bool {
        self.folds.borrow().can_auto_promote(activity_id)
    }

    /// An Active Command or Tool Call grows into view, having run long
    /// enough to be watched.
    pub(crate) fn auto_promote(&self, activity_id: ActivityId) {
        self.folds.borrow_mut().auto_promote(activity_id);
    }

    /// Lets go of the growth of every Activity no longer among `active`.
    pub(crate) fn retain_automatic_promotions(&self, active: &HashSet<ActivityId>) {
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
    pub(crate) fn collapse_group(&self, group_id: ActivityId) {
        self.groups.borrow_mut().collapse(group_id);
    }

    /// The reader flips every Group's opening posture.
    pub fn toggle_group_posture(&self) {
        self.groups.borrow_mut().toggle_posture();
    }

    /// Refolds the Group axis to `posture`, giving up every per-Group fold the
    /// reader had made.
    pub(crate) fn refold_groups(&self, posture: GroupPosture) {
        self.groups.borrow_mut().reset_to(posture);
    }

    /// Whether this view's group posture is currently expanded-by-default.
    pub fn group_posture_is_open(&self) -> bool {
        self.groups.borrow().is_open()
    }

    /// Whether a settled Turn stands behind its Turn Fold.
    #[cfg(test)]
    pub(crate) fn is_turn_folded(&self, turn_id: TurnId) -> bool {
        self.turns.borrow().is_folded(turn_id)
    }

    /// The reader flips one Turn between its marker and its work.
    pub(crate) fn toggle_turn(&self, turn_id: TurnId) {
        self.turns.borrow_mut().toggle(turn_id);
    }

    /// Opens one Turn against the axis, as an interrupt does.
    pub(crate) fn expand_turn(&self, turn_id: TurnId) {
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
