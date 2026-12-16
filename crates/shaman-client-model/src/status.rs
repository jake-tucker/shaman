//! The four status roles a Client's theme paints what stands with: info,
//! warning, error and success. Which role a Session's Standing, an Activity's
//! status and how a piece of a Transcript's work stands take is the model's,
//! one mapping for every Client; which colour each role is painted in is each
//! Client's theme's.

use shaman_protocol::{Activity, ActivityStatus, SessionStanding};

use crate::transcript::{CutShort, TurnState};

/// A role a theme paints a status in.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StatusRole {
    /// Work under way, or waiting.
    Info,
    /// Wanting the reader, or cut off by a stop.
    Warning,
    /// Gone wrong.
    Error,
    /// Done.
    Success,
}

impl StatusRole {
    /// The role a listed Session's Standing takes: Working and Monitoring
    /// info, Needs Intervention warning, Failed error and Done success.
    pub const fn of_standing(standing: SessionStanding) -> Self {
        match standing {
            SessionStanding::NeedsIntervention(_) => Self::Warning,
            SessionStanding::Working | SessionStanding::Monitoring => Self::Info,
            SessionStanding::Failed => Self::Error,
            SessionStanding::Done => Self::Success,
        }
    }

    /// The role an Activity's status takes, as how it stands takes one
    /// ([`WorkStanding::of_status`]): none for a status this build does not
    /// know.
    pub fn of_status(status: ActivityStatus) -> Option<Self> {
        WorkStanding::of_status(status).map(WorkStanding::role)
    }
}

/// How a piece of a Transcript's work stands, as its mark shows it: a Turn
/// Fold's, a Group's or an Activity's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkStanding {
    Running,
    Done,
    /// Settled short of success, one way or the other.
    Short(CutShort),
}

impl WorkStanding {
    /// How a Turn stands.
    pub const fn of_turn(outcome: &TurnState) -> Self {
        match outcome {
            TurnState::Working(_) => Self::Running,
            TurnState::Completed => Self::Done,
            TurnState::Interrupted => Self::Short(CutShort::Stopped),
            TurnState::Failed => Self::Short(CutShort::Failed),
        }
    }

    /// Settled, the worst way any of its parts settled short, if any did.
    pub const fn settled(worst: Option<CutShort>) -> Self {
        match worst {
            Some(way) => Self::Short(way),
            None => Self::Done,
        }
    }

    /// How an Activity standing at `status` stands: running, done, or
    /// settled short, interrupted as the stop a stopped Turn is rather than
    /// as the work going wrong. A status this build does not know says
    /// nothing of how it stands.
    pub const fn of_status(status: ActivityStatus) -> Option<Self> {
        match status {
            ActivityStatus::Active => Some(Self::Running),
            ActivityStatus::Completed => Some(Self::Done),
            ActivityStatus::Failed => Some(Self::Short(CutShort::Failed)),
            ActivityStatus::Interrupted => Some(Self::Short(CutShort::Stopped)),
            ActivityStatus::Unknown => None,
        }
    }

    /// How an Activity stands: by its status, an Error Activity as a failure
    /// whatever its status; one with no status, or one this build does not
    /// know, says nothing.
    pub fn of_activity(activity: &Activity) -> Option<Self> {
        match activity {
            Activity::Error { .. } => Some(Self::Short(CutShort::Failed)),
            _ => activity.status().and_then(Self::of_status),
        }
    }

    /// The role it takes: running info, done success, stopped warning and
    /// failed error.
    pub const fn role(self) -> StatusRole {
        match self {
            Self::Running => StatusRole::Info,
            Self::Done => StatusRole::Success,
            Self::Short(CutShort::Stopped) => StatusRole::Warning,
            Self::Short(CutShort::Failed) => StatusRole::Error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::Waiting;

    #[test]
    fn a_standing_takes_the_role_the_glossary_gives_it() {
        assert_eq!(
            [
                SessionStanding::NeedsIntervention(Waiting::default()),
                SessionStanding::Working,
                SessionStanding::Failed,
                SessionStanding::Monitoring,
                SessionStanding::Done,
            ]
            .map(StatusRole::of_standing),
            [
                StatusRole::Warning,
                StatusRole::Info,
                StatusRole::Error,
                StatusRole::Info,
                StatusRole::Success,
            ]
        );
    }

    #[test]
    fn an_activitys_status_and_how_work_stands_take_one_mapping() {
        for (status, standing) in [
            (ActivityStatus::Active, WorkStanding::Running),
            (ActivityStatus::Completed, WorkStanding::Done),
            (
                ActivityStatus::Failed,
                WorkStanding::Short(CutShort::Failed),
            ),
            (
                ActivityStatus::Interrupted,
                WorkStanding::Short(CutShort::Stopped),
            ),
        ] {
            assert_eq!(StatusRole::of_status(status), Some(standing.role()));
        }
        assert_eq!(StatusRole::of_status(ActivityStatus::Unknown), None);
        assert_eq!(WorkStanding::of_status(ActivityStatus::Unknown), None);
        assert_eq!(
            WorkStanding::of_turn(&TurnState::Interrupted).role(),
            StatusRole::Warning
        );
        assert_eq!(WorkStanding::settled(None).role(), StatusRole::Success);
    }
}
