//! What a command of the Usage Metrics view chooses among: a machine, a
//! range, a measure, a tab and a panel. The catalog names each, since a
//! command carries its choice; what the view makes of a choice, its words,
//! its figures and where it stands, is the drawing Client's.

use shaman_protocol::Origin;

use crate::remotes::{KnownRemotes, RemoteLeftReason, RemoteRenames};

/// The one machine a Usage Metrics view reads: this machine each time the
/// Client starts, and another only by the reader's own choice of it there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetricsMachine(Origin);

impl Default for MetricsMachine {
    fn default() -> Self {
        Self(Origin::Local)
    }
}

impl MetricsMachine {
    pub fn origin(&self) -> &Origin {
        &self.0
    }

    /// The machines the view's selector offers: this one, then each paired
    /// Remote this machine can speak with, reachable or not, in the order
    /// the Server lists them. None at all where that leaves nothing to
    /// choose between.
    pub fn offered(remotes: &KnownRemotes) -> Vec<Origin> {
        let paired: Vec<_> = remotes
            .listed()
            .iter()
            .filter(|remote| RemoteLeftReason::from_terminal_status(remote.status).is_none())
            .map(|remote| Origin::Remote(remote.name.clone()))
            .collect();
        if paired.is_empty() {
            return paired;
        }
        std::iter::once(Origin::Local).chain(paired).collect()
    }

    /// The place among [`Self::offered`] of the machine after this one, the
    /// last turning back to the first.
    pub fn next(&self, remotes: &KnownRemotes) -> usize {
        let offered = Self::offered(remotes);
        offered
            .iter()
            .position(|origin| *origin == self.0)
            .map_or(0, |place| (place + 1) % offered.len())
    }

    /// Chooses the machine at `place` among [`Self::offered`], answering
    /// whether that moved it. A place past the last names none.
    pub fn choose(&mut self, place: usize, remotes: &KnownRemotes) -> bool {
        Self::offered(remotes)
            .into_iter()
            .nth(place)
            .is_some_and(|origin| self.move_to(origin))
    }

    /// Falls back to this machine where it stood on `origin`, whose Pairing
    /// ended, answering whether it did.
    pub fn leave(&mut self, origin: &Origin) -> bool {
        self.0 == *origin && self.move_to(Origin::Local)
    }

    /// Follows the Remote it stands on under its new name.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        renames.apply_origin(&mut self.0);
    }

    fn move_to(&mut self, origin: Origin) -> bool {
        let moved = self.0 != origin;
        self.0 = origin;
        moved
    }
}

/// The span of time a Usage Metrics view covers, ending with the present.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MetricsRange {
    /// Today's local hours, a bucket each.
    Today,
    /// Today and the 6 local days before it, a bucket each.
    SevenDays,
    /// Today and the 29 local days before it, a bucket each.
    #[default]
    ThirtyDays,
    /// This calendar month and the 11 before it, a bucket each.
    Year,
    /// Every calendar month since the earliest timed work's, gathered into
    /// quarters and then into years past as many months as the view shows.
    AllTime,
}

impl MetricsRange {
    /// Every range, in the order the range bar lists them and `1`–`5` and
    /// `[`/`]` step through them.
    pub const ALL: [Self; 5] = [
        Self::Today,
        Self::SevenDays,
        Self::ThirtyDays,
        Self::Year,
        Self::AllTime,
    ];
}

/// What the y-axis measures. Every report carries them all, so choosing
/// one reads nothing.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MetricsMeasure {
    /// Cost, in billionths of a dollar, as Cost Coverage counts it.
    #[default]
    Cost,
    /// The blended token figure every other surface shows.
    Tokens,
    /// The top-level Sessions that did any work, each counted once, its
    /// Subagents not among them.
    Sessions,
}

impl MetricsMeasure {
    /// Every measure, in the order the view offers them.
    pub const ALL: [Self; 3] = [Self::Cost, Self::Tokens, Self::Sessions];
}

/// A tab of the view, beneath its title bar and above the range bar.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum MetricsTab {
    /// The chart of what was consumed, where the view opens.
    #[default]
    Overview,
    /// Panels saying how the work went.
    Insights,
}

impl MetricsTab {
    /// Every tab, in the order the tab bar lists them.
    pub const ALL: [Self; 2] = [Self::Overview, Self::Insights];
}

/// A panel of the Insights tab.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum InsightsPanel {
    /// The Turns placed in each hour of the reader's week.
    WhenYouWork,
    /// How long Turns took to Settle, and how they ended.
    Turns,
    /// How often each Tool was used, and how many of those uses failed.
    Tools,
    /// How many Compactions there were, of each trigger and how many
    /// failed, and how much of the context they freed.
    Compactions,
    /// How much of the input was read from cache, and an estimate of
    /// what that saved.
    Cache,
    /// How many Approvals were asked, and how each was decided.
    Approvals,
    /// How Cost divides between the user's own Sessions and the work
    /// delegated to Subagents and Sidekicks.
    Delegation,
    /// The Workspaces the range's work was done in, ranked by Cost, each
    /// opening its trend on Overview.
    Workspaces,
}

/// Why a Usage Metrics view has no fresh figures to show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MetricsReadRefusal {
    /// The Server answered, and refused the read, in its own words.
    Refused(String),
    /// The read never reached a Server that could answer it, for the reason
    /// given: an Origin that stopped answering, or a request that failed.
    Failed(String),
}

impl MetricsReadRefusal {
    /// The reason, in whoever's words gave it.
    pub fn reason(&self) -> &str {
        match self {
            Self::Refused(reason) | Self::Failed(reason) => reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::RemoteStatus;

    use super::*;
    use crate::remotes::RemoteRenamed;

    fn remote(name: &str) -> Origin {
        Origin::Remote(name.to_owned())
    }

    fn paired(listing: &[(&str, RemoteStatus)]) -> KnownRemotes {
        let mut remotes = KnownRemotes::default();
        remotes.hear(
            listing
                .iter()
                .map(|(name, status)| crate::fixtures::remote(name, name, *status))
                .collect(),
        );
        remotes
    }

    #[test]
    fn the_machines_offered_are_this_one_then_each_remote_and_none_without_any() {
        assert_eq!(MetricsMachine::offered(&KnownRemotes::default()), []);
        assert_eq!(
            MetricsMachine::offered(&paired(&[("gone", RemoteStatus::Revoked)])),
            []
        );
        assert_eq!(
            MetricsMachine::offered(&paired(&[
                ("studio", RemoteStatus::Available),
                ("gone", RemoteStatus::Revoked),
                ("older", RemoteStatus::Behind),
                ("attic", RemoteStatus::Unavailable),
            ])),
            [Origin::Local, remote("studio"), remote("attic")]
        );
    }

    #[test]
    fn the_machine_starts_on_this_one_and_moves_only_among_those_offered() {
        let remotes = paired(&[
            ("studio", RemoteStatus::Available),
            ("attic", RemoteStatus::Available),
        ]);
        let mut machine = MetricsMachine::default();
        assert_eq!(*machine.origin(), Origin::Local);

        for expected in [remote("studio"), remote("attic"), Origin::Local] {
            assert!(machine.choose(machine.next(&remotes), &remotes));
            assert_eq!(*machine.origin(), expected);
        }

        assert!(!machine.choose(0, &remotes), "it stands there already");
        assert!(!machine.choose(3, &remotes), "no machine stands there");
        assert!(!machine.choose(0, &KnownRemotes::default()));
        assert_eq!(*machine.origin(), Origin::Local);
    }

    #[test]
    fn a_machine_whose_pairing_ends_falls_back_to_this_one_and_a_renamed_one_is_followed() {
        let remotes = paired(&[("studio", RemoteStatus::Available)]);
        let mut machine = MetricsMachine::default();
        machine.choose(1, &remotes);

        machine.rename_origins(&RemoteRenames::from_renamed(&[RemoteRenamed {
            from: "studio".to_owned(),
            to: "loft".to_owned(),
        }]));
        assert_eq!(*machine.origin(), remote("loft"));

        assert!(!machine.leave(&remote("studio")));
        assert!(machine.leave(&remote("loft")));
        assert_eq!(*machine.origin(), Origin::Local);
        assert!(!machine.leave(&Origin::Local));
    }
}
