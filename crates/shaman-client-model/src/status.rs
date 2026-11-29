//! The four status roles a Client's theme paints what stands with: info,
//! warning, error and success. Which role a Session's Standing, an Activity's
//! status and how a piece of a Transcript's work stands take is the model's,
//! one mapping for every Client; which colour each role is painted in is each
//! Client's theme's.

use shaman_protocol::{Activity, ActivityStatus, SessionStanding};

use crate::transcript::{CutShort, SettledTurn};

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
            SessionStanding::NeedsIntervention => Self::Warning,
            SessionStanding::Working | SessionStanding::Monitoring => Self::Info,
            SessionStanding::Failed => Self::Error,
            SessionStanding::Done => Self::Success,
        }
    }

    /// The role an Activity's status takes: running info, completed success,
    /// failed error, and interrupted warning, the face a stopped Turn wears,
    /// so a stop reads as a stop rather than as the work going wrong. A
    /// status this build does not know takes none.
    pub const fn of_status(status: ActivityStatus) -> Option<Self> {
        match status {
            ActivityStatus::Active => Some(Self::Info),
            ActivityStatus::Completed => Some(Self::Success),
            ActivityStatus::Failed => Some(Self::Error),
            ActivityStatus::Interrupted => Some(Self::Warning),
            ActivityStatus::Unknown => None,
        }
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
    /// How a settled Turn stands.
    pub const fn of_turn(outcome: SettledTurn) -> Self {
        match outcome {
            SettledTurn::Completed => Self::Done,
            SettledTurn::Interrupted => Self::Short(CutShort::Stopped),
            SettledTurn::Failed => Self::Short(CutShort::Failed),
        }
    }

    /// Settled, the worst way any of its parts settled short, if any did.
    pub const fn settled(worst: Option<CutShort>) -> Self {
        match worst {
            Some(way) => Self::Short(way),
            None => Self::Done,
        }
    }

    /// How an Activity stands: an Error Activity as a failure whatever its
    /// status, and one of a status this build does not know as done.
    pub fn of_activity(activity: &Activity) -> Self {
        match (activity, activity.status()) {
            (_, Some(ActivityStatus::Active)) => Self::Running,
            (Activity::Error { .. }, _) | (_, Some(ActivityStatus::Failed)) => {
                Self::Short(CutShort::Failed)
            }
            (_, Some(ActivityStatus::Interrupted)) => Self::Short(CutShort::Stopped),
            _ => Self::Done,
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

    #[test]
    fn a_standing_takes_the_role_the_glossary_gives_it() {
        assert_eq!(
            [
                SessionStanding::NeedsIntervention,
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
        assert_eq!(
            WorkStanding::of_turn(SettledTurn::Interrupted).role(),
            StatusRole::Warning
        );
        assert_eq!(WorkStanding::settled(None).role(), StatusRole::Success);
    }
}
