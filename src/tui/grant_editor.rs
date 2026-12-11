//! Where the keys stand in the editor of a Grant, and what they change there:
//! one Peer's, or the one an Invite is to give. What the draft holds and what
//! saving it does are the shared model's ([`GrantDraft`]); this is the rows it
//! is shown as, which are the same for both.

use shaman_client_model::paired_peers::{
    CUSTOM_GRANT_ABOUT, GrantChoice, GrantDraft, POSTURE_LIMIT, PRESET, capability_words,
    ceiling_words,
};

use crate::protocol::{PeerCapability, PostureCeiling};

/// What one row of the editor says.
#[derive(Clone, Debug)]
pub(super) struct RowWords {
    pub(super) row: String,
    /// What it stands at means.
    pub(super) about: &'static str,
}

/// One row of the editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GrantRow {
    /// The whole Grant, picked by a Preset or by pausing.
    Choice,
    Capability(PeerCapability),
    /// How far work may run on its own.
    Ceiling,
}

impl GrantRow {
    /// Every row, in the order they are drawn.
    pub(super) const ALL: [Self; PeerCapability::ALL.len() + 2] = {
        let mut rows = [Self::Choice; PeerCapability::ALL.len() + 2];
        let mut index = 0;
        while index < PeerCapability::ALL.len() {
            rows[index + 1] = Self::Capability(PeerCapability::ALL[index]);
            index += 1;
        }
        rows[PeerCapability::ALL.len() + 1] = Self::Ceiling;
        rows
    };

    /// What the row says of `draft`, and what that means.
    pub(super) fn words(self, draft: &GrantDraft) -> RowWords {
        let picked = |named: &str, label: &str, about| RowWords {
            row: format!("{named}  ‹ {label} ›"),
            about,
        };
        match self {
            Self::Choice => match draft.choice().map(GrantChoice::words) {
                Some(words) => picked(PRESET, words.label, words.about),
                None => picked(PRESET, "Custom", CUSTOM_GRANT_ABOUT),
            },
            Self::Capability(capability) => {
                let words = capability_words(capability);
                let mark = if draft.allows(capability) { "x" } else { " " };
                RowWords {
                    row: format!("[{mark}] {}", words.label),
                    about: words.about,
                }
            }
            Self::Ceiling => {
                let words = ceiling_words(draft.posture_ceiling());
                picked(POSTURE_LIMIT, words.label, words.about)
            }
        }
    }

    /// Takes the choice `step` after the one the row stands at in `draft`,
    /// or before it, round past the last.
    fn change(self, draft: &mut GrantDraft, step: isize) {
        match self {
            Self::Choice => draft.choose(beside(&GrantChoice::ALL, draft.choice(), step)),
            Self::Capability(capability) => draft.toggle(capability),
            Self::Ceiling => draft.set_posture_ceiling(beside(
                &PostureCeiling::ALL,
                Some(draft.posture_ceiling()),
                step,
            )),
        }
    }
}

/// The one of `offered` that is `step` from `current`, round past either end;
/// the nearest end where `current` is none of them.
fn beside<T: Copy + PartialEq>(offered: &[T], current: Option<T>, step: isize) -> T {
    let count = offered.len();
    let at = current.and_then(|current| offered.iter().position(|one| *one == current));
    let index = match at {
        Some(at) => (at.cast_signed() + step)
            .rem_euclid(count.cast_signed())
            .cast_unsigned(),
        None if step < 0 => count - 1,
        None => 0,
    };
    offered[index]
}

/// The row of the editor the keys are on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct GrantFocus(usize);

impl GrantFocus {
    pub(super) const fn index(self) -> usize {
        self.0
    }

    /// Moves the keys `step` rows on, round past either end.
    pub(super) const fn step(&mut self, step: isize) {
        self.0 = (self.0.cast_signed() + step)
            .rem_euclid(GrantRow::ALL.len().cast_signed())
            .cast_unsigned();
    }

    /// Changes in `draft` what the row the keys are on stands for.
    pub(super) fn change(self, draft: &mut GrantDraft, step: isize) {
        GrantRow::ALL[self.0].change(draft, step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::PeerGrantPreset;

    fn operate() -> GrantDraft {
        GrantDraft::new(PeerGrantPreset::Operate.grant())
    }

    #[test]
    fn the_keys_walk_every_row_and_come_round() {
        let mut focus = GrantFocus::default();
        focus.step(-1);
        assert_eq!(GrantRow::ALL[focus.index()], GrantRow::Ceiling);
        focus.step(1);
        assert_eq!(GrantRow::ALL[focus.index()], GrantRow::Choice);
    }

    #[test]
    fn a_whole_grant_is_picked_in_turn_and_one_of_the_readers_own_is_custom() {
        let mut draft = operate();
        let said = |draft: &GrantDraft| GrantRow::Choice.words(draft).row;
        assert_eq!(said(&draft), "Preset  ‹ Operate ›");
        GrantRow::Choice.change(&mut draft, 1);
        assert_eq!(said(&draft), "Preset  ‹ Full ›");
        GrantRow::Choice.change(&mut draft, 1);
        assert_eq!(said(&draft), "Preset  ‹ Paused ›");
        GrantRow::Choice.change(&mut draft, 1);
        assert_eq!(said(&draft), "Preset  ‹ Observe ›");
        GrantRow::Capability(PeerCapability::UsageRead).change(&mut draft, 1);
        assert_eq!(said(&draft), "Preset  ‹ Custom ›");
        GrantRow::Choice.change(&mut draft, -1);
        assert_eq!(said(&draft), "Preset  ‹ Paused ›");
    }

    #[test]
    fn a_limit_is_walked_both_ways_from_where_it_stands() {
        let mut draft = operate();
        GrantRow::Ceiling.change(&mut draft, -1);
        assert_eq!(draft.posture_ceiling(), PostureCeiling::Ask);
        GrantRow::Ceiling.change(&mut draft, -1);
        assert_eq!(draft.posture_ceiling(), PostureCeiling::Unrestricted);
        GrantRow::Ceiling.change(&mut draft, 1);
        assert_eq!(draft.posture_ceiling(), PostureCeiling::Ask);
    }
}
