//! The text editor: the surface for a Setting holding several lines of text,
//! which the Setting declares whole as a [`TextSettingChoice`], so the editor
//! never knows which Setting it edits. The settings panel opens it over itself
//! as it does the list editor, and it saves and gives up as that one does:
//! Enter pins the whole text as one mutation, or says why the Setting refuses
//! it, and Esc leaves the Setting as it was. A line breaks on the keys that
//! break one in the composer.
//!
//! The text wraps as the composer's does, through [`TextLayout`], and the
//! caret moves by what is drawn. How long the text is stands against the most
//! it may run to as it is typed; more than that can be written, so that a
//! paste too long is seen whole and cut down, but not saved.

use std::cell::Cell;

use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;

use super::text_layout::{RowDirection, TextLayout};
use crate::{
    protocol::{EffectiveSettings, SettingMutation, settings::TextSettingChoice},
    theme::Theme,
};

/// An open text editor and the draft it holds.
#[derive(Clone, Debug)]
pub(super) struct TextEditor {
    choice: TextSettingChoice,
    text: String,
    /// Where typing lands, in bytes.
    cursor: usize,
    /// Which side of a wrap the caret stands on, where its offset is on both.
    before_wrap: bool,
    /// Why the last save pinned nothing. Cleared by the next edit.
    error: Option<String>,
    /// Why the text has no effect as the Settings stand, where it has none.
    inactive: Option<&'static str>,
    /// How many columns the last frame wrapped the text in, which is what
    /// moving the caret a row moves over.
    width: Cell<u16>,
}

/// The editor's rows as a frame draws them, and where the caret stands among
/// them.
pub(super) struct TextEditorRows {
    pub(super) lines: Vec<Line<'static>>,
    /// The caret's row and column.
    pub(super) caret: (u16, u16),
}

/// Which way the caret moves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaretMove {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

impl TextEditor {
    /// Opens on the text in force, the caret at its end.
    pub(super) fn open(choice: TextSettingChoice, settings: &EffectiveSettings) -> Self {
        let text = choice.seed(settings);
        Self {
            cursor: text.len(),
            before_wrap: false,
            error: None,
            inactive: choice.inactive(settings),
            width: Cell::new(u16::MAX),
            choice,
            text,
        }
    }

    pub(super) fn label(&self) -> &'static str {
        self.choice.label()
    }

    pub(super) fn single_line(&self) -> bool {
        self.choice.single_line()
    }

    /// How long the text is against the most it may be.
    pub(super) fn counter(&self) -> String {
        self.choice.counter(&self.text)
    }

    /// Whether the text is longer than the Setting takes.
    pub(super) fn is_too_long(&self) -> bool {
        self.choice.refusal(&self.text).is_some()
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn inactive(&self) -> Option<&'static str> {
        self.inactive
    }

    /// The rows a frame shows within `height` rows of `width` columns: the
    /// text, windowed to keep the caret in view, or what the empty editor
    /// reads.
    pub(super) fn rows(&self, width: u16, height: u16, theme: &Theme) -> TextEditorRows {
        self.width.set(width);
        if self.text.is_empty() {
            return TextEditorRows {
                lines: vec![Line::styled(self.choice.placeholder(), theme.text.subdued)],
                caret: (0, 0),
            };
        }
        let layout = TextLayout::new(&self.text, width);
        let (row, column) = layout.cursor_position_with_affinity(self.cursor, self.before_wrap);
        let first = row.saturating_sub(height.saturating_sub(1));
        TextEditorRows {
            lines: layout
                .rows()
                .skip(usize::from(first))
                .take(usize::from(height))
                .map(|row| Line::styled(row.text.replace('\t', " "), theme.form_field.text))
                .collect(),
            caret: (row - first, column),
        }
    }

    /// Puts `text` where the caret stands, its lines broken alike whichever
    /// platform wrote them, and the caret after it.
    pub(super) fn insert(&mut self, text: &str) {
        let text = self.choice.clean_input(text);
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.edited();
    }

    pub(super) fn delete_backward(&mut self) {
        if let Some(before) = self.grapheme_before() {
            self.text.drain(before..self.cursor);
            self.cursor = before;
            self.edited();
        }
    }

    pub(super) fn delete_forward(&mut self) {
        if let Some(after) = self.grapheme_after() {
            self.text.drain(self.cursor..after);
            self.edited();
        }
    }

    pub(super) fn step(&mut self, towards: CaretMove) {
        let layout = TextLayout::new(&self.text, self.width.get());
        let mut before_wrap = false;
        let cursor = match towards {
            CaretMove::Left => self.grapheme_before(),
            CaretMove::Right => self.grapheme_after(),
            CaretMove::LineStart => Some(
                self.text[..self.cursor]
                    .rfind('\n')
                    .map_or(0, |newline| newline + 1),
            ),
            CaretMove::LineEnd => Some(
                self.text[self.cursor..]
                    .find('\n')
                    .map_or(self.text.len(), |newline| self.cursor + newline),
            ),
            CaretMove::Up | CaretMove::Down => {
                let column = layout
                    .cursor_position_with_affinity(self.cursor, self.before_wrap)
                    .1;
                let direction = if towards == CaretMove::Up {
                    RowDirection::Previous
                } else {
                    RowDirection::Next
                };
                layout
                    .adjacent_cursor_target(self.cursor, self.before_wrap, column, direction)
                    .map(|target| {
                        before_wrap = target.prefer_previous_row;
                        target.offset
                    })
            }
        };
        if let Some(cursor) = cursor {
            self.cursor = cursor;
            self.before_wrap = before_wrap;
        }
    }

    /// The one mutation pinning the text, or nothing where the Setting
    /// refuses it, which the editor then says why.
    pub(super) fn save(&mut self) -> Option<SettingMutation> {
        match self.choice.accept(&self.text) {
            Ok(mutation) => Some(mutation),
            Err(refusal) => {
                self.error = Some(refusal);
                None
            }
        }
    }

    fn edited(&mut self) {
        self.before_wrap = false;
        self.error = None;
    }

    fn grapheme_before(&self) -> Option<usize> {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map(|(offset, _)| offset)
    }

    fn grapheme_after(&self) -> Option<usize> {
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map(|grapheme| self.cursor + grapheme.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::settings::WRITING_STYLE_INSTRUCTIONS_TEXT;

    fn editor(text: &str) -> TextEditor {
        let mut settings = EffectiveSettings::default();
        settings.source_control.writing_style_instructions = text.to_owned();
        TextEditor::open(WRITING_STYLE_INSTRUCTIONS_TEXT, &settings)
    }

    #[test]
    fn typing_lands_where_the_caret_was_moved_to() {
        let mut editor = editor("one\nthree");
        editor.step(CaretMove::LineStart);
        editor.insert("two\r\n");
        assert_eq!(editor.text, "one\ntwo\nthree");
        editor.step(CaretMove::Up);
        editor.step(CaretMove::Up);
        editor.step(CaretMove::LineEnd);
        editor.delete_backward();
        editor.insert("é");
        assert_eq!(editor.text, "oné\ntwo\nthree");
        editor.step(CaretMove::Left);
        editor.delete_forward();
        assert_eq!(editor.text, "on\ntwo\nthree");
    }

    #[test]
    fn the_caret_stays_in_view_of_a_text_taller_than_the_editor() {
        let editor = editor("a\nb\nc\nd");
        let rows = editor.rows(10, 2, &Theme::system());
        assert_eq!(rows.lines.len(), 2);
        assert_eq!(rows.caret, (1, 1));
    }

    #[test]
    fn a_text_too_long_is_kept_and_not_saved() {
        let mut editor = editor("");
        editor.insert(&"x".repeat(2_001));
        assert!(editor.is_too_long());
        assert_eq!(editor.save(), None);
        assert_eq!(
            editor.error(),
            Some("it may run to 2,000 characters at most")
        );
        editor.delete_backward();
        assert_eq!(editor.error(), None);
        assert!(editor.save().is_some());
    }
}
