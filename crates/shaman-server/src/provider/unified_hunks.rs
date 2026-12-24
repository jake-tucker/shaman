//! The hunks of unified diff text taking one text to another, built by the Server itself for a
//! Provider that reports an edit's text before and after and no hunks of its own (ADR-0085): Claude
//! before it writes, and an ACP Provider's `diff` content. Built with three lines of context, as
//! Claude gives its own.

use std::time::Duration;

use similar::{Algorithm, ChangeTag, TextDiff};

/// How long building one file's hunks may search for the smallest diff. Past it the diff is still
/// whole and right, only larger than it need be, so nothing ever waits on it.
const DIFF_DEADLINE: Duration = Duration::from_millis(100);

/// How many lines of context a hunk is given.
const CONTEXT_LINES: usize = 3;

/// The hunks taking `old` to `new`, line by line with three lines of context, a line ending only
/// at a newline, as unified diff text with no header: each range written with its length, as
/// Claude writes its own, and a range of no lines starting at the line before it. `None` where the
/// two do not differ.
pub(super) fn hunks(old: &str, new: &str) -> Option<String> {
    let old = old.split_inclusive('\n').collect::<Vec<_>>();
    let new = new.split_inclusive('\n').collect::<Vec<_>>();
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(DIFF_DEADLINE)
        .diff_slices(&old, &new);
    let mut text = String::new();
    for group in diff.grouped_ops(CONTEXT_LINES) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let old_range = first.old_range().start..last.old_range().end;
        let new_range = first.new_range().start..last.new_range().end;
        text.push_str(&hunk_header(
            old_range.start + 1,
            old_range.len(),
            new_range.start + 1,
            new_range.len(),
        ));
        for op in &group {
            for change in diff.iter_changes(op) {
                text.push(match change.tag() {
                    ChangeTag::Equal => ' ',
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                });
                let line = change.value();
                text.push_str(line);
                if !line.ends_with('\n') {
                    text.push_str("\n\\ No newline at end of file\n");
                }
            }
        }
    }
    (!text.is_empty()).then_some(text)
}

/// A hunk's `@@` line, for a hunk spanning `old_length` lines of the old file from line
/// `old_start` and `new_length` of the new from `new_start`. A range of no lines names the line
/// before it, as unified diff writes one.
pub(super) fn hunk_header(
    old_start: usize,
    old_length: usize,
    new_start: usize,
    new_length: usize,
) -> String {
    let start = |start: usize, length: usize| {
        if length == 0 {
            start.saturating_sub(1)
        } else {
            start
        }
    };
    format!(
        "@@ -{},{old_length} +{},{new_length} @@\n",
        start(old_start, old_length),
        start(new_start, new_length),
    )
}
