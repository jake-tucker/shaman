//! The three Session and Icon dialogs from spec E17:
//! - **Rename** ([`rename`]): single-line Title field, live character count against `MAX_TITLE_CHARS`,
//!   "Derive a title" (`⌘G` / `Ctrl+G`) when the Session's Origin offers one, and errors shown inside it.
//! - **Delete** ([`delete`]): confirm dialog naming the Session by its Title, offering "Delete" and "Cancel" with
//!   keyboard focus starting on "Cancel", never opened on a Working Session, and saying the refusal in a line of its
//!   own if the Session begins working while the dialog stands.
//! - **Icon Picker** ([`icon`]): search field over a two-group grid of the Icon Catalog's glyphs (`Subject` and
//!   `Technology`) with the focused glyph's name beneath, serving Sessions and Workspaces (never Remotes), always
//!   available because the desktop app always draws Icons.

use rune::{El, TextEdit};
use rune_kit::Kit;
use shaman_client_model::context::ContextBreakdownDialog;
use shaman_client_model::icon_picker::IconPicker;
use shaman_client_model::keys::FocusedSurface;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::rename_dialog::RenameDialog;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{Outlook, SessionReference};

use crate::run::Ask;
use crate::window::Window;

pub(crate) mod context;
pub(crate) mod delete;
pub(crate) mod icon;
#[cfg(test)]
mod move_context_tests;
pub(crate) mod rename;
#[cfg(test)]
mod tests;

pub(crate) use delete::DeleteDialog;

/// What the desktop window holds for the Rename, Delete, Icon Picker, and Context Breakdown dialogs.
#[derive(Clone, Debug)]
pub(crate) struct SessionDialogs {
    pub(crate) rename: RenameDialog,
    pub(crate) rename_edit: TextEdit,
    pub(crate) delete: Option<DeleteDialog>,
    pub(crate) icon: IconPicker,
    pub(crate) icon_search: TextEdit,
    /// True while the Icon Picker was opened from a Workspace row inside the Workspace Picker so closing or choosing
    /// steps back to the Workspace Picker.
    pub(crate) icon_return_to_workspace_picker: bool,
    pub(crate) context: ContextBreakdownDialog<uuid::Uuid>,
}

impl Default for SessionDialogs {
    fn default() -> Self {
        Self {
            rename: RenameDialog::default(),
            rename_edit: TextEdit::new(""),
            delete: None,
            icon: IconPicker::default(),
            icon_search: TextEdit::new(""),
            icon_return_to_workspace_picker: false,
            context: ContextBreakdownDialog::default(),
        }
    }
}

impl SessionDialogs {
    /// Whether any of the Rename, Delete, Icon Picker, or Context Breakdown dialogs is currently open.
    pub(crate) fn is_open(&self) -> bool {
        self.rename.is_open()
            || self.delete.is_some()
            || self.icon.is_open()
            || self.context.is_open()
    }

    /// Closes all Session/Icon dialogs unconditionally, returning a `CancelTitleProposal` ask if a derivation was in
    /// flight.
    pub(crate) fn close_all(&mut self) -> Option<Ask> {
        let cancelled = self.rename.close().is_some();
        self.rename_edit = TextEdit::new("");
        self.delete = None;
        self.icon.close();
        self.icon_search = TextEdit::new("");
        self.icon_return_to_workspace_picker = false;
        self.context.close();
        cancelled.then_some(Ask::Runtime(RuntimeRequest::CancelTitleProposal))
    }

    /// Re-keys every open dialog's Session or Workspace Origin in one atomic pass when Remotes are renamed.
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        self.rename.rename_origins(renames);
        if let Some(delete) = &mut self.delete {
            renames.apply_reference(&mut delete.session);
        }
        self.icon.rename_origins(renames);
        self.context.rename_origins(renames);
    }

    /// Closes any open dialog targeting `origin` once that Remote is removed, revoked, or incompatible.
    pub(crate) fn cleanup_origin(&mut self, origin: &Outlook) -> Option<Ask> {
        if self
            .context
            .session()
            .is_some_and(|session| &session.origin == origin)
        {
            self.context.close();
        }
        self.let_go_of_changes_on(origin)
    }

    /// Closes any open dialog that would change a Session or Workspace of `origin`, which no longer lets this side.
    pub(crate) fn let_go_of_changes_on(&mut self, origin: &Outlook) -> Option<Ask> {
        let mut ask = None;
        if self
            .rename
            .session()
            .is_some_and(|session| &session.origin == origin)
        {
            if self.rename.close().is_some() {
                ask = Some(Ask::Runtime(RuntimeRequest::CancelTitleProposal));
            }
            self.rename_edit = TextEdit::new("");
        }
        if self
            .delete
            .as_ref()
            .is_some_and(|dialog| &dialog.session.origin == origin)
        {
            self.delete = None;
        }
        if self
            .icon
            .target()
            .is_some_and(|target| target.origin() == origin)
        {
            self.icon.close();
            self.icon_search = TextEdit::new("");
            self.icon_return_to_workspace_picker = false;
        }
        ask
    }
}

/// Draws whichever Session/Icon dialog is open into `layer`.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if window.dialogs.rename.is_open() {
        rename::view(window, kit, layer);
    } else if window.dialogs.delete.is_some() {
        delete::view(window, kit, layer);
    } else if window.dialogs.icon.is_open() {
        icon::view(window, kit, layer);
    } else if window.dialogs.context.is_open() {
        context::view(window, kit, layer);
    }
}

impl Window {
    /// Looks up the raw editable Title (empty when untitled, matching the TUI) and Icon catalog name for `session`
    /// across the open snapshot and Sidebar listing.
    pub(crate) fn session_raw_title_and_icon(
        &self,
        session: &SessionReference,
    ) -> (String, Option<String>) {
        if self.model.open().reference() == Some(session)
            && let Some(snapshot) = self.model.open().snapshot()
        {
            return (snapshot.title.clone(), snapshot.icon.clone());
        }
        self.model
            .sidebar()
            .listing()
            .readable(session)
            .map(|summary| (summary.title.clone(), summary.icon.clone()))
            .unwrap_or_default()
    }

    /// Looks up the display Title for `session` (falling back to its Session ID when untitled, for confirmation
    /// prompts such as Delete).
    pub(crate) fn session_display_title(&self, session: &SessionReference) -> String {
        if self.model.open().reference() == Some(session)
            && let Some(snapshot) = self.model.open().snapshot()
            && !snapshot.title.trim().is_empty()
        {
            return snapshot.title.clone();
        }
        if let Some(listed) = self.model.sidebar().listed_session(session) {
            return crate::sessions::title(listed);
        }
        session.session_id.to_string()
    }

    /// Prepares the window before opening one of the Session/Icon dialogs: clears pane focus and open menus.
    pub(super) fn prepare_for_session_dialog(&mut self) {
        self.leave_aside();
        self.queue.focused = false;
        self.sidebar.search.focused = false;
        self.sidebar.choosing_scope = false;
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.pickers.workspace_menu = None;
        self.composer.focused = false;
        if let Some(ask) = self.dialogs.close_all() {
            self.reply(vec![ask]);
        }
    }

    /// Returns keyboard focus cleanly to the main view's foot once a Session/Icon dialog closes.
    pub(super) fn restore_focus_after_session_dialog(&mut self) {
        self.set_model_focus(FocusedSurface::Main);
        self.synced_surface = None;
        if !self.overlay_open()
            && !self.model.has_open_intervention()
            && !self.model.is_subagent_session()
            && !self.model.subagent_picker().is_open()
        {
            self.composer.focused = true;
        }
    }

    /// Reconciles open Rename/Delete/Icon dialogs when `session` is deleted on its Origin.
    pub(crate) fn note_session_deleted_in_dialogs(&mut self, session: &SessionReference) {
        let mut closed = false;
        if self.dialogs.rename.session() == Some(session) {
            if self.dialogs.rename.close().is_some() {
                self.reply(vec![Ask::Runtime(RuntimeRequest::CancelTitleProposal)]);
            }
            self.dialogs.rename_edit = TextEdit::new("");
            closed = true;
        }
        if self
            .dialogs
            .delete
            .as_ref()
            .is_some_and(|dialog| &dialog.session == session)
        {
            self.dialogs.delete = None;
            closed = true;
        }
        if self.dialogs.icon.target()
            == Some(&shaman_client_model::icon_picker::IconPickerTarget::Session(session.clone()))
        {
            self.dialogs.icon.close();
            self.dialogs.icon_search = TextEdit::new("");
            closed = true;
        }
        if self.dialogs.context.session() == Some(session) {
            self.dialogs.context.close();
            closed = true;
        }
        if closed {
            self.restore_focus_after_session_dialog();
        }
    }
}
