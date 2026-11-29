//! The words a Transcript says of what its units hold, where those words name
//! no cell, no style and no glyph: how a settled Turn's marker reads, what a
//! Reasoning block is called in each state, how a work Group counts its
//! members and says how they settled, and how a duration is put, on screen and
//! to a screen reader. Each Client draws them in its own way; they are said one
//! way in both.

use shaman_protocol::{Activity, ActivityStatus};

use super::{SettledTurn, TurnMarker, WorkKind, WorkTally, reasoning_heading};

/// What a Reasoning block is called in each of its states. Shaman's own word
/// for the concept is Reasoning, but the Transcript speaks the reader's: an
/// Agent is thinking, and what it leaves behind is a thought. A block cut short
/// reads as interrupted, and one of a state this build does not know reads as
/// settled.
pub const fn reasoning_label(status: ActivityStatus) -> &'static str {
    match status {
        ActivityStatus::Active => "Thinking",
        ActivityStatus::Completed | ActivityStatus::Unknown => "Thought",
        ActivityStatus::Failed | ActivityStatus::Interrupted => "Thinking interrupted",
    }
}

/// What a Reasoning header states before any count or duration: `label`, the
/// word for the state the block is in, and the heading the Provider led it with
/// where it led with one. A lone block's header and a Group's row both open
/// with this, so the two cannot drift apart in wording.
pub fn reasoning_header(label: &str, title: Option<&str>) -> String {
    let mut header = label.to_owned();
    if let Some(title) = reasoning_heading(title) {
        header.push_str(": ");
        header.push_str(title);
    }
    header
}

/// How a work Group's header counts `count` members of `kind`. A File Change
/// reads as an edit: the count is of Activities, so one covering several files
/// is still one edit.
pub fn work_counted(kind: WorkKind, count: usize) -> String {
    let noun = match (kind, count) {
        (WorkKind::ToolCall, 1) => "tool",
        (WorkKind::ToolCall, _) => "tools",
        (WorkKind::Command, 1) => "command",
        (WorkKind::Command, _) => "commands",
        (WorkKind::FileChange, 1) => "edit",
        (WorkKind::FileChange, _) => "edits",
    };
    format!("{count} {noun}")
}

/// A work Group's counts, kind by kind in the order a header names them, each
/// kind its members hold.
pub fn work_counts(members: &[&Activity]) -> Vec<String> {
    WorkTally::of(members.iter().copied()).counts()
}

impl WorkTally {
    /// Its counts, kind by kind in the order a marker names them, leaving out
    /// a kind it holds none of: `1 tool`, `3 commands`, `2 edits`.
    pub fn counts(self) -> Vec<String> {
        WorkKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let count = self.count(kind);
                (count > 0).then(|| work_counted(kind, count))
            })
            .collect()
    }
}

/// The member of a work Group still running, the latest of them where more
/// than one is: what a Group's marker names while its run goes on.
pub fn running_member<'a>(members: &[&'a Activity]) -> Option<&'a Activity> {
    members
        .iter()
        .rev()
        .copied()
        .find(|member| member.status() == Some(ActivityStatus::Active))
}

/// How a member of a Group settled short of success, told apart as ADR 0039
/// tells them apart: it went wrong, or a stop cut it off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CutShort {
    Failed,
    Stopped,
}

/// How many members of a Group settled short of success, each way. A Group's
/// Marker and the counts its marker ends on both read this, so every sort of
/// Group reports its members' outcomes alike.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SettledTally {
    pub failed: usize,
    pub stopped: usize,
}

impl SettledTally {
    pub fn of(members: &[&Activity]) -> Self {
        let count = |status| {
            members
                .iter()
                .filter(|member| member.status() == Some(status))
                .count()
        };
        Self {
            failed: count(ActivityStatus::Failed),
            stopped: count(ActivityStatus::Interrupted),
        }
    }

    /// The worst way any member settled short: a failure over a stop, and
    /// `None` where every member that settled succeeded.
    pub fn worst(self) -> Option<CutShort> {
        if self.failed > 0 {
            Some(CutShort::Failed)
        } else if self.stopped > 0 {
            Some(CutShort::Stopped)
        } else {
            None
        }
    }

    /// The counts a settled Group's marker ends on, each with the way it
    /// counts, leaving out any that are zero: `1 failed`, `2 stopped`.
    pub fn counts(self) -> Vec<(CutShort, String)> {
        [
            (CutShort::Failed, self.failed, "failed"),
            (CutShort::Stopped, self.stopped, "stopped"),
        ]
        .into_iter()
        .filter(|(_, members, _)| *members > 0)
        .map(|(way, members, word)| (way, format!("{members} {word}")))
        .collect()
    }
}

/// A duration at the coarsest precision that still says something: a span of
/// seconds is not reported to the millisecond, and one of minutes is not
/// reported as hundreds of seconds. Every duration a Transcript states passes
/// through here, a Reasoning header and a Turn Fold marker alike, so the same
/// span never reads two ways.
pub fn humanized_duration(duration_ms: u64) -> String {
    if duration_ms < 1_000 {
        return format!("{duration_ms}ms");
    }
    let seconds = duration_ms / 1_000;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    match seconds % 60 {
        0 => format!("{minutes}m"),
        remainder => format!("{minutes}m {remainder}s"),
    }
}

/// A duration as a screen reader says it, at the precision
/// [`humanized_duration`] shows it to the eye, each unit in its word:
/// `48 seconds`, `1 minute 12 seconds`.
pub fn spoken_duration(duration_ms: u64) -> String {
    let said = |count: u64, unit: &str| {
        if count == 1 {
            format!("1 {unit}")
        } else {
            format!("{count} {unit}s")
        }
    };
    if duration_ms < 1_000 {
        return said(duration_ms, "millisecond");
    }
    let seconds = duration_ms / 1_000;
    if seconds < 60 {
        return said(seconds, "second");
    }
    let minutes = said(seconds / 60, "minute");
    match seconds % 60 {
        0 => minutes,
        remainder => format!("{minutes} {}", said(remainder, "second")),
    }
}

/// How the marker words a Turn's outcome: the word it states the outcome in,
/// and the preposition that word takes when a duration follows it. The two are
/// one phrase: a Turn that ran to completion worked *for* the span it took,
/// while one cut short stopped or failed *after* it, the span being the run-up
/// to an ending rather than the shape of the work. The wording is status-true
/// and permanent, as a Transcript says Thought for settled Reasoning, so a
/// reader scrolling back reads how each Turn ended however long ago it did.
const fn settled_phrasing(outcome: SettledTurn) -> (&'static str, &'static str) {
    match outcome {
        SettledTurn::Completed => ("Worked", "for"),
        SettledTurn::Interrupted => ("Stopped", "after"),
        SettledTurn::Failed => ("Failed", "after"),
    }
}

impl TurnMarker {
    /// What the marker reads, which is the outcome word alone where the Turn
    /// carries no duration: a Turn stored before Shaman recorded Turn timing
    /// still says how it ended, only not how long it took.
    pub fn label(self) -> String {
        self.phrased(humanized_duration)
    }

    /// What the marker reads where it counts the Turn's work too, as the
    /// desktop app's does: its label, then each kind of work it stands for,
    /// `Worked for 48s · 1 tool · 1 command · 1 edit`.
    pub fn counted(self) -> String {
        let mut said = vec![self.label()];
        said.extend(self.work.counts());
        said.join(" · ")
    }

    /// What the counted marker says to a screen reader: the same words, each
    /// duration's unit said in full and each part after a comma, `Worked for
    /// 48 seconds, 1 tool, 1 command, 1 edit`.
    pub fn spoken(self) -> String {
        let mut said = vec![self.phrased(spoken_duration)];
        said.extend(self.work.counts());
        said.join(", ")
    }

    /// The outcome word, then the duration as `put` puts it where the Turn
    /// carries one.
    fn phrased(self, put: fn(u64) -> String) -> String {
        let (word, preposition) = settled_phrasing(self.outcome);
        self.duration_ms.map_or_else(
            || word.to_owned(),
            |duration_ms| format!("{word} {preposition} {}", put(duration_ms)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_is_said_at_the_precision_it_is_shown_each_unit_in_full() {
        let both = |ms| (humanized_duration(ms), spoken_duration(ms));
        assert_eq!(both(350), ("350ms".into(), "350 milliseconds".into()));
        assert_eq!(both(1_000), ("1s".into(), "1 second".into()));
        assert_eq!(both(48_500), ("48s".into(), "48 seconds".into()));
        assert_eq!(both(60_000), ("1m".into(), "1 minute".into()));
        assert_eq!(
            both(72_000),
            ("1m 12s".into(), "1 minute 12 seconds".into())
        );
        assert_eq!(both(121_000), ("2m 1s".into(), "2 minutes 1 second".into()));
    }

    #[test]
    fn a_groups_members_settled_short_are_counted_each_way_the_worst_first() {
        let none = SettledTally::default();
        assert_eq!((none.worst(), none.counts()), (None, Vec::new()));
        let stopped = SettledTally {
            failed: 0,
            stopped: 2,
        };
        assert_eq!(stopped.worst(), Some(CutShort::Stopped));
        assert_eq!(
            stopped.counts(),
            [(CutShort::Stopped, "2 stopped".to_owned())]
        );
        let both = SettledTally {
            failed: 1,
            stopped: 2,
        };
        assert_eq!(both.worst(), Some(CutShort::Failed));
        assert_eq!(
            both.counts(),
            [
                (CutShort::Failed, "1 failed".to_owned()),
                (CutShort::Stopped, "2 stopped".to_owned())
            ]
        );
    }
}
