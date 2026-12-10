//! What an action's hooks write, kept to be read back.

use std::collections::VecDeque;

use crate::issues::plain;

/// The most lines of what hooks write that are kept.
pub const OUTPUT_LINES: usize = 512;
/// The most bytes of it.
pub const OUTPUT_BYTES: usize = 256 * 1024;

/// Which of its outputs a line of an action's output is from, or that it is
/// said of the action itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputKind {
    /// What the action or a hook is doing, in this Client's words.
    Said,
    /// What went wrong, in this Client's words.
    Failed,
    Stdout,
    Stderr,
}

/// One line of an action's output, safe to draw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputLine {
    pub kind: OutputKind,
    pub text: String,
}

/// The last of what an action's hooks wrote: no more than [`OUTPUT_LINES`]
/// lines and [`OUTPUT_BYTES`] bytes of it, the earliest let go of first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HookOutput {
    lines: VecDeque<OutputLine>,
    bytes: usize,
    let_go: usize,
}

impl HookOutput {
    pub(super) fn push(&mut self, kind: OutputKind, text: &str) {
        let mut text = plain::drawn(&as_a_terminal_leaves(text)).into_owned();
        text.truncate(text.floor_char_boundary(OUTPUT_BYTES));
        self.bytes += text.len();
        self.lines.push_back(OutputLine { kind, text });
        while self.lines.len() > OUTPUT_LINES || self.bytes > OUTPUT_BYTES {
            let Some(gone) = self.lines.pop_front() else {
                return;
            };
            self.bytes -= gone.text.len();
            self.let_go += 1;
        }
    }

    pub fn lines(&self) -> impl ExactSizeIterator<Item = &OutputLine> + DoubleEndedIterator {
        self.lines.iter()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// How many lines before those kept were let go of, by which a reader
    /// part way up it stays on the line they were reading.
    pub fn let_go(&self) -> usize {
        self.let_go
    }
}

/// What a terminal would be left showing of one line a hook wrote: its colours
/// and its other sequences are no text, and what it returned to the line's
/// start to write over is gone.
fn as_a_terminal_leaves(line: &str) -> String {
    let line = line.trim_end_matches('\r');
    let mut rest = line.rsplit('\r').next().unwrap_or_default();
    let mut left = String::with_capacity(rest.len());
    while let Some(at) = rest.find('\u{1b}') {
        left.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        rest = &rest[sequence_length(rest)..];
    }
    left.push_str(rest);
    left
}

/// How many bytes of `text`, which follows an escape, are of the sequence it
/// begins: none of one that never ends, whose words a reader should still see.
fn sequence_length(text: &str) -> usize {
    match text.as_bytes().first() {
        Some(b'[') => text[1..]
            .find(|character| matches!(character, '@'..='~'))
            .map_or(0, |at| at + 2),
        Some(b']') => match (text.find('\u{7}'), text.find("\u{1b}\\")) {
            (Some(bell), Some(end)) if bell < end => bell + 1,
            (Some(bell), None) => bell + 1,
            (_, Some(end)) => end + 2,
            (None, None) => 0,
        },
        Some(b'(' | b')') => text.char_indices().nth(2).map_or(text.len(), |(at, _)| at),
        _ => 0,
    }
}
