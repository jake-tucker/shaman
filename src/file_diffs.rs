//! A File Change's diffs as the Server keeps them (ADR-0085): what a
//! Provider's adapter reports of each file, turned into one unified patch a
//! file under a header the Server writes itself, the lines each added and
//! removed counted beside it, and what is too large left out.
//!
//! Every Provider reports the change in its own form, and each adapter turns
//! that into a [`ReportedFileDiff`]: the hunks it gave, or a created or
//! deleted file's whole text. Everything after that is the same for all of
//! them, here, so a patch reads alike whoever made it and a Client is never
//! left to know a Provider's dialect.

use crate::protocol::{FileChange, FileDiffSummary, FilePatch};

/// The most patch text kept for one file. A file whose patch is longer is
/// not kept, and keeps its counts.
pub(crate) const MAX_FILE_PATCH_BYTES: usize = 256 * 1024;

/// The most patch text kept for one File Change, its files taken in the
/// order they were reported: a file whose patch would carry the File Change
/// past it is not kept, and keeps its counts, while a later, shorter one may
/// still be.
pub(crate) const MAX_FILE_CHANGE_PATCH_BYTES: usize = 1024 * 1024;

/// What a Provider reported of one file of a File Change: which change it
/// was, and what it gave of the change's content.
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
    /// Unified diff text: the hunks, each led by its `@@` line, and whatever
    /// the Provider wrote around them, which is dropped. A hunk runs for as
    /// many lines as its `@@` line counts.
    Hunks(String),
    /// The whole text of a file the change created, or of one it deleted.
    /// An updated file's whole text says nothing of what changed in it, and
    /// gives no diff.
    WholeText(String),
}

/// What the Server keeps of one report of a File Change's diffs: what its
/// Activity says of each file, and the patches it keeps beside it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeptDiffs {
    pub(crate) files: Vec<FileDiffSummary>,
    pub(crate) patches: Vec<FilePatch>,
}

impl KeptDiffs {
    /// Whether the report gave a diff of no file at all, which keeps
    /// nothing in place of what was kept before.
    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// What the Server keeps of `reported`, a Provider's report of a File
/// Change's files in the order it gave them. A file whose report gives no
/// diff, such as an update reported as whole text or hunks that will not
/// read, is left out; one whose patch is too large keeps its counts alone.
pub(crate) fn keep(reported: &[ReportedFileDiff]) -> KeptDiffs {
    let mut kept = KeptDiffs::default();
    let mut total = 0;
    for diff in reported {
        let Some(patch) = Patch::of(diff) else {
            continue;
        };
        let length = patch.text.len();
        let keep = length <= MAX_FILE_PATCH_BYTES && total + length <= MAX_FILE_CHANGE_PATCH_BYTES;
        kept.files.push(FileDiffSummary {
            path: patch.path.clone(),
            kept: keep,
            added: patch.added,
            removed: patch.removed,
        });
        if keep {
            total += length;
            kept.patches.push(FilePatch {
                path: patch.path,
                patch: patch.text,
            });
        }
    }
    kept
}

/// One file's patch, built, with the lines it added and removed.
struct Patch {
    path: std::path::PathBuf,
    text: String,
    added: u32,
    removed: u32,
}

impl Patch {
    fn of(diff: &ReportedFileDiff) -> Option<Self> {
        let (path, old, new) = match &diff.change {
            FileChange::Add { path } => (path, None, Some(path)),
            FileChange::Delete { path } => (path, Some(path), None),
            FileChange::Update { path, moved_to } => {
                (path, Some(path), Some(moved_to.as_ref().unwrap_or(path)))
            }
            FileChange::Unknown => return None,
        };
        let hunks = match (&diff.body, &diff.change) {
            (ReportedDiffBody::Hunks(text), _) => Hunks::read(text)?,
            (ReportedDiffBody::WholeText(text), FileChange::Add { .. }) => Hunks::whole(text, '+'),
            (ReportedDiffBody::WholeText(text), FileChange::Delete { .. }) => {
                Hunks::whole(text, '-')
            }
            (ReportedDiffBody::WholeText(_), _) => return None,
        };
        let side = |prefix: &str, path: Option<&std::path::PathBuf>| match path {
            Some(path) => format!("{prefix}{}", path.to_string_lossy()),
            None => "/dev/null".to_owned(),
        };
        let mut text = format!("--- {}\n+++ {}\n", side("a/", old), side("b/", new));
        text.push_str(&hunks.text);
        Some(Self {
            path: path.clone(),
            text,
            added: hunks.added,
            removed: hunks.removed,
        })
    }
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
    /// `+` for a file created, `-` for one deleted. An empty file is no hunk
    /// at all.
    fn whole(text: &str, sign: char) -> Self {
        let lines = text.split_inclusive('\n').collect::<Vec<_>>();
        let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
        let mut hunks = Self {
            text: String::new(),
            added: 0,
            removed: 0,
        };
        if lines.is_empty() {
            return hunks;
        }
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
        hunks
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

    fn created(path: &str, text: &str) -> ReportedFileDiff {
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
        FileDiffSummary {
            path: path.into(),
            kept,
            added,
            removed,
        }
    }

    fn patch(path: &str, patch: &str) -> FilePatch {
        FilePatch {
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

        assert_eq!(kept.files, [summary("src/lib.rs", true, 3, 2)]);
        assert_eq!(
            kept.patches,
            [patch(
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

        assert_eq!(kept.files, [summary("old.rs", true, 1, 1)]);
        assert_eq!(
            kept.patches[0].patch,
            "--- a/old.rs\n+++ b/new.rs\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn a_created_file_is_all_additions_and_a_deleted_one_all_removals() {
        let kept = keep(&[
            created("README.md", "new line\nsecond\n"),
            deleted("obsolete.txt", "gone"),
            created("empty.txt", ""),
        ]);

        assert_eq!(
            kept.files,
            [
                summary("README.md", true, 2, 0),
                summary("obsolete.txt", true, 0, 1),
                summary("empty.txt", true, 0, 0),
            ]
        );
        assert_eq!(
            kept.patches,
            [
                patch(
                    "README.md",
                    "--- /dev/null\n+++ b/README.md\n@@ -0,0 +1,2 @@\n+new line\n+second\n"
                ),
                patch(
                    "obsolete.txt",
                    "--- a/obsolete.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n\\ No newline at end of file\n"
                ),
                patch("empty.txt", "--- /dev/null\n+++ b/empty.txt\n"),
            ]
        );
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
            kept.patches[0].patch,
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

        assert_eq!(kept.files, [summary("kept.rs", true, 1, 1)]);
        assert_eq!(kept.patches.len(), 1);
        assert!(keep(&[update("prose.rs", "private patch")]).is_empty());
    }

    /// A file's patch is `lines` lines of `width` characters, each added.
    fn created_of(path: &str, lines: usize, width: usize) -> ReportedFileDiff {
        let line = format!("{}\n", "x".repeat(width - 1));
        created(path, &line.repeat(lines))
    }

    #[test]
    fn a_patch_past_the_limit_for_one_file_is_not_kept_and_keeps_its_counts() {
        // 4,096 lines of 64 characters, each with its sign, is past 256 KiB
        // once the header and hunk line are written.
        let kept = keep(&[
            created_of("large.txt", 4_096, 64),
            created("small.txt", "a\n"),
        ]);

        assert_eq!(
            kept.files,
            [
                summary("large.txt", false, 4_096, 0),
                summary("small.txt", true, 1, 0)
            ]
        );
        assert_eq!(
            kept.patches
                .iter()
                .map(|patch| &patch.path)
                .collect::<Vec<_>>(),
            [&PathBuf::from("small.txt")]
        );
        // One a little shorter is kept.
        let kept = keep(&[created_of("large.txt", 4_000, 64)]);
        assert!(kept.files[0].kept);
        assert!(kept.patches[0].patch.len() <= MAX_FILE_PATCH_BYTES);
    }

    #[test]
    fn files_past_the_limit_for_one_file_change_in_their_order_are_not_kept() {
        // Each about 250 KiB: four fit within 1 MiB, the fifth does not, and
        // a short one after it still does.
        let reported = (1..=5)
            .map(|file| created_of(&format!("{file}.txt"), 4_000, 64))
            .chain([created("short.txt", "a\n")])
            .collect::<Vec<_>>();

        let kept = keep(&reported);

        assert_eq!(
            kept.files
                .iter()
                .map(|file| (file.path.to_string_lossy().into_owned(), file.kept))
                .collect::<Vec<_>>(),
            [
                ("1.txt".to_owned(), true),
                ("2.txt".to_owned(), true),
                ("3.txt".to_owned(), true),
                ("4.txt".to_owned(), true),
                ("5.txt".to_owned(), false),
                ("short.txt".to_owned(), true),
            ]
        );
        assert_eq!(
            kept.files[4].added, 4_000,
            "a file not kept keeps its counts"
        );
        let total = kept
            .patches
            .iter()
            .map(|patch| patch.patch.len())
            .sum::<usize>();
        assert!(total <= MAX_FILE_CHANGE_PATCH_BYTES, "{total}");
    }

    #[test]
    fn a_hunk_the_text_ends_inside_of_is_kept_as_far_as_it_goes() {
        let kept = keep(&[update("short.rs", "@@ -1,3 +1,3 @@\n a\n-b\n+c")]);

        assert_eq!(kept.files, [summary("short.rs", true, 1, 1)]);
        assert_eq!(
            kept.patches[0].patch,
            "--- a/short.rs\n+++ b/short.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n"
        );
    }
}
