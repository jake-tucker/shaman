//! What a reader does to how far the open Session's Transcript is opened,
//! unit by unit and posture by posture. Which unit a press on screen falls
//! on is the Client's to resolve; what pressing it does is the model's.

use super::ClientModel;
use crate::{
    transcript::Grouping,
    view::{PressedUnit, SessionView, Unfolding},
};

impl ClientModel {
    /// Carries out `disclosure` on the open Session's view.
    pub(crate) fn disclose(&mut self, disclosure: Unfolding) {
        if disclosure == Unfolding::ToggleGroupPosture
            && Grouping::of(&self.settings.transcript) == Grouping::Off
        {
            return;
        }
        let Some(reference) = self.open.reference().cloned() else {
            return;
        };
        let view: &SessionView = self.hold_view(reference);
        match disclosure {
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
