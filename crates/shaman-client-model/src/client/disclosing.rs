//! What a reader does to how far the open Session's Transcript is opened,
//! unit by unit and posture by posture. Which unit a press on screen falls
//! on is the Client's to resolve; what pressing it does is the model's.

use shaman_protocol::Activity;

use super::ClientModel;
use crate::{
    transcript::{FoldStep, Grouping, TranscriptFolds, resolved_fold_step},
    view::{PressedUnit, SessionView, Unfolding},
};

impl ClientModel {
    /// The step `activity`, of the open Session, presents at under the
    /// reader's disclosure: what a Client reads to draw it open or shut, and
    /// what a row's revision already moves with.
    pub fn fold_step(&self, activity: &Activity) -> FoldStep {
        match self
            .open
            .reference()
            .and_then(|reference| self.views.get(reference))
        {
            Some(view) => view.read(|folds, _, _| resolved_fold_step(folds, activity)),
            None => resolved_fold_step(
                &TranscriptFolds::opening_at(self.settings.transcript.default_fold_posture),
                activity,
            ),
        }
    }

    /// Carries out `unfolding` on the open Session's view.
    pub(crate) fn disclose(&mut self, unfolding: Unfolding) {
        if unfolding == Unfolding::ToggleGroupPosture
            && Grouping::of(&self.settings.transcript) == Grouping::Off
        {
            return;
        }
        let Some(reference) = self.open.reference().cloned() else {
            return;
        };
        let view: &SessionView = self.hold_view(reference);
        match unfolding {
            Unfolding::Press(PressedUnit::Activity {
                activity_id,
                fold,
                press,
            }) => view.press_activity(activity_id, fold, press),
            Unfolding::Press(PressedUnit::Group { group_id, press }) => {
                view.press_group(group_id, press);
            }
            Unfolding::ToggleTurn(turn_id) => view.toggle_turn(turn_id),
            Unfolding::ToggleFoldPosture => view.toggle_fold_posture(),
            Unfolding::ToggleGroupPosture => view.toggle_group_posture(),
            Unfolding::ToggleTurnPosture => view.toggle_turn_posture(),
        }
    }
}
