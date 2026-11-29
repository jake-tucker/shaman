//! The Worktree Selector's terminal half: its scroll window and drawn row
//! pointer targets. All selector state, row rules and removal preview logic
//! live in [`shaman_client_model::worktree_picker::WorktreePicker`].

use ratatui::layout::Position;

pub(super) use shaman_client_model::worktree_picker::{
    CheckoutRemovalId, CheckoutRemovalReading, WorktreeChoice, WorktreePicker, WorktreePickerRow,
    WorktreeRemovalAsk,
};

use super::{list_window::ListWindow, pointer_targets::PointerTargets};

#[derive(Clone, Debug, Default)]
pub(super) struct WorktreePickerView {
    pub(super) window: ListWindow,
    pub(super) targets: PointerTargets<usize>,
}

impl WorktreePickerView {
    pub(super) fn point_at(&mut self, picker: &mut WorktreePicker, position: Position) -> bool {
        match self.targets.at(position) {
            Some(index) if index != picker.selected => {
                picker.selected = index;
                self.window.hold();
                true
            }
            _ => false,
        }
    }
}
