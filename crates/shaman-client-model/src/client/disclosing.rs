//! What a reader does to how far the open Session's Transcript is opened,
//! unit by unit and posture by posture. Which unit a press on screen falls
//! on is the Client's to resolve; what pressing it does is the model's.

use super::ClientModel;
use crate::{
    transcript::Grouping,
    view::{Disclosure, SessionView},
};

impl ClientModel {
    /// Carries out `disclosure` on the open Session's view.
    pub(crate) fn disclose(&mut self, disclosure: Disclosure) {
        if disclosure == Disclosure::ToggleGroupPosture
            && Grouping::of(&self.settings.transcript) == Grouping::Off
        {
            return;
        }
        let Some(reference) = self.open.reference().cloned() else {
            return;
        };
        let view: &SessionView = self.hold_view(reference);
        match disclosure {
            Disclosure::PressActivity {
                activity_id,
                fold,
                press,
            } => view.press_activity(activity_id, fold, press),
            Disclosure::PressGroup { group_id, press } => view.press_group(group_id, press),
            Disclosure::ToggleTurn(turn_id) => view.toggle_turn(turn_id),
            Disclosure::ToggleFoldPosture => view.toggle_fold_posture(),
            Disclosure::ToggleGroupPosture => view.toggle_group_posture(),
            Disclosure::ToggleTurnPosture => view.toggle_turn_posture(),
        }
    }
}
