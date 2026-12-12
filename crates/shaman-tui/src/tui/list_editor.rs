//! The list editor: the surface for a Setting holding a list of strings,
//! which the Setting declares whole as a [`TextListSettingChoice`], so the
//! editor never knows which Setting it edits. The settings panel opens it over
//! itself, and Onboarding's Workspace Roots step draws it within the step.
//!
//! Its rows are the list's entries, with one more beneath them to add an entry
//! at, and the focused row is the one typing lands on, as each line of a text
//! is. Every edit — a row added, edited or removed — is a draft until saving
//! hands the whole list to the Setting, which makes it one mutation or names
//! the first entry it refuses. A row the reader emptied is no entry at all, so
//! clearing a row and removing it come to the same list.
//!
//! A list whose entries name directories on the Server is also edited by
//! browsing: a directory chosen in the Directory Browser stands in the focused
//! entry's place, or, chosen from the row past the last entry, is added there.
//!
//! A form editing a list as one part of a draft of its own — the manual ACP
//! form's arguments and environment — opens the editor on that list alone,
//! with no Setting behind it: it reads the entries back when it saves the
//! whole draft, and says which entry it refuses through the editor.

use ratatui::{layout::Position, text::Line};
use unicode_width::UnicodeWidthStr;

use crate::{
    protocol::{EffectiveSettings, SettingMutation, settings::TextListSettingChoice},
    theme::Theme,
};

use super::{
    list_window::ListWindow,
    pointer_targets::PointerTargets,
    slots::{truncate_from_left_to_width, truncate_to_width},
};

/// An open list editor and the draft it holds. Its `Debug` tells how many
/// entries the draft holds and never what they say, since a form's list may
/// be an environment whose values are secrets (ADR-0043).
#[derive(Clone)]
pub(super) struct ListEditor {
    source: ListSource,
    entries: Vec<String>,
    /// The row typing lands on: an entry, or the row past the last of them,
    /// where a new entry is added.
    focus: usize,
    /// Why the last save pinned nothing. Cleared by the next edit or move, so
    /// a complaint never outlives the attempt that earned it.
    error: Option<String>,
    window: ListWindow,
    /// Where the last frame drew each row, by its place.
    targets: PointerTargets<usize>,
}

/// The editor as a frame draws it.
#[derive(Clone, Copy, Debug)]
pub(super) struct ListEditorView<'a> {
    pub(super) label: &'static str,
    /// What the row a new entry is added at reads before anything is typed.
    pub(super) placeholder: &'static str,
    /// Whether each entry names a directory, which the Directory Browser
    /// may choose.
    pub(super) names_directories: bool,
    pub(super) entries: &'a [String],
    /// The focused row, where `entries.len()` is the row a new entry is added
    /// at.
    pub(super) focus: usize,
    /// Whether the focused row is marked so: not while focus stands on a row
    /// of whatever draws the editor beneath its own.
    pub(super) marked: bool,
    pub(super) error: Option<&'a str>,
    pub(super) window: &'a ListWindow,
    /// Where a frame drew each row, by its place, for a host that records it.
    pub(super) targets: &'a PointerTargets<usize>,
}

impl std::fmt::Debug for ListEditor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ListEditor")
            .field("source", &self.source)
            .field("entries", &self.entries.len())
            .field("focus", &self.focus)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// What a list editor edits: a Setting holding a list, or a list that is one
/// part of a form's draft.
#[derive(Clone, Copy, Debug)]
enum ListSource {
    Setting(TextListSettingChoice),
    Draft {
        label: &'static str,
        placeholder: &'static str,
    },
}

impl ListEditorView<'_> {
    /// The editor as drawn while focus stands on a row beneath its own: none
    /// of its rows is marked, and the window keeps to the foot of them.
    pub(super) fn without_focus(self) -> Self {
        Self {
            focus: self.entries.len(),
            marked: false,
            ..self
        }
    }

    /// The rows the window shows within `capacity` lines of `width` columns:
    /// each entry, and the row a new entry is added at, the focused one
    /// marked and cut from its start so the end being typed stays in view.
    pub(super) fn rows(&self, width: usize, capacity: usize, theme: &Theme) -> Vec<Line<'static>> {
        self.shown_rows(width, capacity, theme).1
    }

    /// [`Self::rows`], beside the place of the first row shown.
    pub(super) fn shown_rows(
        &self,
        width: usize,
        capacity: usize,
        theme: &Theme,
    ) -> (usize, Vec<Line<'static>>) {
        let shown = self
            .window
            .settle_rows(self.entries.len() + 1, capacity, Some(self.focus));
        let first = shown.start;
        let lines = shown
            .map(|index| {
                let focused = self.marked && index == self.focus;
                let marker = if focused { "› " } else { "  " };
                let text_width = width.saturating_sub(marker.width());
                let (text, style) = match self.entries.get(index) {
                    Some(entry) if focused => (
                        truncate_from_left_to_width(entry, text_width),
                        theme.selection.focused,
                    ),
                    Some(entry) => (truncate_to_width(entry, text_width), theme.form_field.text),
                    None if focused => (self.placeholder.to_owned(), theme.selection.focused),
                    None => (self.placeholder.to_owned(), theme.text.subdued),
                };
                Line::styled(format!("{marker}{text}"), style)
            })
            .collect();
        (first, lines)
    }
}

impl ListEditor {
    /// Opens on the entries in force, focused on the first row.
    pub(super) fn open(choice: TextListSettingChoice, settings: &EffectiveSettings) -> Self {
        let window = ListWindow::default();
        window.open();
        Self {
            source: ListSource::Setting(choice),
            entries: choice.seed(settings),
            focus: 0,
            error: None,
            window,
            targets: PointerTargets::default(),
        }
    }

    /// Opens on `entries`, one part of a form's draft that no Setting holds,
    /// focused on the first row.
    pub(super) fn draft(
        label: &'static str,
        placeholder: &'static str,
        entries: Vec<String>,
    ) -> Self {
        let window = ListWindow::default();
        window.open();
        Self {
            source: ListSource::Draft { label, placeholder },
            entries,
            focus: 0,
            error: None,
            window,
            targets: PointerTargets::default(),
        }
    }

    /// The entries the draft holds, a row emptied among them.
    pub(super) fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Moves focus onto the entry at `row` and says why it is refused, as a
    /// form judging the whole draft does.
    pub(super) fn refuse(&mut self, row: usize, reason: String) {
        self.focus = row.min(self.entries.len());
        self.window.reveal();
        self.error = Some(reason);
    }

    /// Says why the draft was not saved, of no one entry, focus staying
    /// where it is.
    pub(super) fn report(&mut self, reason: String) {
        self.error = Some(reason);
    }

    /// Takes away whatever was said of the draft.
    pub(super) fn clear_error(&mut self) {
        self.error = None;
    }

    /// Takes the entries in force as the draft once more, for a draft no one
    /// has edited that follows what the Setting holds; focus stays on its
    /// row where the list still reaches it.
    pub(super) fn follow(&mut self, settings: &EffectiveSettings) {
        let ListSource::Setting(choice) = self.source else {
            return;
        };
        self.entries = choice.seed(settings);
        self.focus = self.focus.min(self.entries.len());
        self.error = None;
    }

    pub(super) fn view(&self) -> ListEditorView<'_> {
        let (label, placeholder) = match self.source {
            ListSource::Setting(choice) => (choice.label(), choice.placeholder()),
            ListSource::Draft { label, placeholder } => (label, placeholder),
        };
        ListEditorView {
            label,
            placeholder,
            names_directories: self.names_directories(),
            entries: &self.entries,
            focus: self.focus,
            marked: true,
            error: self.error.as_deref(),
            window: &self.window,
            targets: &self.targets,
        }
    }

    /// Moves focus onto the row drawn under the pointer, which is where
    /// typing lands next, answering whether it moved. What was pointed at is
    /// in view already, so the window holds.
    pub(super) fn point_at(&mut self, position: Position) -> bool {
        match self.targets.at(position) {
            Some(index) if index != self.focus && index < self.rows() => {
                self.error = None;
                self.focus = index;
                self.window.hold();
                true
            }
            _ => false,
        }
    }

    /// Whether each entry names a directory, which the Directory Browser
    /// may choose.
    pub(super) fn names_directories(&self) -> bool {
        match self.source {
            ListSource::Setting(choice) => choice.names_directories(),
            ListSource::Draft { .. } => false,
        }
    }

    /// Puts the directory the reader chose in the Directory Browser in the
    /// focused entry's place, or, where focus stands on the row past the last
    /// entry, adds it there, which opens a new row to add at beneath it as
    /// typing does. Either way focus stays on the directory chosen.
    pub(super) fn choose_directory(&mut self, directory: String) {
        self.error = None;
        match self.entries.get_mut(self.focus) {
            Some(entry) => *entry = directory,
            None => self.entries.push(directory),
        }
        self.window.reveal();
    }

    /// Whether focus stands on the first row.
    pub(super) fn focuses_first(&self) -> bool {
        self.focus == 0
    }

    /// Whether focus stands on the row past the last entry, where a new one
    /// is added.
    pub(super) fn focuses_addition(&self) -> bool {
        self.focus == self.entries.len()
    }

    /// Moves focus to the first row.
    pub(super) fn focus_first(&mut self) {
        self.move_focus(self.rows() - self.focus);
    }

    /// Moves focus to the row past the last entry, where a new one is added.
    pub(super) fn focus_addition(&mut self) {
        self.move_focus(self.entries.len() + self.rows() - self.focus);
    }

    pub(super) fn select_previous(&mut self) {
        self.move_focus(self.rows() - 1);
    }

    pub(super) fn select_next(&mut self) {
        self.move_focus(1);
    }

    /// Adds `text` to the end of the focused row. Typed on the row past the
    /// last entry, it makes that row an entry, and a new row to add at opens
    /// beneath it. A line break or any other control character is no part of
    /// an entry, so a pasted line lands as the text it holds.
    pub(super) fn insert(&mut self, text: &str) {
        let text = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if text.is_empty() {
            return;
        }
        self.error = None;
        match self.entries.get_mut(self.focus) {
            Some(entry) => entry.push_str(&text),
            None => self.entries.push(text),
        }
    }

    /// Takes the last character off the focused entry.
    pub(super) fn delete_backward(&mut self) {
        if let Some(entry) = self.entries.get_mut(self.focus) {
            entry.pop();
            self.error = None;
        }
    }

    /// Removes the focused entry, leaving focus on the row that took its
    /// place.
    pub(super) fn remove(&mut self) {
        if self.focus < self.entries.len() {
            self.entries.remove(self.focus);
            self.error = None;
        }
    }

    /// Whether the draft holds just the entries `settings` hold, so saving
    /// it would change nothing.
    pub(super) fn holds(&self, settings: &EffectiveSettings) -> bool {
        let ListSource::Setting(choice) = self.source else {
            return false;
        };
        self.entries
            .iter()
            .filter(|entry| !entry.is_empty())
            .eq(choice.seed(settings).iter())
    }

    /// The one mutation pinning every entry the draft holds, or nothing where
    /// the Setting refuses one of them — in which case focus moves to that
    /// entry and the editor says why. A form's list is saved with the form.
    pub(super) fn save(&mut self) -> Option<SettingMutation> {
        let ListSource::Setting(choice) = self.source else {
            return None;
        };
        let kept = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_empty())
            .collect::<Vec<_>>();
        let list = kept.iter().map(|(_, entry)| (*entry).clone()).collect();
        match choice.accept(list) {
            Ok(mutation) => Some(mutation),
            Err(refused) => {
                self.focus = kept[refused.index].0;
                self.window.reveal();
                self.error = Some(refused.reason);
                None
            }
        }
    }

    /// Every row: each entry, and the one a new entry is added at.
    fn rows(&self) -> usize {
        self.entries.len() + 1
    }

    /// Moves focus `distance` rows on, wrapping at either end so neither is a
    /// dead end.
    fn move_focus(&mut self, distance: usize) {
        self.error = None;
        self.focus = (self.focus + distance) % self.rows();
        self.window.reveal();
    }
}
