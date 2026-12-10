//! The caret in a field whose text the shared model holds: what each key does
//! to the text, and where the next one lands, which is the terminal's alone.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::text_layout::TextLayout;

/// An edit to the field that takes what is typed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TextEdit {
    Insert(String),
    DeleteBackward,
    DeleteForward,
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

/// What a key typed into a field does to it, where it does anything.
pub(super) fn text_edit(key: KeyEvent) -> Option<TextEdit> {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL);
    Some(match key.code {
        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => TextEdit::LineStart,
        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => TextEdit::LineEnd,
        KeyCode::Char(character) if plain => TextEdit::Insert(character.to_string()),
        KeyCode::Backspace => TextEdit::DeleteBackward,
        KeyCode::Delete => TextEdit::DeleteForward,
        KeyCode::Left => TextEdit::Left,
        KeyCode::Right => TextEdit::Right,
        KeyCode::Home => TextEdit::LineStart,
        KeyCode::End => TextEdit::LineEnd,
        _ => return None,
    })
}

/// Where the caret stands, and in which of a surface's fields.
#[derive(Clone, Debug)]
pub(super) struct FieldCaret<F> {
    field: Option<F>,
    at: usize,
}

impl<F> Default for FieldCaret<F> {
    fn default() -> Self {
        Self { field: None, at: 0 }
    }
}

impl<F: Copy + Eq> FieldCaret<F> {
    /// Where the caret stands in `text`, the field `field` holds: at its end
    /// where the field was only now come to.
    pub(super) fn within(&self, field: F, text: &str) -> usize {
        if self.field != Some(field) {
            return text.len();
        }
        let mut at = self.at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    /// Edits `text`, the field `field` holds, laid out `width` columns wide.
    /// What it comes to is handed to `set`, which answers how long the text
    /// the model kept of it is: the model makes what is typed plain, so the
    /// caret follows what it kept.
    pub(super) fn edit(
        &mut self,
        field: F,
        text: &str,
        width: u16,
        edit: TextEdit,
        set: impl FnOnce(String) -> usize,
    ) {
        let at = self.within(field, text);
        let before = |at: usize| text[..at].chars().next_back().map_or(0, char::len_utf8);
        let after = |at: usize| text[at..].chars().next().map_or(0, char::len_utf8);
        let line_start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
        let line_end = text[at..]
            .find('\n')
            .map_or(text.len(), |newline| at + newline);
        let at = match edit {
            TextEdit::Insert(inserted) => {
                let mut whole = text.to_owned();
                whole.insert_str(at, &inserted);
                let rest = text.len() - at;
                set(whole).saturating_sub(rest)
            }
            TextEdit::DeleteBackward => {
                let from = at - before(at);
                set(format!("{}{}", &text[..from], &text[at..]));
                from
            }
            TextEdit::DeleteForward => {
                set(format!("{}{}", &text[..at], &text[at + after(at)..]));
                at
            }
            TextEdit::Left => at - before(at),
            TextEdit::Right => at + after(at),
            TextEdit::LineStart => line_start,
            TextEdit::LineEnd => line_end,
            TextEdit::Up | TextEdit::Down => {
                let layout = TextLayout::new(text, width);
                let (row, column) = layout.cursor_position(at);
                let row = if edit == TextEdit::Up {
                    row.checked_sub(1)
                } else {
                    Some(row + 1).filter(|row| *row < layout.row_count())
                };
                row.map_or(at, |row| layout.cursor_target(row, column).offset)
            }
        };
        self.field = Some(field);
        self.at = at;
    }
}
