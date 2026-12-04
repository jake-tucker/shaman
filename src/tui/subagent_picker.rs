//! The Subagent Picker: the list a reader docks over the composer to browse
//! the open Session's working Subagents, drawn as the tree they spawned in.
//!
//! The picker owns no listing of its own: its entries are the shared model's
//! Subagent Picker rows, read live from the open Session's tree — on
//! whichever Server each Subagent lives — or, until that tree is in hand,
//! from the open Session's snapshot, so a Subagent spawning or settling moves
//! the picker the moment either stream says so. All the picker holds is that
//! it is open, the entry the reader is on, and the geometry the frame in force
//! drew so the pointer can answer a row.

use std::cell::RefCell;
use std::ops::Range;

use ratatui::layout::Position;
use shaman_client_model::subagent_picker::SubagentPicker as PickerState;

use crate::protocol::SessionReference;

use super::list_window::ListWindow;

#[derive(Clone, Debug, Default)]
pub(super) struct SubagentPicker {
    state: PickerState,
    /// Where the frame in force drew each entry, recorded at draw time and
    /// resolved against a press, so the pointer answers the rows the reader
    /// can see rather than the entries the state would draw next.
    geometry: RefCell<Vec<SubagentPickerSpan>>,
    window: ListWindow,
}

#[derive(Clone, Debug)]
struct SubagentPickerSpan {
    row: u16,
    columns: Range<u16>,
    session: SessionReference,
}

impl SubagentPicker {
    /// Opens over the working Subagents on offer, standing on the first. With
    /// nothing to browse the picker stays closed, which is what keeps the key
    /// that asks for it inert.
    pub(super) fn open_over(&mut self, working: &[SessionReference]) {
        if self.state.open_over(working) {
            self.window.open();
        }
    }

    pub(super) fn close(&mut self) {
        self.state.close();
    }

    pub(super) fn is_open(&self) -> bool {
        self.state.is_open()
    }

    pub(super) fn selected(&self) -> Option<&SessionReference> {
        self.state.selected()
    }

    /// Re-keys the selected Subagent entry in one atomic pass when Remotes are
    /// renamed.
    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        self.state.rename_origins(renames);
    }

    /// Keeps the picker true to the working Subagents still on offer: the
    /// selection moves off an entry that settled, and a picker with nothing
    /// left to browse closes rather than standing over nothing.
    pub(super) fn reconcile(&mut self, working: &[SessionReference]) {
        self.state.reconcile(working);
    }

    pub(super) fn move_selection(&mut self, working: &[SessionReference], distance: isize) {
        if self.state.move_selection(working, distance) {
            self.window.reveal();
        }
    }

    /// The window over the working Subagents as the frame draws them.
    pub(super) fn window(&self) -> &ListWindow {
        &self.window
    }

    /// Gives up the last frame's geometry, called as every frame begins, so a
    /// press resolves only against rows actually on screen.
    pub(super) fn forget_frame(&self) {
        self.geometry.borrow_mut().clear();
    }

    /// Records where the frame in force drew one entry's row.
    pub(super) fn record_row(&self, row: u16, columns: Range<u16>, session: SessionReference) {
        self.geometry.borrow_mut().push(SubagentPickerSpan {
            row,
            columns,
            session,
        });
    }

    /// Moves the reader onto the row drawn under the pointer, as the arrows
    /// would, answering whether they moved. What was pointed at is in view
    /// already, so the window holds.
    pub(super) fn point_at(&mut self, position: Position) -> bool {
        if let Some(session) = self.hit(position)
            && self.state.select(session)
        {
            self.window.hold();
            true
        } else {
            false
        }
    }

    /// The Subagent whose row the reader pressed, or `None` for a press
    /// outside every row — which is how a reader puts the picker away.
    pub(super) fn hit(&self, position: Position) -> Option<SessionReference> {
        self.geometry
            .borrow()
            .iter()
            .find(|span| span.row == position.y && span.columns.contains(&position.x))
            .map(|span| span.session.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Outlook, SessionId};

    fn entry() -> SessionReference {
        SessionReference::new(Outlook::Local, SessionId::new())
    }

    #[test]
    fn opening_over_nothing_stays_closed() {
        let mut picker = SubagentPicker::default();
        picker.open_over(&[]);
        assert!(!picker.is_open());
        assert_eq!(picker.selected(), None);
    }

    #[test]
    fn opening_stands_on_the_first_entry() {
        let working = [entry(), entry()];
        let mut picker = SubagentPicker::default();
        picker.open_over(&working);
        assert!(picker.is_open());
        assert_eq!(picker.selected(), Some(&working[0]));
    }

    #[test]
    fn the_selection_wraps_both_ways() {
        let working = [entry(), entry(), entry()];
        let mut picker = SubagentPicker::default();
        picker.open_over(&working);
        picker.move_selection(&working, -1);
        assert_eq!(picker.selected(), Some(&working[2]));
        picker.move_selection(&working, 1);
        assert_eq!(picker.selected(), Some(&working[0]));
    }

    #[test]
    fn reconciling_moves_off_a_settled_entry_and_closes_over_nothing() {
        let working = [entry(), entry()];
        let mut picker = SubagentPicker::default();
        picker.open_over(&working);
        picker.move_selection(&working, 1);
        picker.reconcile(&working[..1]);
        assert_eq!(picker.selected(), Some(&working[0]));
        picker.reconcile(&[]);
        assert!(!picker.is_open());
    }

    #[test]
    fn a_press_resolves_against_the_recorded_frame() {
        let session = entry();
        let picker = SubagentPicker::default();
        picker.record_row(4, 2..40, session.clone());
        assert_eq!(picker.hit(Position::new(10, 4)), Some(session));
        assert_eq!(picker.hit(Position::new(10, 5)), None);
        picker.forget_frame();
        assert_eq!(picker.hit(Position::new(10, 4)), None);
    }
}
