//! The Directory Browser's terminal half: its scroll window, frame geometry
//! for pointer hits, and double-press tracking. All tree state, path field
//! rules and listing requests live in
//! [`shaman_client_model::directory_browser::DirectoryBrowser`].

use std::{cell::RefCell, ops::Range};

use ratatui::layout::{Position, Rect};

pub use shaman_client_model::directory_browser::DirectoryListingId;
pub(super) use shaman_client_model::directory_browser::{
    DirectoryBrowser, DirectoryBrowserProvenance, DirectoryBrowserRow, DirectoryBrowserRowKind,
    DirectoryListingAsk, RowKey,
};

use super::{
    commands::SemanticCommandId,
    list_window::{ListWindow, WindowEntry, furthest_opening},
    state::ScrollDirection,
};

#[derive(Clone, Debug, Default)]
pub(super) struct DirectoryBrowserView {
    pressed: Option<PressedRow>,
    drawn: RefCell<DrawnBrowser>,
    pub(super) window: ListWindow,
}

#[derive(Clone, Debug, Default)]
struct DrawnBrowser {
    area: Option<Rect>,
    rows: Vec<DrawnRow>,
}

#[derive(Clone, Debug)]
struct DrawnRow {
    line: u16,
    columns: Range<u16>,
    key: RowKey,
}

impl DrawnRow {
    fn contains(&self, position: Position) -> bool {
        self.line == position.y && self.columns.contains(&position.x)
    }
}

#[derive(Clone, Debug)]
struct PressedRow {
    row: DrawnRow,
    rerooted: bool,
}

impl DirectoryBrowserView {
    pub(super) fn clear_pressed(&mut self) {
        self.pressed = None;
    }

    pub(super) fn note_rerooted(&mut self, before: &RowKey, after: &RowKey) {
        if let Some(pressed) = self
            .pressed
            .as_mut()
            .filter(|pressed| &pressed.row.key == before)
        {
            pressed.row.key = after.clone();
            pressed.rerooted = true;
        }
    }

    pub(super) fn visible_rows(
        &self,
        browser: &DirectoryBrowser,
        capacity: usize,
    ) -> Vec<DirectoryBrowserRow> {
        let rows = browser.rows();
        let entries = window_entries(&rows);
        let focus = rows.iter().position(|row| {
            matches!(
                &row.kind,
                DirectoryBrowserRowKind::Directory { focused: true, .. }
            )
        });
        let shown = self.window.settle(&entries, capacity, focus);
        rows.into_iter()
            .skip(shown.start)
            .take(shown.len())
            .collect()
    }

    pub(super) fn forget_frame(&self) {
        self.drawn.take();
    }

    pub(super) fn record_area(&self, area: Rect) {
        self.drawn.borrow_mut().area = Some(area);
    }

    pub(super) fn record_row(&self, line: u16, columns: Range<u16>, key: RowKey) {
        self.drawn
            .borrow_mut()
            .rows
            .push(DrawnRow { line, columns, key });
    }

    pub(super) fn point_at(&mut self, browser: &mut DirectoryBrowser, position: Position) -> bool {
        if !browser.is_open() {
            return false;
        }
        let directories = browser.directories();
        let row = self
            .drawn
            .borrow()
            .rows
            .iter()
            .find(|row| row.contains(position))
            .map(|row| row.key.clone())
            .filter(|key| directories.contains(key));
        if let Some(key) = row
            && browser.focus_row(key)
        {
            self.window.hold();
            true
        } else {
            false
        }
    }

    pub(super) fn press_at(
        &mut self,
        browser: &mut DirectoryBrowser,
        position: Position,
        repeats: bool,
    ) -> Option<SemanticCommandId> {
        if !browser.is_open() {
            return None;
        }
        let last = self.pressed.take();
        let directories = browser.directories();
        let in_tree = |row: &DrawnRow| directories.contains(&row.key);
        let row = last
            .as_ref()
            .filter(|last| repeats && last.rerooted && last.row.contains(position))
            .map(|last| last.row.clone())
            .filter(in_tree)
            .or_else(|| {
                self.drawn
                    .borrow()
                    .rows
                    .iter()
                    .find(|row| row.contains(position))
                    .cloned()
                    .filter(in_tree)
            })?;
        let command = if repeats && last.is_some_and(|last| last.row.key == row.key) {
            SemanticCommandId::DirectoryBrowserChoose
        } else {
            SemanticCommandId::DirectoryBrowserRowToggle
        };
        browser.focus_row(row.key.clone());
        self.pressed = Some(PressedRow {
            row,
            rerooted: false,
        });
        self.window.hold();
        Some(command)
    }

    pub(super) fn wheel_at(
        &mut self,
        browser: &DirectoryBrowser,
        position: Position,
        direction: ScrollDirection,
        lines: usize,
    ) -> bool {
        if !browser.is_open()
            || !self
                .drawn
                .borrow()
                .area
                .is_some_and(|area| area.contains(position))
        {
            return false;
        }
        let furthest = furthest_opening(&window_entries(&browser.rows()), self.window.capacity());
        let first = self.window.first();
        let moved = match direction {
            ScrollDirection::Up => first.saturating_sub(lines),
            ScrollDirection::Down => first.saturating_add(lines).min(furthest),
        };
        if moved != first {
            self.window.scroll_to(moved);
        }
        true
    }
}

fn window_entries(rows: &[DirectoryBrowserRow]) -> Vec<WindowEntry> {
    rows.iter()
        .map(|row| {
            if row.kind.is_directory() {
                WindowEntry::ROW
            } else {
                WindowEntry::passive(1)
            }
        })
        .collect()
}
