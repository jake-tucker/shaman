//! What a reader does to how far the open Session's Transcript is opened,
//! unit by unit and posture by posture. Which unit a press on screen falls
//! on is the Client's to resolve; what pressing it does is the model's.

use shaman_protocol::{Activity, ActivityId, TurnId, TurnStatus};

use super::ClientModel;
use crate::{
    transcript::{
        FoldStep, Grouping, RevealedActivity, TranscriptFolds, TranscriptUnit, TurnState, UnitKey,
        resolved_fold_step,
    },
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
            Unfolding::ToggleTurn(turn_id) => {
                view.toggle_turn(turn_id);
                if !view.is_turn_folded(turn_id) {
                    self.open_live_groups(turn_id);
                }
            }
            Unfolding::ToggleFoldPosture => view.toggle_fold_posture(),
            Unfolding::ToggleGroupPosture => view.toggle_group_posture(),
            Unfolding::ToggleTurnPosture => view.toggle_turn_posture(),
        }
    }

    /// A reader opening live work asked to see the individual calls in
    /// order. Open their groups too, keeping the same disclosure state when
    /// the turn settles. A reader can still close individual groups.
    fn open_live_groups(&self, turn_id: TurnId) {
        if !self.settings.transcript.compact_progress
            || Grouping::of(&self.settings.transcript) == Grouping::Off
        {
            return;
        }
        let Some(view) = self
            .open
            .reference()
            .and_then(|reference| self.views.get(reference))
        else {
            return;
        };
        let groups = self.reading_transcript(|snapshot, _, provisional, disclosure| {
            if !snapshot
                .turns
                .iter()
                .any(|turn| turn.id == turn_id && turn.status == TurnStatus::Active)
            {
                return Vec::new();
            }
            self.transcript_plan
                .units(
                    self.transcript_generation,
                    snapshot,
                    provisional,
                    disclosure,
                )
                .iter()
                .filter_map(|unit| {
                    collapsed_group(unit, |members| members[0].turn_id() == Some(turn_id))
                })
                .collect()
        });
        for id in groups.into_iter().flatten() {
            view.expand_group(id);
        }
    }

    /// Reveals `activity_id` in the open Session's Transcript: closes any open
    /// Diff Sheet, opens whatever Turn Fold and Group hide the Activity's row,
    /// and returns the row and unit keys for the Client to scroll to.
    pub(crate) fn reveal_activity(&mut self, activity_id: ActivityId) -> Option<RevealedActivity> {
        self.close_diff_sheet();
        let reference = self.open.reference()?.clone();
        let foldable_turn = {
            let snapshot = self.open.snapshot()?;
            let activity = snapshot
                .activities
                .iter()
                .find(|activity| activity.id() == activity_id)?;
            activity.turn_id().filter(|turn_id| {
                snapshot.turns.iter().any(|turn| {
                    turn.id == *turn_id
                        && TurnState::of(turn.status, self.settings.transcript.compact_progress)
                            .is_some()
                })
            })
        };
        let view = self.hold_view(reference.clone());
        if let Some(turn_id) = foldable_turn {
            view.expand_turn(turn_id);
        }

        let collapsed_group = self
            .reading_transcript(|snapshot, _, provisional, disclosure| {
                let units = self.transcript_plan.units(
                    self.transcript_generation,
                    snapshot,
                    provisional,
                    disclosure,
                );
                units.iter().find_map(|unit| {
                    collapsed_group(unit, |members| {
                        members.iter().any(|member| member.id() == activity_id)
                    })
                })
            })
            .flatten();
        if let Some(group_id) = collapsed_group {
            self.hold_view(reference).expand_group(group_id);
        }

        let row_keys: Vec<_> = self
            .transcript_rows()?
            .rows()
            .iter()
            .map(|row| row.key)
            .collect();
        for (at, row_key) in row_keys.into_iter().enumerate() {
            let found = self
                .read_transcript_row(at, |units| {
                    units
                        .iter()
                        .find_map(|unit| revealed_unit_key(unit, activity_id))
                })
                .flatten();
            if let Some(unit_key) = found {
                return Some(RevealedActivity { row_key, unit_key });
            }
        }
        None
    }
}

fn collapsed_group(
    unit: &TranscriptUnit<'_>,
    matches: impl Fn(&[&Activity]) -> bool,
) -> Option<ActivityId> {
    match unit {
        TranscriptUnit::Group {
            members,
            expanded: false,
            ..
        } if matches(members) => Some(members[0].id()),
        TranscriptUnit::TurnMember(inner) => collapsed_group(inner, matches),
        _ => None,
    }
}

fn revealed_unit_key(unit: &TranscriptUnit<'_>, activity_id: ActivityId) -> Option<UnitKey> {
    match unit {
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity)
            if activity.id() == activity_id =>
        {
            Some(unit.key())
        }
        TranscriptUnit::TurnMember(inner) => revealed_unit_key(inner, activity_id),
        _ => None,
    }
}
