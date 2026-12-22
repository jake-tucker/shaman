//! The words a Transcript says of what its units hold, where those words name
//! no cell, no style and no glyph: how a settled Turn's marker reads, what a
//! Reasoning block is called in each state, how a work Group counts its
//! members and says how they settled, and how a duration is put, on screen and
//! to a screen reader. Each Client draws them in its own way; they are said one
//! way in both.

use std::{borrow::Cow, path::Path};

use shaman_protocol::{
    Activity, ActivityStatus, CompactionTrigger, MoveLocation, WatchOutcomeStatus,
};

use super::{LiveProgress, TurnMarker, TurnState, WorkKind, WorkTally, reasoning_heading};
use crate::figures::compact_count;

/// What an Active Reasoning block shows before the Provider sends a title or
/// any prose.
pub const REASONING_PLACEHOLDER: &str = "Thinking…";

/// What a Reasoning block says after its prose where Shaman's cap cut what it
/// stored short of what the Provider sent.
pub const REASONING_TRUNCATED: &str = "[Reasoning truncated]";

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

/// An Activity's kind, as a reader is told it in the glossary's words: a
/// Reasoning block by the word a Transcript shows for the state it is in, and
/// an Activity of a kind this build does not know by the kind it was sent as
/// (ADR-0078).
pub fn activity_kind(activity: &Activity) -> Cow<'_, str> {
    Cow::Borrowed(match activity {
        Activity::Command { .. } => "Command",
        Activity::ToolCall { .. } => "Tool call",
        Activity::FileChange { .. } => "File change",
        Activity::Reasoning { status, .. } => reasoning_label(*status),
        Activity::Approval { .. } => "Approval",
        Activity::Questionnaire { .. } => "Questionnaire",
        Activity::Subagent { .. } => "Subagent",
        Activity::Status { .. } => "Status",
        Activity::Error { .. } => "Error",
        Activity::Compaction { .. } => "Compaction",
        Activity::Route { .. } => "Route",
        Activity::Reroute { .. } => "Reroute",
        Activity::Move { .. } => "Move",
        Activity::WatchOutcome { .. } => "Watch outcome",
        Activity::Unknown { kind, .. } => return Cow::Owned(unknown_kind(kind)),
        Activity::ModelCalls { .. } => "Activity",
    })
}

/// The kind an Activity this build does not know was sent as, in words, cut
/// to a length a row holds; empty where it was sent as none.
fn unknown_kind(kind: &str) -> String {
    shaman_text::shown_text::shown(&kind.replace('_', " "), 40)
}

/// What the row an Activity of a kind this build does not know stands as says,
/// from a Server newer than this Client (ADR-0078): it holds the Activity's
/// place, saying what kind it was sent as, so the Transcript stays whole.
pub fn unknown_activity(kind: &str) -> String {
    let kind = unknown_kind(kind);
    if kind.trim().is_empty() {
        return "Not shown: something from a newer Shaman".to_owned();
    }
    format!("Not shown: {kind}, from a newer Shaman")
}

/// What a Move Activity's row says in both Clients: where the Session worked
/// before it and where it works from then on, with the error where it failed
/// or did not apply.
pub fn move_activity_line(
    status: ActivityStatus,
    from: &MoveLocation,
    to: &MoveLocation,
    error: Option<&str>,
) -> String {
    match status {
        ActivityStatus::Active => format!("Moving from {from} to {to} once the session settles"),
        ActivityStatus::Completed => format!("Moved from {from} to {to}"),
        ActivityStatus::Failed => match error {
            Some(error) => format!("Move from {from} to {to} failed: {error}"),
            None => format!("Move from {from} to {to} failed"),
        },
        ActivityStatus::Interrupted => match error {
            Some(error) => format!("Move from {from} to {to} did not apply: {error}"),
            None => format!("Move from {from} to {to} did not apply"),
        },
        ActivityStatus::Unknown => format!("Move from {from} to {to}"),
    }
}

/// What a Watch Outcome's row says in both Clients: the Provider's own account
/// of how the Watch settled where it gave one, and otherwise what the Watch was
/// doing and how it ended, so the row never stands as a Marker with nothing
/// beside it. Every run of whitespace — line breaks included — is collapsed to
/// one space so a multiline command summary stays on the single line the row
/// stands for.
pub fn watch_outcome_line(
    status: WatchOutcomeStatus,
    description: &str,
    summary: Option<&str>,
) -> String {
    let ended = status.word();
    let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    match (
        summary.map(one_line).filter(|summary| !summary.is_empty()),
        one_line(description),
    ) {
        (Some(summary), _) => summary,
        (None, description) if description.is_empty() => format!("Watch {ended}"),
        (None, description) => format!("\"{description}\" {ended}"),
    }
}

/// What a Compaction Activity's header line says in both Clients.
pub fn compaction_activity_line(
    status: ActivityStatus,
    trigger: CompactionTrigger,
    before_tokens: Option<u64>,
    after_tokens: Option<u64>,
    error: Option<&str>,
) -> String {
    match status {
        ActivityStatus::Active => "Compacting context".to_owned(),
        ActivityStatus::Completed => {
            let mut text = "Compacted context".to_owned();
            if before_tokens.is_some() || after_tokens.is_some() {
                let change = [
                    before_tokens.map(compact_count),
                    Some("→".to_owned()),
                    after_tokens.map(compact_count),
                ];
                text.push_str(" · ");
                text.push_str(&change.into_iter().flatten().collect::<Vec<_>>().join(" "));
            }
            match trigger {
                CompactionTrigger::Automatic => text.push_str(" (automatic)"),
                CompactionTrigger::Scheduled => text.push_str(" (scheduled)"),
                CompactionTrigger::Manual | CompactionTrigger::Unknown => {}
            }
            text
        }
        ActivityStatus::Failed => match error.map(str::trim).filter(|error| !error.is_empty()) {
            Some(error) => format!("Compaction failed: {error}"),
            None => "Compaction failed".to_owned(),
        },
        ActivityStatus::Interrupted => "Compaction stopped".to_owned(),
        ActivityStatus::Unknown => "Compaction".to_owned(),
    }
}

/// What a work Group's marker says of its running member, as its own row
/// leads with it: a command, or a Tool Call's Tool and input, by its first
/// line; a File Change by the first path it reports, from `workspace`. Empty
/// for any other Activity. Each Client makes what it draws safe to draw
/// itself, and takes the line as [`MemberSummary::line`] does.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum MemberSummary {
    /// A command or a Tool Call's invocation, whole: its first line is what is said.
    Invocation(String),
    /// The first path a File Change reports, as a Transcript names it: any
    /// line break in it is said as a space.
    Path(String),
}

impl MemberSummary {
    pub fn of(member: &Activity, workspace: &Path) -> Self {
        match member {
            Activity::FileChange { changes, .. } => Self::Path(changes.first().map_or_else(
                String::new,
                |change| match change {
                    shaman_protocol::FileChange::Add { path }
                    | shaman_protocol::FileChange::Delete { path }
                    | shaman_protocol::FileChange::Update { path, .. } => {
                        transcript_path(path, workspace)
                    }
                    shaman_protocol::FileChange::Unknown => String::new(),
                },
            )),
            Activity::Command { command, .. } => Self::Invocation(command.clone()),
            Activity::ToolCall {
                name,
                server,
                input,
                output,
                progress,
                ..
            } if member.is_visual_preview() => {
                let _ = (name, server);
                Self::Invocation(shaman_protocol::format_preview_visual_label(
                    input,
                    output,
                    progress.as_deref(),
                ))
            }
            Activity::ToolCall {
                name,
                server,
                input,
                output,
                ..
            } if member.is_visual_publication() => {
                let _ = (name, server);
                Self::Invocation(shaman_protocol::format_publish_visual_label(input, output))
            }
            Activity::ToolCall {
                name,
                server,
                input,
                output,
                ..
            } if member.is_visual_export() => {
                let _ = (name, server);
                Self::Invocation(shaman_protocol::format_export_visual_label(input, output))
            }
            Activity::ToolCall {
                name,
                server,
                input,
                ..
            } => Self::Invocation(tool_call_label(server.as_deref(), name, input)),
            _ => Self::Invocation(String::new()),
        }
    }

    /// The text this stands for, whole, before it is put on one line.
    pub fn text(&self) -> &str {
        match self {
            Self::Invocation(text) | Self::Path(text) => text,
        }
    }

    /// Puts `text`, this summary's text as the Client made it safe to draw,
    /// on the one line the marker says it on.
    pub fn line_of(&self, text: &str) -> String {
        match self {
            Self::Invocation(_) => text.lines().next().unwrap_or_default().to_owned(),
            Self::Path(_) => text.replace('\n', " "),
        }
    }

    /// The line the marker says, from the text as it stands.
    pub fn line(&self) -> String {
        self.line_of(self.text())
    }
}

/// How a Tool Call is named where its row leads with it: the Tool, under the
/// MCP server hosting it where it has one, then its input where it has any.
pub fn tool_call_label(server: Option<&str>, name: &str, input: &str) -> String {
    let tool = server.map_or_else(|| name.to_owned(), |server| format!("{server}/{name}"));
    if input.is_empty() {
        tool
    } else {
        format!("{tool} {input}")
    }
}

/// A path as a Transcript names it: within `workspace`, from there; anywhere
/// else, whole.
pub fn transcript_path(path: &Path, workspace: &Path) -> String {
    shaman_text::paths::within(&path.to_string_lossy(), &workspace.to_string_lossy()).into_owned()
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
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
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

impl LiveProgress {
    pub(super) fn of(work: &[&Activity], workspace: &Path) -> Self {
        // Prefer running work over a newer call that has already finished.
        // Keep the last result between calls in the past tense.
        let action = running_member(work)
            .or_else(|| {
                work.iter().rev().copied().find(|item| {
                    WorkKind::of(item).is_some()
                        || matches!(
                            item,
                            Activity::Subagent { .. }
                                | Activity::WatchOutcome { .. }
                                | Activity::Compaction { .. }
                        )
                })
            })
            .or_else(|| work.last().copied())
            .and_then(|member| live_action(member, workspace))
            .map(|action| shaman_text::shown_text::shown(&action, 240).into());
        Self {
            action,
            running: work
                .iter()
                .filter(|item| item.status() == Some(ActivityStatus::Active))
                .count(),
            settled: SettledTally::of(work),
        }
    }
}

fn live_action(member: &Activity, workspace: &Path) -> Option<String> {
    let status = member.status()?;
    let (present, past, detail) = match member {
        Activity::Reasoning { .. } => return Some(reasoning_label(status).to_owned()),
        Activity::WatchOutcome {
            status,
            description,
            summary,
            ..
        } => return Some(watch_outcome_line(*status, description, summary.as_deref())),
        Activity::Compaction {
            status,
            trigger,
            before_tokens,
            after_tokens,
            error,
            ..
        } => {
            return Some(compaction_activity_line(
                *status,
                *trigger,
                *before_tokens,
                *after_tokens,
                error.as_deref(),
            ));
        }
        Activity::Approval {
            outcome, decision, ..
        } => {
            let decided = crate::approval::outcome_text(*outcome, *decision, None);
            return Some(format!("Approval: {decided}"));
        }
        Activity::Questionnaire {
            outcome, author, ..
        } => {
            // One answered on the reader's behalf says who by.
            let answered = author.as_ref().map_or_else(
                || crate::questionnaire::outcome_text(*outcome).to_owned(),
                |author| crate::questionnaire::author_text(*outcome, author),
            );
            return Some(format!("Questionnaire: {answered}"));
        }
        Activity::Command {
            read: Some(read), ..
        }
        | Activity::ToolCall {
            read: Some(read), ..
        } => ("Reading", "Read", transcript_path(&read.path, workspace)),
        Activity::Command { .. } => (
            "Running",
            "Ran",
            MemberSummary::of(member, workspace).line(),
        ),
        Activity::FileChange { .. } => (
            "Editing",
            "Edited",
            MemberSummary::of(member, workspace).line(),
        ),
        Activity::ToolCall { name, .. } => ("Calling", "Called", name.clone()),
        Activity::Subagent {
            name, description, ..
        } => {
            let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
            let detail = if description.is_empty() {
                format!("subagent {name}")
            } else {
                format!("subagent {name}: {description}")
            };
            ("Running", "Ran", detail)
        }
        _ => return None,
    };
    let verb = match status {
        ActivityStatus::Active => present,
        ActivityStatus::Completed => past,
        ActivityStatus::Failed => "Failed",
        ActivityStatus::Interrupted => "Stopped",
        ActivityStatus::Unknown => "Activity",
    };
    Some(format!("{verb} {detail}"))
}

impl TurnMarker {
    /// The count to keep when a live marker has too little room for all its counts.
    pub fn failure_count(&self) -> Option<String> {
        let TurnState::Working(progress) = &self.state else {
            return None;
        };
        progress
            .settled
            .counts()
            .into_iter()
            .find_map(|(way, count)| (way == CutShort::Failed).then_some(count))
    }

    /// What the marker reads, which is the outcome word alone where the Turn
    /// carries no duration: a Turn stored before Shaman recorded Turn timing
    /// still says how it ended, only not how long it took.
    pub fn label(&self) -> String {
        self.phrased(humanized_duration)
    }

    /// What the marker reads where it counts the Turn's work too, as the
    /// desktop app's marker does: its label, then each kind of work it stands for,
    /// `Worked for 48s · 1 tool · 1 command · 1 edit`.
    pub fn counted(&self) -> String {
        let mut said = vec![self.label()];
        said.extend(self.counts());
        said.join(" · ")
    }

    /// Counts are separate from the action so they can be styled or spoken
    /// independently and stay legible when a long command is shortened.
    pub fn counts(&self) -> Vec<String> {
        let mut counts = Vec::new();
        if let TurnState::Working(progress) = &self.state {
            if progress.running > 1 {
                counts.push(format!("{} running", progress.running));
            }
            counts.extend(
                progress
                    .settled
                    .counts()
                    .into_iter()
                    .map(|(_, count)| count),
            );
        }
        counts.extend(self.work.counts());
        counts
    }

    /// What the counted marker says to a screen reader: the same words, each
    /// duration's unit said in full and each part after a comma, `Worked for
    /// 48 seconds, 1 tool, 1 command, 1 edit`.
    pub fn spoken(&self) -> String {
        let mut said = vec![self.phrased(spoken_duration)];
        said.extend(self.counts());
        said.join(", ")
    }

    /// The outcome word, then the duration as `put` puts it where the Turn
    /// carries one.
    fn phrased(&self, put: fn(u64) -> String) -> String {
        let (word, preposition) = match &self.state {
            TurnState::Working(progress) => {
                return progress
                    .action
                    .as_deref()
                    .unwrap_or("Earlier updates")
                    .to_owned();
            }
            TurnState::Completed => ("Worked", "for"),
            TurnState::Interrupted => ("Stopped", "after"),
            TurnState::Failed => ("Failed", "after"),
        };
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

    fn block(status: ActivityStatus, title: Option<&str>, duration_ms: Option<u64>) -> Activity {
        Activity::Reasoning {
            id: shaman_protocol::ActivityId::new(),
            turn_id: shaman_protocol::TurnId::new(),
            status,
            title: title.map(str::to_owned),
            content: "Weighing it up.".to_owned(),
            content_truncated: false,
            duration_ms,
        }
    }

    #[test]
    fn an_activity_of_a_kind_this_build_does_not_know_is_named_by_the_kind_it_was_sent_as() {
        let unknown = Activity::Unknown {
            id: shaman_protocol::ActivityId::new(),
            turn_id: None,
            kind: "screen_recording".to_owned(),
        };
        assert_eq!(activity_kind(&unknown), "screen recording");
        assert_eq!(
            unknown_activity("screen_recording"),
            "Not shown: screen recording, from a newer Shaman"
        );
        assert_eq!(
            unknown_activity(" "),
            "Not shown: something from a newer Shaman"
        );
    }

    #[test]
    fn a_running_members_summary_is_its_first_line_or_its_first_path() {
        let workspace = std::path::Path::new("/work");
        let command = Activity::Command {
            read: None,
            id: shaman_protocol::ActivityId::new(),
            turn_id: shaman_protocol::TurnId::new(),
            status: ActivityStatus::Active,
            command: "cargo test\n  --workspace".to_owned(),
            cwd: None,
            output: String::new(),
            output_truncated: false,
            exit_status: None,
        };
        assert_eq!(MemberSummary::of(&command, workspace).line(), "cargo test");
        let tool = Activity::ToolCall {
            read: None,
            id: shaman_protocol::ActivityId::new(),
            turn_id: shaman_protocol::TurnId::new(),
            status: ActivityStatus::Active,
            name: "list_providers".to_owned(),
            server: Some("shaman".to_owned()),
            input: String::new(),
            input_truncated: false,
            output: String::new(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            progress: None,
        };
        assert_eq!(
            MemberSummary::of(&tool, workspace).line(),
            "shaman/list_providers"
        );
    }

    #[test]
    fn an_activitys_kind_is_said_in_the_glossarys_words() {
        let thinking = block(ActivityStatus::Active, None, None);
        assert_eq!(activity_kind(&thinking), "Thinking");
        let thought = block(ActivityStatus::Completed, None, None);
        assert_eq!(activity_kind(&thought), "Thought");
        assert_eq!(
            tool_call_label(Some("shaman"), "list_providers", ""),
            "shaman/list_providers"
        );
        assert_eq!(
            tool_call_label(None, "read_file", "src/lib.rs"),
            "read_file src/lib.rs"
        );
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

    #[test]
    fn move_and_compaction_activity_lines_spell_every_status() {
        let from = MoveLocation {
            execution_directory: shaman_protocol::ExecutionDirectory {
                path: std::path::PathBuf::from("work/main"),
            },
            branch: Some("main".to_owned()),
        };
        let to = MoveLocation {
            execution_directory: shaman_protocol::ExecutionDirectory {
                path: std::path::PathBuf::from("work/feature"),
            },
            branch: Some("feature".to_owned()),
        };
        assert_eq!(
            move_activity_line(ActivityStatus::Active, &from, &to, None),
            "Moving from work/main (main) to work/feature (feature) once the session settles"
        );
        assert_eq!(
            move_activity_line(ActivityStatus::Completed, &from, &to, None),
            "Moved from work/main (main) to work/feature (feature)"
        );
        assert_eq!(
            move_activity_line(ActivityStatus::Failed, &from, &to, Some("path missing")),
            "Move from work/main (main) to work/feature (feature) failed: path missing"
        );
        assert_eq!(
            move_activity_line(ActivityStatus::Interrupted, &from, &to, Some("cancelled")),
            "Move from work/main (main) to work/feature (feature) did not apply: cancelled"
        );

        assert_eq!(
            compaction_activity_line(
                ActivityStatus::Active,
                CompactionTrigger::Manual,
                None,
                None,
                None
            ),
            "Compacting context"
        );
        assert_eq!(
            compaction_activity_line(
                ActivityStatus::Completed,
                CompactionTrigger::Manual,
                Some(120_000),
                Some(24_000),
                None
            ),
            "Compacted context · 120K → 24K"
        );
        assert_eq!(
            compaction_activity_line(
                ActivityStatus::Completed,
                CompactionTrigger::Automatic,
                None,
                None,
                None
            ),
            "Compacted context (automatic)"
        );
        assert_eq!(
            compaction_activity_line(
                ActivityStatus::Failed,
                CompactionTrigger::Manual,
                None,
                None,
                Some("timeout")
            ),
            "Compaction failed: timeout"
        );
        assert_eq!(
            compaction_activity_line(
                ActivityStatus::Interrupted,
                CompactionTrigger::Manual,
                None,
                None,
                None
            ),
            "Compaction stopped"
        );
    }

    #[test]
    fn watch_outcome_line_collapses_multiline_summary_and_description_onto_one_line() {
        assert_eq!(
            watch_outcome_line(
                WatchOutcomeStatus::Completed,
                "python3",
                Some(
                    "Background command \"python3 - <<'EOF'\np='a.rs'\nEOF\" completed (exit code 0)"
                ),
            ),
            "Background command \"python3 - <<'EOF' p='a.rs' EOF\" completed (exit code 0)"
        );
        assert_eq!(
            watch_outcome_line(
                WatchOutcomeStatus::Failed,
                "python3 - <<'EOF'\n  print(1)\nEOF",
                None,
            ),
            "\"python3 - <<'EOF' print(1) EOF\" failed"
        );
    }
}
