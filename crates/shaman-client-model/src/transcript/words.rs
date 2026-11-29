//! The words a Transcript says of what its units hold, where those words name
//! no cell, no style and no glyph: how a settled Turn's marker reads, what a
//! Reasoning block is called in each state, how a work Group counts its
//! members, and how a duration is put. Each Client draws them in its own way;
//! they are said one way in both.

use shaman_protocol::{Activity, ActivityStatus};

use super::{SettledTurn, TurnMarker, WorkKind, reasoning_heading};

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
    WorkKind::ALL
        .into_iter()
        .filter_map(|kind| {
            let count = members
                .iter()
                .filter(|member| WorkKind::of(member) == Some(kind))
                .count();
            (count > 0).then(|| work_counted(kind, count))
        })
        .collect()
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
        let (word, preposition) = settled_phrasing(self.outcome);
        self.duration_ms.map_or_else(
            || word.to_owned(),
            |duration_ms| format!("{word} {preposition} {}", humanized_duration(duration_ms)),
        )
    }
}
