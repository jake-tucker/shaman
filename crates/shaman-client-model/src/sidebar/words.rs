//! The words a Sidebar row says of its Session, where those words name no
//! cell, no style and no glyph: what its Standing is called and the
//! status role it is drawn in, what its right slot reads, how a duration
//! and an age are put, and what the Sidebar's own affordances say. Each Client
//! draws them its own way; they are said one way in both.

use std::fmt;
use std::path::Path;

use shaman_protocol::{SessionStanding, SessionTimestamp};

use crate::checkouts_and_paths::workspace_name;
use crate::status::StatusRole;

/// The word for a Session the Client could not read, spelled once for the
/// marker a sighted reader sees and the name a screen reader is told.
macro_rules! unreadable {
    () => {
        "unreadable"
    };
}

/// What a row says of a Session the Client could not read, to a reader who
/// does not see its marker.
pub const UNREADABLE: &str = unreadable!();

/// What follows the Title of a Session the Client could not read.
pub const UNREADABLE_MARKER: &str = concat!("[", unreadable!(), "]");

/// What the settled shelf is called: its heading says it, and a row on
/// it says it of itself.
pub const SETTLED: &str = "Settled";

/// The accessible name includes the count even when the shelf is closed.
pub fn settled_label(total: usize) -> String {
    format!("{SETTLED}, {total}")
}

/// What the context menu's items say: to open a row's Session, move it to the
/// shelf it is not on, rename it, choose its Icon, or delete it.
pub const OPEN: &str = "Open";
pub const SETTLE: &str = "Settle";
pub const UNSETTLE: &str = "Unsettle";
pub const RENAME: &str = "Rename";
pub const CHOOSE_ICON: &str = "Choose icon";
pub const DELETE: &str = "Delete";

/// What the affordance closing a capped settled shelf says, `count` being how
/// many rows asking brings up.
pub fn show_more(count: usize) -> String {
    format!("Show {count} more")
}

/// What the Sidebar says in place of a list there is nothing to draw: that it
/// is still asking, that a search matched nothing, or that there is no work
/// yet — on the one machine or in the one Workspace it is narrowed to, where it
/// is. Which it says is
/// [`super::SidebarListing::empty_reading`]'s.
pub const LOADING: &str = "Loading sessions…";
pub const NO_MATCH: &str = "No sessions match";
pub const NONE_IN_WORKSPACE: &str = "No sessions in this workspace";
pub const NONE_HERE: &str = "No sessions here yet";
pub const NONE_YET: &str = "No sessions yet";

/// Where a pending Move will take a Session once its Turn settles, as its row
/// says beside its Checkout State: the destination named as a row names a
/// Workspace.
pub fn bound_for(destination: &Path) -> String {
    format!("→ {}", workspace_name(destination))
}

/// The live work a Standing counts the duration of, and so the moment it
/// counts from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Counted {
    /// Since the work the Session is running began.
    Working,
    /// Since the Session began waiting on its Watches.
    Monitoring,
}

/// How a Session in a Standing is presented: the status role its Rail and
/// word are drawn in, which a Client paints from its own theme, its word, and
/// the live work its right slot counts beside the word, where it counts any.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StandingPresentation {
    pub feedback: StatusRole,
    pub word: &'static str,
    pub counts: Option<Counted>,
}

/// How a Session in `standing` is presented.
///
/// Viewed suppresses settled outcomes already seen by any Client. Needs
/// Intervention is one Standing whose word says what waits: "Needs approval",
/// "Needs an answer", or "Needs you".
pub const fn standing_presentation(standing: SessionStanding) -> StandingPresentation {
    let (word, counts) = match standing {
        SessionStanding::NeedsIntervention(waiting) => (waiting.words(), None),
        SessionStanding::Working => ("Working", Some(Counted::Working)),
        SessionStanding::Failed => ("Failed", None),
        SessionStanding::Monitoring => ("Monitoring", Some(Counted::Monitoring)),
        SessionStanding::Done => ("Done", None),
    };
    StandingPresentation {
        feedback: StatusRole::of_standing(standing),
        word,
        counts,
    }
}

/// The word a Standing is called by.
pub const fn standing_word(standing: SessionStanding) -> &'static str {
    standing_presentation(standing).word
}

/// When a listed Session's live readings began: the durations its right slot
/// counts from, whichever of them its Standing presents.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Liveness {
    pub working_since: Option<SessionTimestamp>,
    pub monitoring_since: Option<SessionTimestamp>,
}

impl Liveness {
    /// When the live work `counted` began.
    const fn since(self, counted: Counted) -> Option<SessionTimestamp> {
        match counted {
            Counted::Working => self.working_since,
            Counted::Monitoring => self.monitoring_since,
        }
    }
}

/// What an active row's right slot says. Written out whole it reads as the
/// TUI draws it; a Client that lays its parts out apart reads them here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RightSlot {
    /// Live work, counted: the Standing's word, and how long it has been so.
    Counted {
        word: &'static str,
        duration: String,
    },
    /// The Standing's word alone.
    Word(&'static str),
    /// Nothing louder to say: how long ago the Session last moved.
    Age(Age),
}

impl RightSlot {
    /// How long, where the slot counts live work.
    pub fn duration(&self) -> Option<&str> {
        match self {
            Self::Counted { duration, .. } => Some(duration),
            Self::Word(_) | Self::Age(_) => None,
        }
    }
}

impl fmt::Display for RightSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Counted { word, duration } => write!(f, "{word} {duration}"),
            Self::Word(word) => f.write_str(word),
            Self::Age(age) => age.fmt(f),
        }
    }
}

/// What an active row's right slot says. Working comes first, because live
/// work is what a reader scanning the column is looking for, and Monitoring
/// reads the same way with how long the Session has been waiting; under them
/// stands the compact time since the Session last moved, which is what a row
/// says when there is nothing louder to say.
pub fn active_slot(
    standing: Option<SessionStanding>,
    liveness: Liveness,
    updated_at: SessionTimestamp,
    now: u64,
) -> RightSlot {
    let Some(presentation) = standing.map(standing_presentation) else {
        return RightSlot::Age(compact_age(updated_at, now));
    };
    match presentation.counts {
        None => RightSlot::Word(presentation.word),
        Some(counted) => liveness.since(counted).map_or_else(
            || RightSlot::Age(compact_age(updated_at, now)),
            |since| RightSlot::Counted {
                word: presentation.word,
                duration: working_duration(since, now),
            },
        ),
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

/// How long ago something was, in the one unit that says it most compactly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Age {
    /// Under a minute.
    Now,
    Minutes(u64),
    Hours(u64),
    Days(u64),
}

impl Age {
    /// When a Session last moved, said in a sentence, as a card telling more
    /// of a row than its line does says it.
    pub fn last_moved(self) -> String {
        match self {
            Self::Now => "Last moved just now".to_owned(),
            age => format!("Last moved {age} ago"),
        }
    }
}

impl fmt::Display for Age {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Now => f.write_str("now"),
            Self::Minutes(minutes) => write!(f, "{minutes}m"),
            Self::Hours(hours) => write!(f, "{hours}h"),
            Self::Days(days) => write!(f, "{days}d"),
        }
    }
}

/// How long ago `at` was as of `now`.
pub const fn compact_age(at: SessionTimestamp, now: u64) -> Age {
    let elapsed_seconds = now.saturating_sub(at.0) / 1_000;
    match elapsed_seconds {
        0..=59 => Age::Now,
        60..=3_599 => Age::Minutes(elapsed_seconds / 60),
        3_600..=86_399 => Age::Hours(elapsed_seconds / 3_600),
        _ => Age::Days(elapsed_seconds / 86_400),
    }
}

/// What a row says of its Session beside its Title, to a reader who does not
/// see it.
#[derive(Clone, Copy, Debug)]
pub enum RowSays<'a> {
    /// An active row with no Standing: its Title is all.
    Nothing,
    /// An active row's Standing, and what its right slot says of it.
    Standing {
        standing: SessionStanding,
        slot: &'a RightSlot,
    },
    /// A row on the settled shelf.
    Settled,
    /// A Session the Client could not read.
    Unreadable,
}

/// A row's name as a screen reader is told it: its Title, then, after a comma,
/// what it says of its Session in words, as a sighted reader sees it. Where the
/// right slot has fallen back to an age, as a Working or Monitoring Session
/// with no moment it began does, the Standing's word leads the age, so the
/// Standing is never left to the colour alone.
pub fn row_name(title: &str, says: RowSays<'_>) -> String {
    let said = match says {
        RowSays::Nothing => return title.to_owned(),
        RowSays::Standing {
            standing,
            slot: RightSlot::Age(age),
        } => format!("{}, {age}", standing_word(standing)),
        RowSays::Standing { slot, .. } => slot.to_string(),
        RowSays::Settled => SETTLED.to_owned(),
        RowSays::Unreadable => UNREADABLE.to_owned(),
    };
    // Mid-sentence, the word that leads what is said is not capitalised.
    let mut chars = said.chars();
    let lowered = chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    });
    format!("{title}, {lowered}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::Waiting;

    const MINUTE: u64 = 60_000;

    #[test]
    fn each_standing_is_presented_in_its_feedback_with_its_word() {
        let waiting = |approvals, questionnaires| {
            SessionStanding::NeedsIntervention(Waiting {
                approvals,
                questionnaires,
            })
        };
        for (standing, feedback, word) in [
            (waiting(2, 0), StatusRole::Warning, "Needs approval"),
            (waiting(0, 1), StatusRole::Warning, "Needs an answer"),
            (waiting(1, 3), StatusRole::Warning, "Needs you"),
            (waiting(0, 0), StatusRole::Warning, "Needs you"),
            (SessionStanding::Working, StatusRole::Info, "Working"),
            (SessionStanding::Failed, StatusRole::Error, "Failed"),
            (SessionStanding::Monitoring, StatusRole::Info, "Monitoring"),
            (SessionStanding::Done, StatusRole::Success, "Done"),
        ] {
            assert_eq!(standing_presentation(standing).feedback, feedback);
            assert_eq!(standing_presentation(standing).word, word);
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
        let slot = |standing| active_slot(standing, since, updated, now).to_string();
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
            RightSlot::Age(Age::Minutes(5))
        );
        assert_eq!(
            active_slot(Some(SessionStanding::Working), since, updated, now).duration(),
            Some("4m")
        );
    }

    #[test]
    fn durations_and_ages_take_the_coarsest_unit_that_says_something() {
        let at = SessionTimestamp(0);
        assert_eq!(working_duration(at, 42_000), "42s");
        assert_eq!(working_duration(at, 4 * MINUTE + 12_000), "4m");
        assert_eq!(working_duration(at, 125 * MINUTE), "2h 5m");
        assert_eq!(compact_age(at, 30_000).to_string(), "now");
        assert_eq!(compact_age(at, 9 * MINUTE).to_string(), "9m");
        assert_eq!(compact_age(at, 300 * MINUTE).to_string(), "5h");
        assert_eq!(compact_age(at, 3 * 24 * 60 * MINUTE).to_string(), "3d");
        assert_eq!(compact_age(at, 30_000).last_moved(), "Last moved just now");
        assert_eq!(
            compact_age(at, 2 * MINUTE).last_moved(),
            "Last moved 2m ago"
        );
        assert_eq!(show_more(5), "Show 5 more");
    }
}

#[cfg(test)]
mod named {
    use super::*;
    use shaman_protocol::Waiting;

    #[test]
    fn a_rows_name_is_its_title_then_what_it_says_mid_sentence() {
        let standing = |standing, slot| RowSays::Standing { standing, slot };
        let slot = RightSlot::Word("Needs approval");
        let approving = SessionStanding::NeedsIntervention(Waiting {
            approvals: 1,
            questionnaires: 0,
        });
        assert_eq!(
            row_name("Migrate", standing(approving, &slot)),
            "Migrate, needs approval"
        );
        let working = RightSlot::Counted {
            word: "Working",
            duration: "4m".to_owned(),
        };
        assert_eq!(
            row_name("Draw", standing(SessionStanding::Working, &working)),
            "Draw, working 4m"
        );
        // Working with no moment it began says its age, and its word before it.
        let aged = RightSlot::Age(Age::Minutes(2));
        assert_eq!(
            row_name("Draw", standing(SessionStanding::Working, &aged)),
            "Draw, working, 2m"
        );
        assert_eq!(
            row_name("Watch", standing(SessionStanding::Monitoring, &aged)),
            "Watch, monitoring, 2m"
        );
        assert_eq!(row_name("Old", RowSays::Settled), "Old, settled");
        assert_eq!(
            row_name("Thread", RowSays::Unreadable),
            "Thread, unreadable"
        );
        assert_eq!(row_name("Port", RowSays::Nothing), "Port");
        assert_eq!(bound_for(Path::new("work")), "→ work");
        assert_eq!(UNREADABLE_MARKER, "[unreadable]");
    }
}
