//! What an Activity opens onto in place, at the step its Fold stands at: what
//! a command printed or a Tool Call returned, the last of it or all of it; a
//! file one of them read, whole, for a Client to highlight by its path; the
//! paths a File Change touched. Each Client draws these in its own way, and
//! counts a tail in its own unit: the TUI in the rows it wraps to, the
//! desktop app in lines.
//!
//! Which Fold grammar an Activity offers, staged or binary, is decided here
//! too ([`Opening::disclosure`]), so the step a press moves to and what that
//! step opens onto are one rule. A member of a work Group, of a Turn Fold's
//! work or a lone Activity opens alike.

use std::{borrow::Cow, path::Path};

use shaman_protocol::{Activity, ActivityStatus, FileChange, ReadLayout};

use super::{FoldStep, OutputLine, output_lines, transcript_path};
use crate::{file_diffs::activity_can_open_diff, view::FoldDisclosure};

/// How much of the tail of a settled command's or Tool Call's output its Peek
/// shows, in the unit its Client counts output in.
pub const PEEK_TAIL: usize = 6;

/// How much of the tail of a running command's or Tool Call's output stands on
/// show once it has grown into view, as `transcript.commandAutoExpand` grows
/// it, in the unit its Client counts output in.
pub const LIVE_TAIL: usize = 3;

/// The Fold grammar a command's or a Tool Call's output offers at `step`: one
/// still running opens at once onto all of it, from its line or from the live
/// tail it grew into, and a settled one in stages, its Peek and then all of
/// it.
pub fn output_disclosure(status: ActivityStatus, step: FoldStep) -> FoldDisclosure {
    if status == ActivityStatus::Active {
        FoldDisclosure::Binary {
            folded: step != FoldStep::Expanded,
        }
    } else {
        FoldDisclosure::Staged(step)
    }
}

/// What an Activity opens onto at the step its Fold stands at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Opening<'a> {
    /// Nothing: it stands as its line alone, as every Activity of a kind that
    /// opens onto nothing does.
    Shut,
    /// What a command printed or a Tool Call returned.
    Output(Output<'a>),
    /// A file a command or a Tool Call read, whole.
    FileRead(ShownRead<'a>),
    /// A File Change whose summary says a diff was kept (or was too large to
    /// show): opens in place onto its diff.
    FileChangeDiff,
    /// An Approval row opened in place onto the details of what was asked.
    ApprovalDetail,
    /// A Questionnaire row opened in place onto its Questions and Answers.
    QuestionnaireDetail,
}

impl<'a> Opening<'a> {
    /// What `activity` opens onto at `step`.
    ///
    /// A command and a Tool Call open in stages, as their Fold does: the last
    /// [`PEEK_TAIL`] of their output at the Peek, all of it expanded. One
    /// still running shows the last [`LIVE_TAIL`] at the Peek it grows into
    /// and all of it once the reader opens it. One that read a file, as its
    /// Provider says, opens once onto that file, and a settled File Change
    /// with a diff (or a file too large to show) once onto its diff.
    pub fn of(activity: &'a Activity, step: FoldStep) -> Self {
        if step == FoldStep::Folded {
            return Self::Shut;
        }
        if let Some(read) = ShownRead::of(activity) {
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
            } => {
                let tail = match (step, status) {
                    (FoldStep::Expanded, _) => None,
                    (_, ActivityStatus::Active) => Some(LIVE_TAIL),
                    _ => Some(PEEK_TAIL),
                };
                Self::Output(Output {
                    output: Cow::Borrowed(output.as_str()),
                    tail,
                    truncated: *output_truncated,
                })
            }
            Activity::ToolCall {
                status,
                output,
                output_truncated,
                ..
            } => {
                let tail = match (step, status) {
                    (FoldStep::Expanded, _) => None,
                    (_, ActivityStatus::Active) => Some(LIVE_TAIL),
                    _ => Some(PEEK_TAIL),
                };
                let shown_output = if activity.is_visual_preview() {
                    shaman_protocol::format_preview_visual_diagnostics(output)
                        .map(Cow::Owned)
                        .unwrap_or_else(|| Cow::Borrowed(output.as_str()))
                } else if activity.is_visual_publication() {
                    shaman_protocol::format_publish_visual_details(output)
                        .map(Cow::Owned)
                        .unwrap_or_else(|| Cow::Borrowed(output.as_str()))
                } else if activity.is_visual_export() {
                    shaman_protocol::format_export_visual_details(output)
                        .map(Cow::Owned)
                        .unwrap_or_else(|| Cow::Borrowed(output.as_str()))
                } else {
                    Cow::Borrowed(output.as_str())
                };
                Self::Output(Output {
                    output: shown_output,
                    tail,
                    truncated: *output_truncated,
                })
            }
            Activity::FileChange { .. }
                if step == FoldStep::Expanded && activity_can_open_diff(activity) =>
            {
                Self::FileChangeDiff
            }
            Activity::Approval { .. } if step == FoldStep::Expanded => Self::ApprovalDetail,
            Activity::Questionnaire { .. } if step == FoldStep::Expanded => {
                Self::QuestionnaireDetail
            }
            _ => Self::Shut,
        }
    }

    /// The Fold grammar `activity` offers at `step`, where it opens onto
    /// anything: a command's or a Tool Call's output as
    /// [`output_disclosure`] says; a file read, a settled File Change with
    /// a diff (or a file too large to show), and an Approval at once. One
    /// that holds nothing to open onto — a File Change with no diff, or one
    /// still working — offers none.
    pub fn disclosure(activity: &Activity, step: FoldStep) -> Option<FoldDisclosure> {
        let at_once = FoldDisclosure::Binary {
            folded: step != FoldStep::Expanded,
        };
        match activity {
            Activity::Command {
                status,
                output,
                output_truncated,
                ..
            } if !output.is_empty() || *output_truncated => Some(if ShownRead::reads(activity) {
                at_once
            } else {
                output_disclosure(*status, step)
            }),
            Activity::ToolCall {
                status,
                output,
                output_truncated,
                omitted_parts,
                pictures,
                ..
            } if !output.is_empty()
                || *output_truncated
                || *omitted_parts > 0
                || !pictures.is_empty() =>
            {
                Some(if ShownRead::reads(activity) {
                    at_once
                } else {
                    output_disclosure(*status, step)
                })
            }
            Activity::FileChange { .. } if activity_can_open_diff(activity) => Some(at_once),
            Activity::Approval { .. } | Activity::Questionnaire { .. } => Some(at_once),
            _ => None,
        }
    }
}

/// What a command printed or a Tool Call returned, as an opened Activity
/// shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Output<'a> {
    pub output: Cow<'a, str>,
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
        let mut lines = output_lines(&self.output);
        let hidden = self.tail.map_or(0, |tail| lines.len().saturating_sub(tail));
        lines.drain(..hidden);
        ShownOutput { hidden, lines }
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

/// A file a command or a Tool Call read, as its Provider said it read one,
/// laid out as the file's own lines, each with its number where the output
/// gave one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShownRead<'a> {
    /// The file as the Provider named it, whose name a Client highlights its
    /// content by.
    pub path: &'a Path,
    /// Each line of the file the output holds, in order, with the number the
    /// output gave it.
    pub lines: Vec<(Option<u64>, &'a str)>,
    /// Whether Shaman's cap cut what is stored short of what was read.
    pub truncated: bool,
}

impl<'a> ShownRead<'a> {
    /// Whether `activity` read a file, as its Provider says, and finished
    /// with that file's lines to show: what it opens onto as that file.
    pub fn reads(activity: &'a Activity) -> bool {
        Self::of(activity).is_some()
    }

    /// The file `activity` read, where it read one and finished with that
    /// file's lines to show. A read that failed shows what went wrong as any
    /// output is shown, and so does one whose output does not read as its
    /// layout says, as a picture, a directory or a notebook read with the
    /// same Tool does not.
    pub fn of(activity: &'a Activity) -> Option<Self> {
        let (Activity::Command {
            status: ActivityStatus::Completed,
            output,
            output_truncated,
            read: Some(read),
            ..
        }
        | Activity::ToolCall {
            status: ActivityStatus::Completed,
            output,
            output_truncated,
            read: Some(read),
            ..
        }) = activity
        else {
            return None;
        };
        if output.is_empty() {
            return None;
        }
        Some(Self {
            path: &read.path,
            lines: laid_out(output, read.layout)?,
            truncated: *output_truncated,
        })
    }

    /// The file's lines, a line to a line.
    pub fn code(&self) -> String {
        self.lines
            .iter()
            .map(|(_, line)| *line)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Each line's number, right-aligned, a line to a line, or none where the
    /// output numbered no line.
    pub fn gutter(&self) -> Option<String> {
        let widest = self.lines.iter().filter_map(|(number, _)| *number).max()?;
        let width = widest.to_string().len();
        Some(
            self.lines
                .iter()
                .map(|(number, _)| match number {
                    Some(number) => format!("{number:>width$}"),
                    None => " ".repeat(width),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

/// The file's lines `output` holds as `layout` lays them out, each with the
/// number it gave it, or none where no line reads as a numbered or diff
/// layout says. A line that does not stands as it is, unnumbered.
fn laid_out(output: &str, layout: ReadLayout) -> Option<Vec<(Option<u64>, &str)>> {
    let mut lines = match layout {
        ReadLayout::Plain | ReadLayout::Unknown => {
            return Some(
                output
                    .trim_end_matches(['\n', '\r'])
                    .lines()
                    .map(|line| (None, line))
                    .collect(),
            );
        }
        ReadLayout::Numbered => output
            .lines()
            .map(|line| numbered(line).map_or((None, line), |(n, rest)| (Some(n), rest)))
            .collect::<Vec<_>>(),
        ReadLayout::UnchangedDiff => {
            let mut lines = Vec::new();
            let mut next = None;
            for line in output.lines() {
                if let Some(start) = hunk_start(line) {
                    next = Some(start);
                } else if let Some(at) = next.as_mut() {
                    lines.push((Some(*at), line.strip_prefix(' ').unwrap_or(line)));
                    *at += 1;
                }
            }
            lines
        }
    };
    // The blank line a file's last line break leaves stands for nothing of it.
    while lines.last().is_some_and(|(_, line)| line.trim().is_empty()) {
        lines.pop();
    }
    lines
        .iter()
        .any(|(number, _)| number.is_some())
        .then_some(lines)
}

/// A line `cat -n` numbered: its number, right-aligned in spaces, then a tab
/// or an arrow, then the line.
fn numbered(line: &str) -> Option<(u64, &str)> {
    let rest = line.trim_start_matches(' ');
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let number = rest[..digits].parse().ok()?;
    let rest = &rest[digits..];
    let rest = rest.strip_prefix('\t').or_else(|| rest.strip_prefix('→'))?;
    Some((number, rest))
}

/// The number of the first line a hunk's header (`@@ -a,b +c,d @@`) names.
fn hunk_start(line: &str) -> Option<u64> {
    let after = line.strip_prefix("@@ ")?.split(' ').nth(1)?;
    after.strip_prefix('+')?.split(',').next()?.parse().ok()
}

/// How a File Change touched one path.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PathChange {
    Add,
    Delete,
    /// Moved to another path, and edited there or not.
    Rename,
    Edit,
    /// A way this build does not know, from a side newer than it.
    Unknown,
}

impl PathChange {
    /// What a File Change standing at `status` says it did to a path, in the
    /// words the Transcript says it in: as it goes, as it went, or as it
    /// failed or was stopped. A change of a way this build does not know is
    /// said to have changed it.
    pub const fn action(self, status: ActivityStatus) -> &'static str {
        use ActivityStatus::{Active, Completed, Failed, Interrupted, Unknown};
        match (self, status) {
            (Self::Unknown, _) => "Changed",
            (Self::Add, Active) => "Creating",
            (Self::Delete, Active) => "Deleting",
            (Self::Rename, Active) => "Renaming",
            (Self::Edit, Active) => "Editing",
            (Self::Add, Completed | Unknown) => "Created",
            (Self::Delete, Completed | Unknown) => "Deleted",
            (Self::Rename, Completed | Unknown) => "Renamed",
            (Self::Edit, Completed | Unknown) => "Edited",
            (Self::Add, Failed) => "Failed to create",
            (Self::Delete, Failed) => "Failed to delete",
            (Self::Rename, Failed) => "Failed to rename",
            (Self::Edit, Failed) => "Failed to edit",
            (Self::Add, Interrupted) => "Stopped creating",
            (Self::Delete, Interrupted) => "Stopped deleting",
            (Self::Rename, Interrupted) => "Stopped renaming",
            (Self::Edit, Interrupted) => "Stopped editing",
        }
    }
}

/// One path a File Change touched, as a Transcript names it: from where the
/// Session works, a move as where it was and where it went.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangedPath {
    pub change: PathChange,
    /// The path as a Transcript names it, before a Client makes it safe to
    /// draw on one line.
    pub path: String,
}

impl ChangedPath {
    pub fn of(change: &FileChange, workspace: &Path) -> Self {
        let named = |path: &Path| transcript_path(path, workspace);
        match change {
            FileChange::Add { path } => Self {
                change: PathChange::Add,
                path: named(path),
            },
            FileChange::Delete { path } => Self {
                change: PathChange::Delete,
                path: named(path),
            },
            FileChange::Update {
                path,
                moved_to: Some(moved_to),
            } => Self {
                change: PathChange::Rename,
                path: format!("{} → {}", named(path), named(moved_to)),
            },
            FileChange::Update {
                path,
                moved_to: None,
            } => Self {
                change: PathChange::Edit,
                path: named(path),
            },
            FileChange::Unknown => Self {
                change: PathChange::Unknown,
                path: "a file, in a way this Shaman does not know".to_owned(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use shaman_protocol::{ActivityId, FileRead, TurnId};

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
            read: None,
        }
    }

    fn reading(output: &str, layout: ReadLayout) -> Activity {
        Activity::ToolCall {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            name: "Read".to_owned(),
            server: None,
            input: "file_path=src/lib.rs".to_owned(),
            input_truncated: false,
            output: output.to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            read: Some(FileRead {
                path: PathBuf::from("src/lib.rs"),
                layout,
            }),
            progress: None,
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
    fn a_command_opens_onto_the_tail_of_its_output_then_all_of_it() {
        let ran = command(ActivityStatus::Completed, 10);
        assert_eq!(Opening::of(&ran, FoldStep::Folded), Opening::Shut);
        let peek = Opening::of(&ran, FoldStep::Peek);
        assert_eq!(
            shown(&peek),
            (4, (5..=10).map(|n| format!("line {n}")).collect())
        );
        let all = Opening::of(&ran, FoldStep::Expanded);
        assert_eq!(shown(&all).0, 0);
        assert_eq!(shown(&all).1.len(), 10);
        assert_eq!(earlier_lines(4), "4 earlier lines");
        assert_eq!(show_all_lines(10), "Show all 10 lines");
        assert_eq!(
            Opening::disclosure(&ran, FoldStep::Peek),
            Some(FoldDisclosure::Staged(FoldStep::Peek))
        );
        assert_eq!(
            Opening::disclosure(&command(ActivityStatus::Completed, 0), FoldStep::Folded),
            None,
            "a command that printed nothing opens onto nothing"
        );
    }

    #[test]
    fn a_running_command_grows_into_its_live_tail_and_opens_at_once() {
        let running = command(ActivityStatus::Active, 5);
        assert_eq!(
            shown(&Opening::of(&running, FoldStep::Peek)),
            (2, vec!["line 3".into(), "line 4".into(), "line 5".into()])
        );
        assert_eq!(shown(&Opening::of(&running, FoldStep::Expanded)).1.len(), 5);
        assert_eq!(
            Opening::disclosure(&running, FoldStep::Peek),
            Some(FoldDisclosure::Binary { folded: true })
        );
    }

    #[test]
    fn a_colour_set_above_the_tail_holds_in_it() {
        let mut ran = command(ActivityStatus::Completed, 0);
        if let Activity::Command { output, .. } = &mut ran {
            *output = format!("\x1b[32m{}", "ok\n".repeat(8));
        }
        let Opening::Output(output) = Opening::of(&ran, FoldStep::Peek) else {
            panic!("output");
        };
        let shown = output.shown();
        assert_eq!(shown.lines.len(), PEEK_TAIL);
        assert!(shown.lines.iter().all(|line| {
            line.runs[0].style.foreground == Some(super::super::RunColour::Ansi(2))
        }));
    }

    #[test]
    fn a_file_read_opens_once_onto_the_file_its_provider_says_it_read() {
        let read = reading("fn main() {}\n", ReadLayout::Plain);
        let Opening::FileRead(shown) = Opening::of(&read, FoldStep::Expanded) else {
            panic!("a file read");
        };
        assert_eq!(shown.path, Path::new("src/lib.rs"));
        assert_eq!(shown.code(), "fn main() {}");
        assert_eq!(shown.gutter(), None);
        assert_eq!(Opening::of(&read, FoldStep::Peek), Opening::Shut);
        assert_eq!(
            Opening::disclosure(&read, FoldStep::Folded),
            Some(FoldDisclosure::Binary { folded: true })
        );
        // A Tool Call its Provider says nothing of reads no file, whatever it is called.
        let mut unsaid = read.clone();
        if let Activity::ToolCall { read, .. } = &mut unsaid {
            *read = None;
        }
        assert!(!ShownRead::reads(&unsaid));
        assert_eq!(
            Opening::disclosure(&unsaid, FoldStep::Folded),
            Some(FoldDisclosure::Staged(FoldStep::Folded))
        );
    }

    #[test]
    fn a_read_numbered_or_laid_out_as_a_diff_shows_the_files_lines_beside_their_numbers() {
        let numbered = reading(
            "     9\tfn main() {\n    10→    run();\n    11\t}\n    12\t",
            ReadLayout::Numbered,
        );
        let shown = ShownRead::of(&numbered).unwrap();
        assert_eq!(shown.code(), "fn main() {\n    run();\n}");
        assert_eq!(shown.gutter().as_deref(), Some(" 9\n10\n11"));

        let diff = reading(
            concat!(
                "\ndiff --git a/src/lib.rs b/src/lib.rs\nindex 0000000..0000000 100644\n",
                "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n",
                " fn main() {\n     run();\n }\n \n"
            ),
            ReadLayout::UnchangedDiff,
        );
        let shown = ShownRead::of(&diff).unwrap();
        assert_eq!(shown.code(), "fn main() {\n    run();\n}");
        assert_eq!(shown.gutter().as_deref(), Some("1\n2\n3"));

        // An output no line of which reads as its layout says is no file's lines, and is shown as any output
        // is: a directory Copilot's view listed, a picture it looked at, a notebook Claude read.
        for (output, layout) in [
            ("src/\nCargo.toml\n", ReadLayout::UnchangedDiff),
            ("Viewed image file successfully.", ReadLayout::UnchangedDiff),
            (
                "<cell id=\"cell-0\">show()</cell id=\"cell-0\">\n\n<picture>",
                ReadLayout::Numbered,
            ),
        ] {
            let read = reading(output, layout);
            assert!(!ShownRead::reads(&read), "{output:?}");
            assert_eq!(
                Opening::disclosure(&read, FoldStep::Folded),
                Some(FoldDisclosure::Staged(FoldStep::Folded)),
                "it opens as output does"
            );
            assert!(matches!(
                Opening::of(&read, FoldStep::Peek),
                Opening::Output(_)
            ));
        }
    }

    #[test]
    fn a_file_change_opens_only_when_settled_with_a_diff_and_formats_paths_in_the_transcripts_words()
     {
        use shaman_protocol::{DiffNotKept, FileChangeDiffSummary, FileDiffSummary};

        let root = workspace();
        let changes = vec![
            FileChange::Add {
                path: root.join("new.rs"),
            },
            FileChange::Update {
                path: root.join("old.rs"),
                moved_to: Some(root.join("moved.rs")),
            },
            FileChange::Unknown,
        ];
        let without_diff = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            changes: changes.clone(),
            diff_summary: None,
        };
        assert_eq!(Opening::disclosure(&without_diff, FoldStep::Folded), None);
        assert_eq!(
            Opening::of(&without_diff, FoldStep::Expanded),
            Opening::Shut,
            "a File Change with no diff does not open"
        );

        let working = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Active,
            changes: changes.clone(),
            diff_summary: Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![FileDiffSummary::kept(root.join("new.rs"), 2, 0)],
            }),
        };
        assert_eq!(Opening::disclosure(&working, FoldStep::Folded), None);
        assert_eq!(
            Opening::of(&working, FoldStep::Expanded),
            Opening::Shut,
            "a working File Change does not open onto a growing diff"
        );

        let with_diff = Activity::FileChange {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            changes: changes.clone(),
            diff_summary: Some(FileChangeDiffSummary {
                revision: 1,
                files: vec![
                    FileDiffSummary::kept(root.join("new.rs"), 2, 0),
                    FileDiffSummary::not_kept_because(
                        root.join("old.rs"),
                        10,
                        4,
                        DiffNotKept::TooLarge,
                    ),
                ],
            }),
        };
        assert_eq!(
            Opening::disclosure(&with_diff, FoldStep::Folded),
            Some(FoldDisclosure::Binary { folded: true })
        );
        assert_eq!(
            Opening::of(&with_diff, FoldStep::Expanded),
            Opening::FileChangeDiff
        );
        assert_eq!(
            changes
                .iter()
                .map(|change| {
                    let path = ChangedPath::of(change, &root);
                    format!(
                        "{} {}",
                        path.change.action(ActivityStatus::Completed),
                        path.path
                    )
                })
                .collect::<Vec<_>>(),
            [
                "Created new.rs",
                "Renamed old.rs → moved.rs",
                "Changed a file, in a way this Shaman does not know"
            ]
        );
        assert_eq!(
            PathChange::Edit.action(ActivityStatus::Interrupted),
            "Stopped editing"
        );
        assert_eq!(Opening::of(&with_diff, FoldStep::Peek), Opening::Shut);
    }

    #[test]
    fn a_tool_call_with_pictures_or_omitted_parts_opens_even_with_empty_output() {
        use shaman_protocol::{
            AttachmentDescriptor, AttachmentId, AttachmentKind, PictureNotKept, PictureOutcome,
        };

        let empty_tool = |omitted_parts, pictures| Activity::ToolCall {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            name: "screenshot".to_owned(),
            server: None,
            input: String::new(),
            input_truncated: false,
            output: String::new(),
            output_truncated: false,
            omitted_parts,
            pictures,
            read: None,
            progress: None,
        };

        let plain = empty_tool(0, Vec::new());
        assert_eq!(Opening::disclosure(&plain, FoldStep::Folded), None);

        let with_kept = empty_tool(
            1,
            vec![PictureOutcome::kept(AttachmentDescriptor {
                id: AttachmentId::new("shot-1"),
                kind: AttachmentKind::Image {
                    width: 640,
                    height: 480,
                },
                mime_type: "image/png".to_owned(),
                byte_length: 1024,
            })],
        );
        assert_eq!(
            Opening::disclosure(&with_kept, FoldStep::Folded),
            Some(FoldDisclosure::Staged(FoldStep::Folded))
        );
        assert_eq!(Opening::of(&with_kept, FoldStep::Folded), Opening::Shut);
        assert!(matches!(
            Opening::of(&with_kept, FoldStep::Peek),
            Opening::Output(Output {
                output: Cow::Borrowed(""),
                truncated: false,
                ..
            })
        ));

        let with_not_kept = empty_tool(1, vec![PictureOutcome::not_kept(PictureNotKept::TooLarge)]);
        assert_eq!(
            Opening::disclosure(&with_not_kept, FoldStep::Folded),
            Some(FoldDisclosure::Staged(FoldStep::Folded))
        );

        let legacy_omitted = empty_tool(2, Vec::new());
        assert_eq!(
            Opening::disclosure(&legacy_omitted, FoldStep::Folded),
            Some(FoldDisclosure::Staged(FoldStep::Folded))
        );
    }

    #[test]
    fn preview_visual_tool_call_opens_onto_formatted_diagnostics() {
        let output_json = r#"{"preview_id":"pv_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","viewport_width":760,"content_width":820,"content_height":450,"captured_height":450,"truncated":false,"horizontal_overflow":true,"console":[],"exceptions":[],"blocked_resources":[],"missing_resources":[],"warnings":["Content overflows horizontally."]}"#;
        let preview = Activity::ToolCall {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            name: shaman_protocol::PREVIEW_VISUAL_TOOL.to_owned(),
            server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
            input: "html=inline HTML (1.0 KiB)".to_owned(),
            input_truncated: false,
            output: output_json.to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            read: None,
            progress: None,
        };
        let Opening::Output(output) = Opening::of(&preview, FoldStep::Expanded) else {
            panic!("expected Opening::Output");
        };
        assert!(output.output.contains("Viewport: 760 px wide"));
        assert!(
            output
                .output
                .contains("horizontal overflow (820 px > 760 px viewport)")
        );
    }

    #[test]
    fn publish_visual_tool_call_opens_onto_formatted_details() {
        let output_json = r#"{"visual_id":"vis_0123456789abcdef0123456789abcdef","title":"Cache hit rate","description":"Line chart showing cache hit rate rising from 40% to 92%.","markdown_reference":"[Cache hit rate](shaman-visual://vis_0123456789abcdef0123456789abcdef)","measurements":{"viewport_width":760,"content_width":760,"content_height":360,"captured_height":360},"document_bytes":1536,"still_bytes":12288}"#;
        let activity = Activity::ToolCall {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            status: ActivityStatus::Completed,
            name: shaman_protocol::PUBLISH_VISUAL_TOOL.to_owned(),
            server: Some(shaman_protocol::BROKER_SERVER_NAME.to_owned()),
            input: "{\"preview_id\":\"pv_1\",\"title\":\"Cache hit rate\"}".to_owned(),
            input_truncated: false,
            output: output_json.to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            read: None,
            pictures: Vec::new(),
            progress: None,
        };

        let Opening::Output(output) = Opening::of(&activity, FoldStep::Expanded) else {
            panic!("expected expanded publish_visual details");
        };
        assert!(output.output.contains("Title: Cache hit rate"));
        assert!(
            output
                .output
                .contains("Description: Line chart showing cache hit rate")
        );
        assert!(
            output
                .output
                .contains("Visual ID: vis_0123456789abcdef0123456789abcdef")
        );
        assert!(
            output
                .output
                .contains("shaman-visual://vis_0123456789abcdef0123456789abcdef")
        );
    }
}
