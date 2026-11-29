//! The words a Sidebar row says of its Session, where those words name no
//! cell, no style and no glyph: what its Standing is called and in which
//! colour of feedback it is drawn, what its right slot reads, how a duration
//! and an age are put, and what the Sidebar's own affordances say. Each Client
//! draws them its own way; they are said one way in both.

use shaman_protocol::{SessionStanding, SessionTimestamp};

/// What follows the Title of a Session the Client could not read.
pub const UNREADABLE_MARKER: &str = "[unreadable]";

/// What the rule opening the settled shelf calls it.
pub const SETTLED_DIVIDER: &str = "Settled";

/// What the context menu's items say: to open a row's Session, and to move it
/// to the shelf it is not on.
pub const OPEN: &str = "Open";
pub const SETTLE: &str = "Settle";
pub const UNSETTLE: &str = "Unsettle";

/// What the affordance closing a capped settled shelf says, `count` being how
/// many rows asking brings up.
pub fn show_more(count: usize) -> String {
    format!("Show {count} more")
}

/// What the Sidebar says in place of a list there is nothing to draw: that it
/// is still asking, that a search matched nothing, or that there is no work
/// yet — in the one Workspace it is narrowed to, where it is.
pub const LOADING: &str = "Loading sessions…";
pub const NO_MATCH: &str = "No sessions match";
pub const NONE_IN_WORKSPACE: &str = "No sessions in this workspace";
pub const NONE_YET: &str = "No sessions yet";

/// Which colour of feedback a Standing is drawn in: a Client paints each from
/// its own theme.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Feedback {
    Warning,
    Info,
    Error,
    Success,
}

/// What an active row's right slot reads while its Session stands as it
/// does: how long it has been Working or Monitoring, or a word.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StandingSlot {
    WorkingDuration,
    /// How long the Session has been waiting on its Watches, read the way a
    /// Working duration is.
    MonitoringDuration,
    Word(&'static str),
}

/// How a Session in a Standing is presented: the feedback its Rail and word
/// are drawn in, and what its right slot reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StandingPresentation {
    pub feedback: Feedback,
    pub slot: StandingSlot,
}

/// How a Session in `standing` is presented.
///
/// Viewed suppresses settled outcomes already seen by any Client. Approval and
/// Input remain tied to the reserved Needs Intervention variant under issue #168
/// (<https://github.com/jake-tucker/shaman/issues/168>).
pub const fn standing_presentation(standing: SessionStanding) -> StandingPresentation {
    match standing {
        SessionStanding::NeedsIntervention => StandingPresentation {
            feedback: Feedback::Warning,
            slot: StandingSlot::Word("Needs intervention"),
        },
        SessionStanding::Working => StandingPresentation {
            feedback: Feedback::Info,
            slot: StandingSlot::WorkingDuration,
        },
        SessionStanding::Failed => StandingPresentation {
            feedback: Feedback::Error,
            slot: StandingSlot::Word("Failed"),
        },
        SessionStanding::Monitoring => StandingPresentation {
            feedback: Feedback::Info,
            slot: StandingSlot::MonitoringDuration,
        },
        SessionStanding::Done => StandingPresentation {
            feedback: Feedback::Success,
            slot: StandingSlot::Word("Done"),
        },
    }
}

/// The word a Standing is called by, alone: where a row says how long a
/// Session has been at it, this is what it says it has been doing.
pub const fn standing_word(standing: SessionStanding) -> &'static str {
    match standing_presentation(standing).slot {
        StandingSlot::WorkingDuration => "Working",
        StandingSlot::MonitoringDuration => "Monitoring",
        StandingSlot::Word(word) => word,
    }
}

/// When a listed Session's live readings began: the durations its right slot
/// counts from, whichever of them its Standing presents.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Liveness {
    pub working_since: Option<SessionTimestamp>,
    pub monitoring_since: Option<SessionTimestamp>,
}

/// What an active row's right slot reads. Working comes first, because live
/// work is what a reader scanning the column is looking for, and Monitoring
/// reads the same way with how long the Session has been waiting; under them
/// stands the compact time since the Session last moved, which is what a row
/// says when there is nothing louder to say.
pub fn active_slot(
    standing: Option<SessionStanding>,
    liveness: Liveness,
    updated_at: SessionTimestamp,
    now: u64,
) -> String {
    match standing.map(|standing| standing_presentation(standing).slot) {
        Some(StandingSlot::WorkingDuration) => liveness.working_since.map_or_else(
            || compact_age(updated_at, now),
            |since| format!("Working {}", working_duration(since, now)),
        ),
        Some(StandingSlot::MonitoringDuration) => liveness.monitoring_since.map_or_else(
            || compact_age(updated_at, now),
            |since| format!("Monitoring {}", working_duration(since, now)),
        ),
        Some(StandingSlot::Word(word)) => word.to_owned(),
        None => compact_age(updated_at, now),
    }
}

/// How long work has been running, read the way t3 reads it: seconds until
/// there is a minute to say, then minutes, then hours and the minutes past
/// them. Unlike the compact age beside it this is a duration rather than an
/// age, so it is granular enough to be seen moving.
pub fn working_duration(since: SessionTimestamp, now: u64) -> String {
    let seconds = now.saturating_sub(since.0) / 1_000;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    format!("{}h {}m", minutes / 60, minutes % 60)
}

/// How long ago `at` was, in the one unit that says it most compactly: "now"
/// under a minute, then minutes, hours and days.
pub fn compact_age(at: SessionTimestamp, now: u64) -> String {
    let elapsed_seconds = now.saturating_sub(at.0) / 1_000;
    match elapsed_seconds {
        0..=59 => "now".to_owned(),
        60..=3_599 => format!("{}m", elapsed_seconds / 60),
        3_600..=86_399 => format!("{}h", elapsed_seconds / 3_600),
        _ => format!("{}d", elapsed_seconds / 86_400),
    }
}

/// When a Session last moved, said in a sentence, as a card telling more of a
/// row than its line does says it.
pub fn last_moved(updated_at: SessionTimestamp, now: u64) -> String {
    match compact_age(updated_at, now).as_str() {
        "now" => "Last moved just now".to_owned(),
        age => format!("Last moved {age} ago"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60_000;

    #[test]
    fn each_standing_is_presented_in_its_feedback_with_its_word() {
        for (standing, feedback, word) in [
            (
                SessionStanding::NeedsIntervention,
                Feedback::Warning,
                "Needs intervention",
            ),
            (SessionStanding::Working, Feedback::Info, "Working"),
            (SessionStanding::Failed, Feedback::Error, "Failed"),
            (SessionStanding::Monitoring, Feedback::Info, "Monitoring"),
            (SessionStanding::Done, Feedback::Success, "Done"),
        ] {
            assert_eq!(standing_presentation(standing).feedback, feedback);
            assert_eq!(standing_word(standing), word);
        }
    }

    #[test]
    fn the_right_slot_counts_live_work_and_otherwise_says_its_word_or_age() {
        let now = 100 * MINUTE;
        let since = Liveness {
            working_since: Some(SessionTimestamp(now - 252_000)),
            monitoring_since: Some(SessionTimestamp(now - 18 * MINUTE)),
        };
        let updated = SessionTimestamp(now - 5 * MINUTE);
        let slot = |standing| active_slot(standing, since, updated, now);
        assert_eq!(slot(Some(SessionStanding::Working)), "Working 4m");
        assert_eq!(slot(Some(SessionStanding::Monitoring)), "Monitoring 18m");
        assert_eq!(slot(Some(SessionStanding::Failed)), "Failed");
        assert_eq!(slot(None), "5m");
        // Working with no moment it began falls back to the age.
        assert_eq!(
            active_slot(
                Some(SessionStanding::Working),
                Liveness::default(),
                updated,
                now
            ),
            "5m"
        );
    }

    #[test]
    fn durations_and_ages_take_the_coarsest_unit_that_says_something() {
        let at = SessionTimestamp(0);
        assert_eq!(working_duration(at, 42_000), "42s");
        assert_eq!(working_duration(at, 4 * MINUTE + 12_000), "4m");
        assert_eq!(working_duration(at, 125 * MINUTE), "2h 5m");
        assert_eq!(compact_age(at, 30_000), "now");
        assert_eq!(compact_age(at, 9 * MINUTE), "9m");
        assert_eq!(compact_age(at, 300 * MINUTE), "5h");
        assert_eq!(compact_age(at, 3 * 24 * 60 * MINUTE), "3d");
        assert_eq!(last_moved(at, 30_000), "Last moved just now");
        assert_eq!(last_moved(at, 2 * MINUTE), "Last moved 2m ago");
        assert_eq!(show_more(5), "Show 5 more");
    }
}
