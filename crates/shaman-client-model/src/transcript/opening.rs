//! What an Activity opens onto in place, at the step its Fold stands at: what
//! a command printed or a Tool Call returned, the last of it or all of it; a
//! file a Tool Call read, whole, for a Client to highlight by its path; the
//! paths a File Change touched. It is how a Client that counts output by its
//! lines reads it: the desktop app. The TUI counts what it shows by the rows
//! it wraps to in its own terminal half, and opens onto the same things.
//!
//! A member of a work Group, of a Turn Fold's work or a lone Activity opens
//! here alike. What its line says and how a press moves its step are
//! elsewhere ([`super::MemberSummary`], [`crate::view::SessionView`]).

use std::path::Path;

use shaman_protocol::{Activity, ActivityStatus, FileChange};

use super::{FoldStep, OutputLine, output_lines, transcript_path};

/// How many of a settled command's or Tool Call's last lines its Peek shows.
pub const PEEK_LINES: usize = 6;

/// How many of a running command's or Tool Call's last lines stand on show
/// once it has grown into view, as `transcript.commandAutoExpand` grows it.
pub const LIVE_TAIL_LINES: usize = 3;

/// What an Activity opens onto at the step its Fold stands at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Opening<'a> {
    /// Nothing: it stands as its line alone, as every Activity of a kind that
    /// opens onto nothing does.
    Shut,
    /// What a command printed or a Tool Call returned.
    Output(Output<'a>),
    /// A file a Tool Call read, whole.
    FileRead(FileRead<'a>),
    /// The paths a File Change touched, in the order it reported them.
    Paths(Vec<ChangedPath>),
}

impl<'a> Opening<'a> {
    /// What `activity` opens onto at `step`, naming a path from `workspace`.
    ///
    /// A command and a Tool Call open in stages, as their Fold does: their
    /// last [`PEEK_LINES`] at the Peek, all of it expanded. One still running
    /// shows its last [`LIVE_TAIL_LINES`] at the Peek it grows into and all
    /// of it once the reader opens it. A file read and a File Change open
    /// once, expanded, onto everything they hold.
    pub fn of(activity: &'a Activity, step: FoldStep, workspace: &Path) -> Self {
        if step == FoldStep::Folded {
            return Self::Shut;
        }
        if let Some(read) = FileRead::of(activity) {
            return if step == FoldStep::Expanded {
                Self::FileRead(read)
            } else {
                Self::Shut
            };
        }
        match activity {
            Activity::Command {
                status,
                output,
                output_truncated,
                ..
            }
            | Activity::ToolCall {
                status,
                output,
                output_truncated,
                ..
            } => {
                let tail = match (step, status) {
                    (FoldStep::Expanded, _) => None,
                    (_, ActivityStatus::Active) => Some(LIVE_TAIL_LINES),
                    _ => Some(PEEK_LINES),
                };
                Self::Output(Output {
                    output,
                    tail,
                    truncated: *output_truncated,
                })
            }
            Activity::FileChange { changes, .. } if step == FoldStep::Expanded => Self::Paths(
                changes
                    .iter()
                    .filter_map(|change| ChangedPath::of(change, workspace))
                    .collect(),
            ),
            _ => Self::Shut,
        }
    }

    /// Whether `activity` opens onto anything at all at some step.
    pub fn opens(activity: &Activity) -> bool {
        matches!(
            activity,
            Activity::Command { .. } | Activity::ToolCall { .. } | Activity::FileChange { .. }
        )
    }
}

/// What a command printed or a Tool Call returned, as an opened Activity
/// shows it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Output<'a> {
    pub output: &'a str,
    /// How many of its last lines stand on show, or none where all of it does.
    pub tail: Option<usize>,
    /// Whether Shaman's cap cut what is stored short of what was sent.
    pub truncated: bool,
}

/// The lines an [`Output`] shows, and how many lines before them it holds
/// back.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShownOutput {
    pub hidden: usize,
    pub lines: Vec<OutputLine>,
}

impl Output<'_> {
    /// The lines it shows, read whole first, so a colour the output set
    /// above its tail still holds in the lines the tail keeps.
    pub fn shown(&self) -> ShownOutput {
        let mut lines = output_lines(self.output);
        let hidden = self.tail.map_or(0, |tail| lines.len().saturating_sub(tail));
        lines.drain(..hidden);
        ShownOutput { hidden, lines }
    }

    /// How many lines all of it holds.
    pub fn line_count(&self) -> usize {
        output_lines(self.output).len()
    }
}

/// What a Peek of output says of the lines before the ones it shows.
pub fn earlier_lines(hidden: usize) -> String {
    match hidden {
        1 => "1 earlier line".to_owned(),
        hidden => format!("{hidden} earlier lines"),
    }
}

/// What opens a Peek of output the rest of the way, counting what it holds.
pub fn show_all_lines(count: usize) -> String {
    format!("Show all {count} lines")
}

/// What an opened command or Tool Call says after its output where Shaman's
/// cap cut what it stored short of what was sent.
pub const OUTPUT_TRUNCATED: &str = "[output truncated]";

/// A file a Tool Call read, as it read it: by a Tool known to read a file
/// whole or in part, having finished, the file named in its input and what it
/// returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileRead<'a> {
    /// The file as the Tool was given it, whose name a Client highlights its
    /// content by.
    pub path: &'a str,
    pub content: &'a str,
    /// Whether Shaman's cap cut what is stored short of what was read.
    pub truncated: bool,
}

/// The Tools each Provider reads a file with, by name, and the argument that
/// names the file: Claude's, Copilot's, and the one MCP's filesystem server
/// and Shaman's fixtures name.
const READING_TOOLS: [(&str, &str); 4] = [
    ("Read", "file_path"),
    ("view", "path"),
    ("read_file", "path"),
    ("read_text_file", "path"),
];

impl<'a> FileRead<'a> {
    /// The file `activity` read, where it is a Tool Call that read one and
    /// finished.
    pub fn of(activity: &'a Activity) -> Option<Self> {
        let Activity::ToolCall {
            status: ActivityStatus::Completed,
            name,
            input,
            output,
            output_truncated,
            ..
        } = activity
        else {
            return None;
        };
        let (_, argument) = READING_TOOLS.iter().find(|(tool, _)| tool == name)?;
        let path = argument_value(input, argument)?;
        (!output.is_empty()).then_some(Self {
            path,
            content: output,
            truncated: *output_truncated,
        })
    }
}

/// The value a Tool Call's input, as Shaman renders its arguments on one line
/// (`key=value`, keys in order, a pair to a space), gives `key`: from after
/// `key=` up to the next pair or the end. The rendering is display text, so
/// this reads it only for a hint, a file's name to highlight its content by,
/// and a value that runs into another pair's spelling is read short.
fn argument_value<'a>(input: &'a str, key: &str) -> Option<&'a str> {
    let starts = |at: usize| at == 0 || input[..at].ends_with(' ');
    let pair = format!("{key}=");
    let start = input
        .match_indices(&pair)
        .find(|(at, _)| starts(*at))
        .map(|(at, _)| at + pair.len())?;
    let rest = &input[start..];
    let end = rest
        .match_indices(' ')
        .map(|(at, _)| at)
        .find(|&at| {
            let next = &rest[at + 1..];
            next.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
            })
        })
        .unwrap_or(rest.len());
    let value = &rest[..end];
    (!value.is_empty()).then_some(value)
}

/// How a File Change touched one path.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PathChange {
    Added,
    Deleted,
    Edited,
    /// Edited, or not, and moved to another path.
    Moved,
}

impl PathChange {
    /// The word a reader is told the change in.
    pub const fn word(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Edited => "edited",
            Self::Moved => "moved",
        }
    }
}

/// One path a File Change touched, as a Transcript names it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangedPath {
    pub change: PathChange,
    pub path: String,
    /// Where a moved path went.
    pub moved_to: Option<String>,
}

impl ChangedPath {
    fn of(change: &FileChange, workspace: &Path) -> Option<Self> {
        let named = |path: &Path| transcript_path(path, workspace).replace('\n', " ");
        Some(match change {
            FileChange::Add { path } => Self {
                change: PathChange::Added,
                path: named(path),
                moved_to: None,
            },
            FileChange::Delete { path } => Self {
                change: PathChange::Deleted,
                path: named(path),
                moved_to: None,
            },
            FileChange::Update { path, moved_to } => Self {
                change: if moved_to.is_some() {
                    PathChange::Moved
                } else {
                    PathChange::Edited
                },
                path: named(path),
                moved_to: moved_to.as_deref().map(named),
            },
            FileChange::Unknown => return None,
        })
    }

    /// The path, and where it moved to where it did, on one line.
    pub fn line(&self) -> String {
        match &self.moved_to {
            Some(to) => format!("{} → {to}", self.path),
            None => self.path.clone(),
        }
    }

    /// The path and how it changed, in words.
    pub fn spoken(&self) -> String {
        match &self.moved_to {
            Some(to) => format!("{} moved to {to}", self.path),
            None => format!("{} {}", self.path, self.change.word()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use shaman_protocol::{ActivityId, TurnId};

    use super::*;

    fn command(status: ActivityStatus, lines: usize) -> Activity {
        Activity::Command {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status,
            command: "cargo test".to_owned(),
            cwd: None,
            output: (1..=lines).map(|n| format!("line {n}\n")).collect(),
            output_truncated: false,
            exit_status: None,
        }
    }

    fn tool_call(name: &str, input: &str, output: &str) -> Activity {
        Activity::ToolCall {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            name: name.to_owned(),
            server: None,
            input: input.to_owned(),
            input_truncated: false,
            output: output.to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
        }
    }

    fn workspace() -> PathBuf {
        std::env::temp_dir().join("workspace")
    }

    fn shown(opening: &Opening<'_>) -> (usize, Vec<String>) {
        let Opening::Output(output) = opening else {
            panic!("output, not {opening:?}");
        };
        let shown = output.shown();
        (
            shown.hidden,
            shown.lines.iter().map(OutputLine::text).collect(),
        )
    }

    #[test]
    fn a_command_opens_onto_its_last_six_lines_then_all_of_it() {
        let ran = command(ActivityStatus::Completed, 10);
        assert_eq!(
            Opening::of(&ran, FoldStep::Folded, &workspace()),
            Opening::Shut
        );
        let peek = Opening::of(&ran, FoldStep::Peek, &workspace());
        assert_eq!(
            shown(&peek),
            (4, (5..=10).map(|n| format!("line {n}")).collect())
        );
        let all = Opening::of(&ran, FoldStep::Expanded, &workspace());
        assert_eq!(shown(&all).0, 0);
        assert_eq!(shown(&all).1.len(), 10);
        assert_eq!(earlier_lines(4), "4 earlier lines");
        assert_eq!(show_all_lines(10), "Show all 10 lines");
    }

    #[test]
    fn a_running_command_grows_into_its_last_three_lines() {
        let running = command(ActivityStatus::Active, 5);
        assert_eq!(
            shown(&Opening::of(&running, FoldStep::Peek, &workspace())),
            (2, vec!["line 3".into(), "line 4".into(), "line 5".into()])
        );
        assert_eq!(
            shown(&Opening::of(&running, FoldStep::Expanded, &workspace()))
                .1
                .len(),
            5
        );
    }

    #[test]
    fn a_colour_set_above_the_tail_holds_in_it() {
        let mut ran = command(ActivityStatus::Completed, 0);
        if let Activity::Command { output, .. } = &mut ran {
            *output = format!("\x1b[32m{}", "ok\n".repeat(8));
        }
        let Opening::Output(output) = Opening::of(&ran, FoldStep::Peek, &workspace()) else {
            panic!("output");
        };
        let shown = output.shown();
        assert_eq!(shown.lines.len(), PEEK_LINES);
        assert!(shown.lines.iter().all(|line| {
            line.runs[0].style.foreground == Some(super::super::RunColour::Ansi(2))
        }));
    }

    #[test]
    fn a_file_read_opens_once_onto_the_file_it_read() {
        let read = tool_call("Read", "file_path=src/lib.rs limit=20", "fn main() {}\n");
        assert_eq!(
            FileRead::of(&read).map(|read| read.path),
            Some("src/lib.rs")
        );
        assert_eq!(
            Opening::of(&read, FoldStep::Expanded, &workspace()),
            Opening::FileRead(FileRead {
                path: "src/lib.rs",
                content: "fn main() {}\n",
                truncated: false,
            })
        );
        assert_eq!(
            Opening::of(&read, FoldStep::Peek, &workspace()),
            Opening::Shut
        );
        // A path with a space in it, and Copilot's Tool.
        let spaced = tool_call("view", "path=my dir/a.rs view_range=[1,2]", "x");
        assert_eq!(
            FileRead::of(&spaced).map(|read| read.path),
            Some("my dir/a.rs")
        );
        // Another Tool, or one that read nothing, is output like any other.
        assert!(FileRead::of(&tool_call("grep", "path=src pattern=x", "a")).is_none());
        assert!(FileRead::of(&tool_call("Read", "file_path=a.rs", "")).is_none());
        assert!(FileRead::of(&tool_call("Read", "other_path=a.rs", "x")).is_none());
    }

    #[test]
    fn a_file_change_opens_onto_its_paths() {
        let root = workspace();
        let changed = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            changes: vec![
                FileChange::Add {
                    path: root.join("new.rs"),
                },
                FileChange::Update {
                    path: root.join("old.rs"),
                    moved_to: Some(root.join("moved.rs")),
                },
                FileChange::Unknown,
            ],
            diff_summary: None,
        };
        let Opening::Paths(paths) = Opening::of(&changed, FoldStep::Expanded, &root) else {
            panic!("paths");
        };
        assert_eq!(
            paths.iter().map(ChangedPath::spoken).collect::<Vec<_>>(),
            ["new.rs added", "old.rs moved to moved.rs"]
        );
        assert_eq!(paths[1].line(), "old.rs → moved.rs");
        assert_eq!(Opening::of(&changed, FoldStep::Peek, &root), Opening::Shut);
    }
}
