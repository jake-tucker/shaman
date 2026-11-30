//! The Icon Picker's shared state: a searchable two-group grid over the Icon
//! Catalog (`shaman_icons`), choosing an Icon for one Session or one Workspace
//! (spec E17, ADR-0084).
//!
//! A Remote's Icon is not chosen in the desktop app, so [`IconPickerTarget`]
//! represents only a Session or a Workspace.

use shaman_icons::{IconEntry, IconGroup};
use shaman_protocol::{Outlook, SessionReference, WorkspaceId};

use crate::remotes::RemoteRenames;

/// What an Icon Picker is choosing an Icon for: one Session or one Workspace,
/// held by Origin and identity so a listing moving behind the picker can never
/// retarget the choice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IconPickerTarget {
    Session(SessionReference),
    Workspace {
        origin: Outlook,
        workspace_id: WorkspaceId,
    },
}

impl IconPickerTarget {
    /// The Origin whose Server stores this target's Icon.
    pub fn origin(&self) -> &Outlook {
        match self {
            Self::Session(session) => &session.origin,
            Self::Workspace { origin, .. } => origin,
        }
    }
}

/// One group of the Icon Catalog (`Subject` or `Technology`) chunked into grid
/// rows of at most `columns` entries.
#[derive(Clone, Debug)]
pub struct IconGroupSection {
    pub group: IconGroup,
    pub rows: Vec<Vec<&'static IconEntry>>,
}

/// Shared state machine for the Icon Picker.
#[derive(Clone, Debug, Default)]
pub struct IconPicker {
    target: Option<IconPickerTarget>,
    query: String,
    selected: Option<&'static str>,
}

impl IconPicker {
    /// Opens the picker for `target`, clearing any previous query and focusing
    /// the first entry of the Icon Catalog.
    pub fn open(&mut self, target: IconPickerTarget) {
        self.target = Some(target);
        self.query.clear();
        self.focus_first();
    }

    pub fn close(&mut self) {
        self.target = None;
        self.query.clear();
        self.selected = None;
    }

    pub fn is_open(&self) -> bool {
        self.target.is_some()
    }

    pub fn target(&self) -> Option<&IconPickerTarget> {
        self.target.as_ref()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Replaces the search query and refocuses the first surviving Catalog
    /// entry so keyboard focus never hangs on an entry filtered out.
    pub fn set_query(&mut self, query: &str) {
        if self.query != query {
            query.clone_into(&mut self.query);
            self.focus_first();
        }
    }

    /// Moves focus directly to the Catalog entry named `name` (used on pointer
    /// hover or press).
    pub fn focus(&mut self, name: &'static str) {
        self.selected = Some(name);
    }

    /// The Catalog entry currently focused, or `None` when the search query
    /// matches nothing.
    pub fn focused_entry(&self) -> Option<&'static IconEntry> {
        let offered = self.offered();
        self.selected_index(&offered).map(|index| offered[index])
    }

    /// The focused Catalog entry alongside the matching entries grouped into
    /// `Subject` then `Technology`, each chunked into rows of `columns.max(1)`
    /// cells, computed in a single search pass. Empty groups are omitted.
    pub fn view_grid(&self, columns: usize) -> (Option<&'static IconEntry>, Vec<IconGroupSection>) {
        let offered = self.offered();
        let focused = self.selected_index(&offered).map(|index| offered[index]);
        (focused, Self::group_entries(&offered, columns))
    }

    /// The matching Catalog entries grouped into `Subject` then `Technology`,
    /// each chunked into rows of `columns.max(1)` cells. Empty groups are
    /// omitted.
    pub fn grouped_sections(&self, columns: usize) -> Vec<IconGroupSection> {
        let offered = self.offered();
        Self::group_entries(&offered, columns)
    }

    fn group_entries(offered: &[&'static IconEntry], columns: usize) -> Vec<IconGroupSection> {
        let columns = columns.max(1);
        let mut sections: Vec<IconGroupSection> = Vec::new();
        for &entry in offered {
            let needs_section = sections
                .last()
                .is_none_or(|section| section.group != entry.group);
            if needs_section {
                sections.push(IconGroupSection {
                    group: entry.group,
                    rows: Vec::new(),
                });
            }
            let section = sections.last_mut().expect("section present");
            let needs_row = section.rows.last().is_none_or(|row| row.len() >= columns);
            if needs_row {
                section.rows.push(Vec::new());
            }
            section.rows.last_mut().expect("row present").push(entry);
        }
        sections
    }

    /// Moves focus one cell left, clamping at the start.
    pub fn move_left(&mut self) {
        self.move_horizontal(-1);
    }

    /// Moves focus one cell right, clamping at the end.
    pub fn move_right(&mut self) {
        self.move_horizontal(1);
    }

    /// Moves focus one row up in a grid of `columns` columns, preserving the
    /// column (clamped to the destination row's length across group boundaries).
    pub fn move_up(&mut self, columns: usize) {
        self.move_vertical(columns, -1);
    }

    /// Moves focus one row down in a grid of `columns` columns.
    pub fn move_down(&mut self, columns: usize) {
        self.move_vertical(columns, 1);
    }

    /// Pages focus up by `rows` grid rows.
    pub fn page_up(&mut self, columns: usize, rows: usize) {
        self.move_vertical(columns, -(rows.max(1) as isize));
    }

    /// Pages focus down by `rows` grid rows.
    pub fn page_down(&mut self, columns: usize, rows: usize) {
        self.move_vertical(columns, rows.max(1) as isize);
    }

    /// Re-keys the picker's target in one atomic pass when Remotes are renamed.
    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        match &mut self.target {
            Some(IconPickerTarget::Session(session)) => {
                renames.apply_reference(session);
            }
            Some(IconPickerTarget::Workspace { origin, .. }) => {
                renames.apply_origin(origin);
            }
            None => {}
        }
    }

    fn offered(&self) -> Vec<&'static IconEntry> {
        shaman_icons::search(&self.query)
    }

    fn selected_index(&self, offered: &[&'static IconEntry]) -> Option<usize> {
        self.selected
            .and_then(|name| offered.iter().position(|entry| entry.name == name))
    }

    fn focus_first(&mut self) {
        self.selected = self.offered().first().map(|entry| entry.name);
    }

    fn move_horizontal(&mut self, delta: isize) {
        let offered = self.offered();
        if offered.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected_index(&offered).unwrap_or(0) as isize;
        let last = offered.len().saturating_sub(1) as isize;
        let next = (current + delta).clamp(0, last) as usize;
        self.selected = Some(offered[next].name);
    }

    fn move_vertical(&mut self, columns: usize, delta_rows: isize) {
        let sections = self.grouped_sections(columns);
        let rows: Vec<&Vec<&'static IconEntry>> = sections
            .iter()
            .flat_map(|section| section.rows.iter())
            .collect();
        if rows.is_empty() {
            self.selected = None;
            return;
        }
        let (row_idx, col_idx) = self
            .selected
            .and_then(|name| {
                rows.iter().enumerate().find_map(|(r, row)| {
                    row.iter()
                        .position(|entry| entry.name == name)
                        .map(|c| (r, c))
                })
            })
            .unwrap_or((0, 0));
        let last_row = rows.len().saturating_sub(1) as isize;
        let next_row = (row_idx as isize + delta_rows).clamp(0, last_row) as usize;
        let target_row = rows[next_row];
        let next_col = col_idx.min(target_row.len().saturating_sub(1));
        self.selected = Some(target_row[next_col].name);
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::SessionId;

    use super::*;

    fn target() -> IconPickerTarget {
        IconPickerTarget::Session(SessionReference::new(Outlook::Local, SessionId::new()))
    }

    #[test]
    fn opening_focuses_first_entry_and_groups_into_subject_then_technology() {
        let mut picker = IconPicker::default();
        picker.open(target());
        assert!(picker.is_open());
        assert_eq!(
            picker.focused_entry().map(|entry| entry.name),
            shaman_icons::entries().first().map(|entry| entry.name)
        );
        let sections = picker.grouped_sections(12);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].group, IconGroup::Subject);
        assert_eq!(sections[1].group, IconGroup::Technology);
        let total: usize = sections
            .iter()
            .flat_map(|s| s.rows.iter())
            .map(Vec::len)
            .sum();
        assert_eq!(total, shaman_icons::entries().len());
    }

    #[test]
    fn searching_narrows_and_refocuses_first_match() {
        let mut picker = IconPicker::default();
        picker.open(target());
        picker.set_query("rust");
        assert_eq!(
            picker.focused_entry().map(|entry| entry.name),
            Some("dev-rust")
        );
        picker.set_query("no-such-icon-xyz");
        assert!(picker.focused_entry().is_none());
        assert!(picker.grouped_sections(12).is_empty());
    }

    #[test]
    fn grid_navigation_steps_horizontally_and_vertically_across_group_boundaries() {
        let mut picker = IconPicker::default();
        picker.open(target());
        picker.move_left();
        assert_eq!(
            picker.focused_entry().map(|entry| entry.name),
            shaman_icons::entries().first().map(|entry| entry.name)
        );
        picker.move_right();
        assert_eq!(
            picker.focused_entry().map(|entry| entry.name),
            shaman_icons::entries().get(1).map(|entry| entry.name)
        );
        picker.move_down(12);
        assert_eq!(
            picker.focused_entry().map(|entry| entry.name),
            shaman_icons::entries().get(13).map(|entry| entry.name)
        );
        picker.move_up(12);
        assert_eq!(
            picker.focused_entry().map(|entry| entry.name),
            shaman_icons::entries().get(1).map(|entry| entry.name)
        );
    }
}
