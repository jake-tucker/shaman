//! A File Change's diffs as the Server keeps them (ADR-0085): what a
//! Provider's adapter reports of each file, turned into one unified patch a
//! file under a header the Server writes itself, the lines each added and
//! removed counted beside it, and what is too large left out.
//!
//! Every Provider reports the change in its own form, and each adapter turns
//! that into a [`ReportedFileDiff`]: the hunks it gave, or a created or
//! deleted file's whole text. Everything after that is the same for all of
//! them, here, so a diff reads alike whoever made it and a Client is never
//! left to know a Provider's dialect.

use std::path::{Path, PathBuf};

use crate::protocol::{DiffNotKept, FileChange, FileDiff, FileDiffSummary};

/// The most patch text kept for one file. A file whose patch is longer is
/// not kept, and keeps its counts.
pub(crate) const MAX_FILE_PATCH_BYTES: usize = 256 * 1024;

/// The most patch text kept for one File Change, its files taken in the
/// order they were reported: each is kept where it fits what the files kept
/// before it left, so one that would carry the File Change past it is not
/// kept, and keeps its counts, while a later, shorter one may still be. A
/// file too large on its own counts toward nothing.
pub(crate) const MAX_FILE_CHANGE_PATCH_BYTES: usize = 1024 * 1024;

/// What a Provider reported of one file of a File Change: which change it
/// was, and what it gave of the change's content.
///
/// Each file names its change whole, though the File Change's Activity
/// already lists its files, because a Provider says what a file's change was
/// with what it gives of it, and the paths the Activity lists may be streamed
/// anew while a report stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportedFileDiff {
    /// The file and what became of it, as the File Change's Activity names
    /// it.
    pub change: FileChange,
    pub body: ReportedDiffBody,
}

/// What a Provider gave of one file's change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReportedDiffBody {
    /// Unified diff text of this one file: its hunks, each led by its `@@`
    /// line, and whatever the Provider wrote around them, which is dropped.
    /// A hunk runs for as many lines as its `@@` line counts, so a Provider
    /// that reports several files in one text has its adapter split it by
    /// file before reporting each.
    Hunks(String),
    /// The whole text of a file the change created, or of one it deleted.
    /// An updated file's whole text says nothing of what changed in it, and
    /// gives no diff.
    WholeText(String),
    /// Counts of lines added and removed alone, with no patch text: as a
    /// Copilot completion cut short reports for a single-file change from
    /// telemetry. Keeps the counts in the Activity's summary with `kept:
    /// false` and no reason.
    Counts { added: u32, removed: u32 },
}

/// What the Server keeps of one report of a File Change's diffs: what its
/// Activity's summary says of each file, and the diffs it keeps beside it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeptDiffs {
    pub(crate) summaries: Vec<FileDiffSummary>,
    pub(crate) diffs: Vec<FileDiff>,
}

impl KeptDiffs {
    /// Whether the report gave a diff of no file at all, which keeps
    /// nothing in place of what was kept before.
    pub(crate) fn is_empty(&self) -> bool {
        self.summaries.is_empty()
    }
}

/// What the Server keeps of `reported`, a Provider's report of a File
/// Change's files in the order it gave them.
///
/// A report replaces whatever the File Change kept before, whole: it does
/// not add to it. A Provider that reports one file at a time, as one asking
/// once a file before it writes does, has its adapter gather the files and
/// report all of them each time.
///
/// A file whose report gives no diff — an update given as whole text, hunks
/// that will not read, or no hunk at all, as of an empty file created — is
/// left out. One whose patch is too large keeps its counts and says so. One
/// whose path a patch's header cannot name, being no Unicode or holding a
/// control character such as a tab or a newline, keeps its counts alone.
pub(crate) fn keep(reported: &[ReportedFileDiff]) -> KeptDiffs {
    let mut kept = KeptDiffs::default();
    let mut total = 0;
    for diff in reported {
        let Some(built) = Built::of(diff) else {
            continue;
        };
        let (text, not_kept) = match built.text {
            Some(text)
                if text.len() <= MAX_FILE_PATCH_BYTES
                    && total + text.len() <= MAX_FILE_CHANGE_PATCH_BYTES =>
            {
                (Some(text), None)
            }
            Some(_) => (None, Some(DiffNotKept::TooLarge)),
            None => (None, None),
        };
        kept.summaries.push(match (&text, not_kept) {
            (Some(_), _) => FileDiffSummary::kept(&built.path, built.added, built.removed),
            (None, Some(reason)) => {
                FileDiffSummary::not_kept_because(&built.path, built.added, built.removed, reason)
            }
            (None, None) => FileDiffSummary::not_kept(&built.path, built.added, built.removed),
        });
        if let Some(text) = text {
            total += text.len();
            kept.diffs.push(FileDiff {
                path: built.path,
                patch: text,
            });
        }
    }
    kept
}

/// One file's diff, built: its patch, where its header can name its paths,
/// and the lines it added and removed.
struct Built {
    path: PathBuf,
    text: Option<String>,
    added: u32,
    removed: u32,
}

impl Built {
    fn of(diff: &ReportedFileDiff) -> Option<Self> {
        let (path, old, new) = match &diff.change {
            FileChange::Add { path } => (path, None, Some(path)),
            FileChange::Delete { path } => (path, Some(path), None),
            FileChange::Update { path, moved_to } => {
                (path, Some(path), Some(moved_to.as_ref().unwrap_or(path)))
            }
            FileChange::Unknown => return None,
        };
        if let ReportedDiffBody::Counts { added, removed } = diff.body {
            return Some(Self {
                path: path.clone(),
                text: None,
                added,
                removed,
            });
        }
        let hunks = match (&diff.body, &diff.change) {
            (ReportedDiffBody::Hunks(text), _) => Hunks::read(text)?,
            (ReportedDiffBody::WholeText(text), FileChange::Add { .. }) => Hunks::whole(text, '+')?,
            (ReportedDiffBody::WholeText(text), FileChange::Delete { .. }) => {
                Hunks::whole(text, '-')?
            }
            (ReportedDiffBody::WholeText(_), _) | (ReportedDiffBody::Counts { .. }, _) => {
                return None;
            }
        };
        let side = |prefix: &str, path: Option<&PathBuf>| match path {
            Some(path) => header_path(path).map(|path| format!("{prefix}{path}")),
            None => Some("/dev/null".to_owned()),
        };
        let text = side("a/", old)
            .zip(side("b/", new))
            .map(|(old, new)| format!("--- {old}\n+++ {new}\n{}", hunks.text));
        Some(Self {
            path: path.clone(),
            text,
            added: hunks.added,
            removed: hunks.removed,
        })
    }
}

/// `path` as a patch's header names it, with `/` between its parts as every
/// reader of unified diffs takes them: unquoted, as git writes a path with
/// nothing in it that needs quoting, so a space stays as it is. `None` for a
/// path that is no Unicode, or that holds a control character, which an
/// unquoted header line cannot carry.
fn header_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    #[cfg(windows)]
    let text = text.replace('\\', "/");
    #[cfg(not(windows))]
    let text = text.to_owned();
    Some(text)
}

/// A patch's hunks, as they are kept beneath its header.
struct Hunks {
    text: String,
    added: u32,
    removed: u32,
}

impl Hunks {
    /// The hunks of unified diff text: from the first `@@` line, each hunk
    /// for as many lines as its `@@` line counts, with any `\ No newline`
    /// mark after a line, and nothing after the last. `None` where there is
    /// no hunk, or a hunk will not read.
    fn read(text: &str) -> Option<Self> {
        let mut lines = text.split_inclusive('\n').peekable();
        while lines.next_if(|line| !line.starts_with("@@")).is_some() {}
        let mut hunks = Self {
            text: String::new(),
            added: 0,
            removed: 0,
        };
        while let Some(header) = lines.next_if(|line| line.starts_with("@@")) {
            let (old_length, new_length) = hunk_lengths(header)?;
            hunks.push(header);
            let (mut old, mut new) = (0, 0);
            // A hunk the text ends inside of is kept as far as it goes.
            while old < old_length || new < new_length {
                let Some(line) = lines.next() else { break };
                match line.as_bytes().first() {
                    Some(b'+') => {
                        new += 1;
                        hunks.added = hunks.added.saturating_add(1);
                    }
                    Some(b'-') => {
                        old += 1;
                        hunks.removed = hunks.removed.saturating_add(1);
                    }
                    Some(b'\\') => {}
                    // Context, and an empty line of context written without
                    // its leading space.
                    Some(b' ' | b'\n' | b'\r') => {
                        old += 1;
                        new += 1;
                    }
                    _ => return None,
                }
                if old > old_length || new > new_length {
                    return None;
                }
                hunks.push(line);
            }
            while let Some(mark) = lines.next_if(|line| line.starts_with('\\')) {
                hunks.push(mark);
            }
        }
        (!hunks.text.is_empty()).then_some(hunks)
    }

    /// `text`, a whole file, as one hunk of nothing but lines `sign` marks:
    /// `+` for a file created, `-` for one deleted. `None` for an empty
    /// file, which is no hunk at all.
    fn whole(text: &str, sign: char) -> Option<Self> {
        let lines = text.split_inclusive('\n').collect::<Vec<_>>();
        if lines.is_empty() {
            return None;
        }
        let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
        let mut hunks = Self {
            text: String::new(),
            added: 0,
            removed: 0,
        };
        let range = if count == 1 {
            "1".to_owned()
        } else {
            format!("1,{count}")
        };
        if sign == '+' {
            hunks.added = count;
            hunks.push(&format!("@@ -0,0 +{range} @@\n"));
        } else {
            hunks.removed = count;
            hunks.push(&format!("@@ -{range} +0,0 @@\n"));
        }
        for line in &lines {
            hunks.text.push(sign);
            hunks.push(line);
        }
        if !text.ends_with('\n') {
            hunks.push("\\ No newline at end of file\n");
        }
        Some(hunks)
    }

    /// Adds `line` to the hunks, ended with a newline where it had none.
    fn push(&mut self, line: &str) {
        self.text.push_str(line);
        if !line.ends_with('\n') {
            self.text.push('\n');
        }
    }
}

/// How many lines of the file before and after a hunk spans, read from its
/// `@@ -start[,length] +start[,length] @@` line, a length left out being one.
fn hunk_lengths(header: &str) -> Option<(u32, u32)> {
    let ranges = header.strip_prefix("@@ ")?;
    let (ranges, _) = ranges.split_once(" @@")?;
    let (old, new) = ranges.split_once(' ')?;
    let length = |range: &str, sign: char| -> Option<u32> {
        let range = range.strip_prefix(sign)?;
        match range.split_once(',') {
            Some((start, length)) => {
                start.parse::<u32>().ok()?;
                length.parse().ok()
            }
            None => range.parse::<u32>().ok().map(|_| 1),
        }
    };
    Some((length(old, '-')?, length(new, '+')?))
}

#[cfg(test)]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn update(path: &str, hunks: &str) -> ReportedFileDiff {
        ReportedFileDiff {
            change: FileChange::Update {
                path: path.into(),
                moved_to: None,
            },
            body: ReportedDiffBody::Hunks(hunks.to_owned()),
        }
    }

    fn created(path: impl Into<PathBuf>, text: &str) -> ReportedFileDiff {
        ReportedFileDiff {
            change: FileChange::Add { path: path.into() },
            body: ReportedDiffBody::WholeText(text.to_owned()),
        }
    }

    fn deleted(path: &str, text: &str) -> ReportedFileDiff {
        ReportedFileDiff {
            change: FileChange::Delete { path: path.into() },
            body: ReportedDiffBody::WholeText(text.to_owned()),
        }
    }

    fn summary(path: &str, kept: bool, added: u32, removed: u32) -> FileDiffSummary {
        if kept {
            FileDiffSummary::kept(path, added, removed)
        } else {
            FileDiffSummary::not_kept(path, added, removed)
        }
    }

    fn too_large(path: &str, added: u32) -> FileDiffSummary {
        FileDiffSummary::not_kept_because(path, added, 0, DiffNotKept::TooLarge)
    }

    /// The limits as B1 gives them.
    #[test]
    fn the_limits_are_256_kib_for_one_file_and_1_mib_for_one_file_change() {
        assert_eq!(MAX_FILE_PATCH_BYTES, 262_144);
        assert_eq!(MAX_FILE_CHANGE_PATCH_BYTES, 1_048_576);
    }

    fn diff(path: &str, patch: &str) -> FileDiff {
        FileDiff {
            path: path.into(),
            patch: patch.to_owned(),
        }
    }

    #[test]
    fn an_update_is_its_hunks_under_the_servers_header_and_nothing_written_ahead_of_them() {
        let kept = keep(&[update(
            "src/lib.rs",
            "diff --git a/x b/x\nindex 1..2\n--- x\n+++ x\n@@ -1,3 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn c() {}\n fn d() {}\n@@ -9 +9,2 @@\n-x\n+y\n+z\n",
        )]);

        assert_eq!(kept.summaries, [summary("src/lib.rs", true, 3, 2)]);
        assert_eq!(
            kept.diffs,
            [diff(
                "src/lib.rs",
                "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn c() {}\n fn d() {}\n@@ -9 +9,2 @@\n-x\n+y\n+z\n",
            )]
        );
    }

    #[test]
    fn what_follows_the_last_hunk_is_dropped_and_a_missing_newline_is_marked_as_given() {
        let kept = keep(&[ReportedFileDiff {
            change: FileChange::Update {
                path: "old.rs".into(),
                moved_to: Some("new.rs".into()),
            },
            body: ReportedDiffBody::Hunks(
                "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n\n\nMoved to: new.rs".to_owned(),
            ),
        }]);

        assert_eq!(kept.summaries, [summary("old.rs", true, 1, 1)]);
        assert_eq!(
            kept.diffs[0].patch,
            "--- a/old.rs\n+++ b/new.rs\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn a_created_file_is_all_additions_and_a_deleted_one_all_removals() {
        let kept = keep(&[
            created("README.md", "new line\nsecond\n"),
            deleted("obsolete.txt", "gone"),
        ]);

        assert_eq!(
            kept.summaries,
            [
                summary("README.md", true, 2, 0),
                summary("obsolete.txt", true, 0, 1),
            ]
        );
        assert_eq!(
            kept.diffs,
            [
                diff(
                    "README.md",
                    "--- /dev/null\n+++ b/README.md\n@@ -0,0 +1,2 @@\n+new line\n+second\n"
                ),
                diff(
                    "obsolete.txt",
                    "--- a/obsolete.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n\\ No newline at end of file\n"
                ),
            ]
        );
    }

    #[test]
    fn an_empty_file_created_or_deleted_has_no_hunk_and_so_no_diff() {
        let kept = keep(&[created("empty.txt", ""), deleted("blank.txt", "")]);

        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn a_created_file_given_as_hunks_is_still_headed_as_created() {
        let kept = keep(&[ReportedFileDiff {
            change: FileChange::Add {
                path: "new.rs".into(),
            },
            body: ReportedDiffBody::Hunks(
                "create file mode 100644\n--- a/dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fn main() {}\n"
                    .to_owned(),
            ),
        }]);

        assert_eq!(
            kept.diffs[0].patch,
            "--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fn main() {}\n"
        );
    }

    #[test]
    fn a_report_that_gives_no_diff_leaves_its_file_out() {
        let kept = keep(&[
            update("prose.rs", "private patch"),
            update("broken.rs", "@@ -1,2 +1,2 @@\n context\n?what\n"),
            ReportedFileDiff {
                change: FileChange::Update {
                    path: "whole.rs".into(),
                    moved_to: None,
                },
                body: ReportedDiffBody::WholeText("the file as it stands\n".to_owned()),
            },
            ReportedFileDiff {
                change: FileChange::Unknown,
                body: ReportedDiffBody::Hunks("@@ -1 +1 @@\n-a\n+b\n".to_owned()),
            },
            update("kept.rs", "@@ -1 +1 @@\n-a\n+b\n"),
        ]);

        assert_eq!(kept.summaries, [summary("kept.rs", true, 1, 1)]);
        assert_eq!(kept.diffs.len(), 1);
        assert!(keep(&[update("prose.rs", "private patch")]).is_empty());
    }

    #[test]
    fn a_path_a_header_line_cannot_carry_keeps_its_counts_alone_and_a_space_is_written_as_is() {
        let kept = keep(&[
            created("tab\there.txt", "a\n"),
            created("line\nbreak.txt", "a\nb\n"),
            created("with space.txt", "a\n"),
        ]);

        assert_eq!(
            kept.summaries,
            [
                summary("tab\there.txt", false, 1, 0),
                summary("line\nbreak.txt", false, 2, 0),
                summary("with space.txt", true, 1, 0),
            ],
            "no reason is given for a file that keeps its counts alone"
        );
        assert_eq!(
            kept.diffs,
            [diff(
                "with space.txt",
                "--- /dev/null\n+++ b/with space.txt\n@@ -0,0 +1 @@\n+a\n"
            )]
        );
    }

    /// A path rooted as this platform roots one, and how a header writes it.
    #[cfg(windows)]
    const ROOTED: (&str, &str) = (r"C:\work\src\lib.rs", "C:/work/src/lib.rs");
    #[cfg(not(windows))]
    const ROOTED: (&str, &str) = ("/work/src/lib.rs", "/work/src/lib.rs");

    #[test]
    fn a_header_writes_a_rooted_path_with_slashes_between_its_parts() {
        let (path, written) = ROOTED;
        let kept = keep(&[ReportedFileDiff {
            change: FileChange::Update {
                path: path.into(),
                moved_to: None,
            },
            body: ReportedDiffBody::Hunks("@@ -1 +1 @@\n-a\n+b\n".to_owned()),
        }]);

        assert_eq!(kept.diffs[0].path, PathBuf::from(path), "named as reported");
        assert_eq!(
            kept.diffs[0].patch,
            format!("--- a/{written}\n+++ b/{written}\n@@ -1 +1 @@\n-a\n+b\n")
        );
    }

    /// The length of the patch `reported` builds, kept or not.
    fn patch_length(reported: &ReportedFileDiff) -> usize {
        Built::of(reported)
            .and_then(|built| built.text)
            .expect("the report builds a patch")
            .len()
    }

    /// A created file named `path` whose patch is exactly `length` bytes:
    /// one line, as long as its header and hunk line leave room for.
    fn created_of_length(path: &str, length: usize) -> ReportedFileDiff {
        // The patch of a one-character line is everything around it, and
        // the character and its newline.
        let around = patch_length(&created(path, "x\n")) - 2;
        let reported = created(path, &format!("{}\n", "x".repeat(length - around - 1)));
        assert_eq!(patch_length(&reported), length);
        reported
    }

    #[test]
    fn a_patch_of_exactly_the_limit_for_one_file_is_kept_and_one_byte_longer_is_not() {
        let kept = keep(&[
            created_of_length("exact.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("longer.txt", MAX_FILE_PATCH_BYTES + 1),
        ]);

        assert_eq!(
            kept.summaries,
            [summary("exact.txt", true, 1, 0), too_large("longer.txt", 1)]
        );
        assert_eq!(kept.diffs.len(), 1);
    }

    #[test]
    fn files_reaching_exactly_the_limit_for_one_file_change_are_kept_and_one_byte_more_is_not() {
        // Three files at the limit for one file, and a fourth 100 bytes
        // short of it, leave 100 bytes of the File Change's limit.
        let filled = [
            created_of_length("1.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("2.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("3.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("4.txt", MAX_FILE_PATCH_BYTES - 100),
        ];
        assert_eq!(MAX_FILE_PATCH_BYTES * 4, MAX_FILE_CHANGE_PATCH_BYTES);

        let fits = keep(&[filled.to_vec(), vec![created_of_length("5.txt", 100)]].concat());
        assert!(
            fits.summaries.iter().all(FileDiffSummary::is_kept),
            "{:?}",
            fits.summaries
        );
        assert_eq!(
            fits.diffs
                .iter()
                .map(|diff| diff.patch.len())
                .sum::<usize>(),
            MAX_FILE_CHANGE_PATCH_BYTES
        );

        let over = keep(
            &[
                filled.to_vec(),
                vec![
                    created_of_length("5.txt", 101),
                    // A later one that fits what is left is still kept.
                    created_of_length("6.txt", 100),
                ],
            ]
            .concat(),
        );
        assert_eq!(over.summaries[4], too_large("5.txt", 1));
        assert!(over.summaries[5].is_kept());
        assert_eq!(
            over.diffs
                .iter()
                .map(|diff| diff.path.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            ["1.txt", "2.txt", "3.txt", "4.txt", "6.txt"]
        );
    }

    #[test]
    fn a_file_too_large_on_its_own_counts_toward_nothing() {
        let kept = keep(&[
            created_of_length("large.txt", MAX_FILE_PATCH_BYTES + 1),
            created_of_length("1.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("2.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("3.txt", MAX_FILE_PATCH_BYTES),
            created_of_length("4.txt", MAX_FILE_PATCH_BYTES),
        ]);

        assert_eq!(kept.summaries[0], too_large("large.txt", 1));
        assert!(kept.summaries[1..].iter().all(FileDiffSummary::is_kept));
    }

    #[test]
    fn a_hunk_the_text_ends_inside_of_is_kept_as_far_as_it_goes() {
        let kept = keep(&[update("short.rs", "@@ -1,3 +1,3 @@\n a\n-b\n+c")]);

        assert_eq!(kept.summaries, [summary("short.rs", true, 1, 1)]);
        assert_eq!(
            kept.diffs[0].patch,
            "--- a/short.rs\n+++ b/short.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n"
        );
    }

    #[test]
    fn counts_alone_keep_no_patch_and_no_reason() {
        let kept = keep(&[ReportedFileDiff {
            change: FileChange::Delete {
                path: "over.txt".into(),
            },
            body: ReportedDiffBody::Counts {
                added: 0,
                removed: 420,
            },
        }]);

        assert_eq!(kept.summaries, [summary("over.txt", false, 0, 420)]);
        assert_eq!(kept.summaries[0].reason_not_kept(), None);
        assert!(kept.diffs.is_empty());
    }
}
