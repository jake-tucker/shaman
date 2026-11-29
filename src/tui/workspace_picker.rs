//! The Workspace Picker's terminal half: its row context menu, frame geometry
//! for pointer hits, scroll window, and terminal footer hint. All picker
//! state, filtering, selection and Description editing live in
//! [`shaman_client_model::workspace_picker::WorkspacePicker`].

use std::{cell::RefCell, ops::Range};

use ratatui::layout::Position;
use unicode_width::UnicodeWidthStr;

use crate::protocol::{Outlook, WorkspaceId};
pub(super) use shaman_client_model::workspace_picker::{
    WorkspaceOffer, WorkspacePicker, WorkspacePickerChoice, WorkspacePickerRow,
    WorkspacePickerRowKind, WorkspaceRow,
};

use super::{
    commands::{InvokeOn as _, SemanticCommandId, SemanticInvocation},
    destination::DestinationPurpose,
    list_window::ListWindow,
};

#[derive(Clone, Debug, Default)]
pub(super) struct WorkspacePickerView {
    menu: Option<WorkspacePickerMenu>,
    row_geometry: RefCell<Vec<WorkspacePickerRowGeometry>>,
    menu_geometry: RefCell<Option<WorkspacePickerMenuGeometry>>,
    pub(super) window: ListWindow,
}

#[derive(Clone, Debug)]
struct WorkspacePickerMenu {
    origin: Outlook,
    workspace_id: WorkspaceId,
    items: Vec<WorkspacePickerMenuItem>,
    selected: usize,
    anchor: Position,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorkspacePickerMenuItem {
    ChooseIcon,
    EditDescription,
}

impl WorkspacePickerMenuItem {
    const fn label(self) -> &'static str {
        match self {
            Self::ChooseIcon => "Choose icon",
            Self::EditDescription => "Edit description",
        }
    }

    const fn command(self) -> SemanticCommandId {
        match self {
            Self::ChooseIcon => SemanticCommandId::WorkspaceIconChoose,
            Self::EditDescription => SemanticCommandId::WorkspaceDescriptionEdit,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct WorkspacePickerMenuView {
    pub(super) anchor: Position,
    pub(super) items: Vec<WorkspacePickerMenuEntry>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WorkspacePickerMenuEntry {
    pub(super) label: &'static str,
    pub(super) selected: bool,
}

#[derive(Clone, Debug)]
pub(super) struct WorkspacePickerMenuGeometry {
    pub(super) columns: Range<u16>,
    pub(super) top: u16,
    pub(super) count: u16,
}

#[derive(Clone, Debug)]
struct WorkspacePickerRowGeometry {
    row: u16,
    columns: Range<u16>,
    target: RowTarget,
}

#[derive(Clone, Debug)]
enum RowTarget {
    Browse,
    Workspace {
        origin: Outlook,
        workspace_id: WorkspaceId,
    },
}

impl RowTarget {
    fn offer(&self) -> WorkspaceOffer {
        match self {
            Self::Browse => WorkspaceOffer::Browse,
            Self::Workspace { workspace_id, .. } => WorkspaceOffer::Workspace(workspace_id.clone()),
        }
    }
}

impl WorkspacePickerView {
    pub(super) fn footer_hint(
        picker: &WorkspacePicker,
        reading: bool,
        width: usize,
    ) -> &'static str {
        if reading {
            return "Reading that workspace… · Esc back";
        }
        let moving = picker.purpose().is_some_and(DestinationPurpose::is_move);
        let full = if moving {
            "Enter move · Ctrl+O browse · Ctrl+E describe · Esc back"
        } else {
            "Enter switch · Ctrl+O browse · Ctrl+E describe · Esc close"
        };
        if full.width() <= width {
            full
        } else {
            "Enter · ^O · ^E · Esc"
        }
    }

    pub(super) fn visible_rows(
        &self,
        picker: &WorkspacePicker,
        capacity: usize,
    ) -> Vec<WorkspacePickerRow> {
        let rows = picker.rows();
        let selected = rows.iter().position(|row| row.selected);
        self.window.show(rows, capacity, selected).collect()
    }

    pub(super) fn open_menu_at(&mut self, position: Position, show_icons: bool) {
        self.menu = None;
        let Some((origin, workspace_id)) = self.hit_row(position) else {
            return;
        };
        let items = show_icons
            .then_some(WorkspacePickerMenuItem::ChooseIcon)
            .into_iter()
            .chain([WorkspacePickerMenuItem::EditDescription])
            .collect();
        self.menu = Some(WorkspacePickerMenu {
            origin,
            workspace_id,
            items,
            selected: 0,
            anchor: position,
        });
    }

    pub(super) fn menu_is_open(&self) -> bool {
        self.menu.is_some()
    }

    pub(super) fn close_menu(&mut self) {
        self.menu = None;
    }

    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if let Some(menu) = &mut self.menu {
            renames.apply_origin(&mut menu.origin);
        }
    }

    pub(super) fn forget_origin(&mut self, outlook: &Outlook) {
        if self
            .menu
            .as_ref()
            .is_some_and(|menu| menu.origin == *outlook)
        {
            self.menu = None;
        }
    }

    pub(super) fn menu(&self) -> Option<WorkspacePickerMenuView> {
        self.menu.as_ref().map(|menu| WorkspacePickerMenuView {
            anchor: menu.anchor,
            items: menu
                .items
                .iter()
                .enumerate()
                .map(|(index, item)| WorkspacePickerMenuEntry {
                    label: item.label(),
                    selected: index == menu.selected,
                })
                .collect(),
        })
    }

    pub(super) fn menu_select_previous(&mut self) {
        self.move_menu_selection(-1);
    }

    pub(super) fn menu_select_next(&mut self) {
        self.move_menu_selection(1);
    }

    fn move_menu_selection(&mut self, distance: isize) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        let length = menu.items.len() as isize;
        if length == 0 {
            return;
        }
        menu.selected = (menu.selected as isize + distance).rem_euclid(length) as usize;
    }

    pub(super) fn activate_menu(&self) -> Option<SemanticInvocation> {
        let menu = self.menu.as_ref()?;
        let item = menu.items.get(menu.selected)?;
        Some(
            item.command()
                .on_workspace(menu.origin.clone(), menu.workspace_id.clone()),
        )
    }

    pub(super) fn point_menu_at(&mut self, position: Position) -> bool {
        let before = self.menu.as_ref().map(|menu| menu.selected);
        self.menu_hit(position) && self.menu.as_ref().map(|menu| menu.selected) != before
    }

    pub(super) fn point_at(&mut self, picker: &mut WorkspacePicker, position: Position) -> bool {
        let before = picker.selected().cloned();
        self.row_hit(picker, position) && picker.selected() != before.as_ref()
    }

    pub(super) fn menu_hit(&mut self, position: Position) -> bool {
        let hit = self.menu_geometry.borrow().as_ref().and_then(|geometry| {
            if !geometry.columns.contains(&position.x) {
                return None;
            }
            let offset = position.y.checked_sub(geometry.top)?;
            (offset < geometry.count).then_some(usize::from(offset))
        });
        match (hit, &mut self.menu) {
            (Some(index), Some(menu)) if index < menu.items.len() => {
                menu.selected = index;
                true
            }
            _ => false,
        }
    }

    pub(super) fn record_menu_geometry(&self, geometry: WorkspacePickerMenuGeometry) {
        *self.menu_geometry.borrow_mut() = Some(geometry);
    }

    pub(super) fn forget_frame(&self) {
        self.row_geometry.borrow_mut().clear();
        *self.menu_geometry.borrow_mut() = None;
    }

    pub(super) fn record_row(&self, row: u16, columns: Range<u16>, kind: &WorkspacePickerRowKind) {
        let target = match kind {
            WorkspacePickerRowKind::Browse => RowTarget::Browse,
            WorkspacePickerRowKind::Workspace(workspace) => RowTarget::Workspace {
                origin: workspace.origin.clone(),
                workspace_id: workspace.workspace_id.clone(),
            },
        };
        self.row_geometry
            .borrow_mut()
            .push(WorkspacePickerRowGeometry {
                row,
                columns,
                target,
            });
    }

    pub(super) fn row_hit(&mut self, picker: &mut WorkspacePicker, position: Position) -> bool {
        let Some(offer) = self.target_at(position).map(|target| target.offer()) else {
            return false;
        };
        if !picker.select_offer(offer) {
            return false;
        }
        self.window.hold();
        true
    }

    fn hit_row(&self, position: Position) -> Option<(Outlook, WorkspaceId)> {
        match self.target_at(position)? {
            RowTarget::Browse => None,
            RowTarget::Workspace {
                origin,
                workspace_id,
            } => Some((origin, workspace_id)),
        }
    }

    fn target_at(&self, position: Position) -> Option<RowTarget> {
        self.row_geometry
            .borrow()
            .iter()
            .find(|cell| cell.row == position.y && cell.columns.contains(&position.x))
            .map(|cell| cell.target.clone())
    }
}
