//! The three pickers that choose where a Session begins: the Workspace Picker, the Worktree Selector (with its
//! linked-Worktree removal confirmation preview), and the Directory Browser.
//!
//! Each picker's state, rows, filter, removal preview, selection rules and readings live in `shaman-client-model`
//! (ADR-0084); what lives here is the Rune dialog layout, the text editors the dialogs type into, the Workspace row
//! context menu, and each picker's surface-specific keys from E10.
//!
//! All three are centred 580-point dialogs over a scrim, one at a time. Closing the last dialog hands the keys back to
//! the composer.

use std::path::PathBuf;

use rune::{Chord, El, Key, KeyEvent, Mods, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::{ChosenDirectory, DirectoryBrowserProvenance};
use shaman_client_model::entrance::{ClientEvent, ReaderAct, SemanticSessionCommand};
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_model::worktree_picker::{WorktreeChoice, WorktreeRemovalAsk};
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    ExecutionDirectory, PrepareCheckoutRequest, ProviderId, ResolveWorkspaceRequest, Workspace,
    WorkspaceId,
};

use crate::composer::keys_of;
use crate::platform::Platform;
use crate::run::Ask;
use crate::window::Window;

mod directory;
#[cfg(test)]
mod tests;
mod workspace;
mod worktree;

/// How wide each picker dialog stands over the window, in points.
pub(crate) const DIALOG_WIDTH: f32 = 580.0;

/// How tall a picker dialog may grow before its inner list scrolls, in points.
const DIALOG_MAX_HEIGHT: f32 = 480.0;

/// What the desktop window holds for its pickers beside the shared model's own state: the Rune text fields and the
/// Workspace Picker row context menu.
#[derive(Clone, Debug)]
pub(crate) struct Pickers {
    pub(crate) workspace_search: TextEdit,
    pub(crate) description_edit: TextEdit,
    pub(crate) browser_path: TextEdit,
    pub(crate) workspace_menu: Option<WorkspaceRowMenu>,
}

impl Default for Pickers {
    fn default() -> Self {
        Self {
            workspace_search: TextEdit::new(""),
            description_edit: TextEdit::new(""),
            browser_path: TextEdit::new(""),
            workspace_menu: None,
        }
    }
}

/// The context menu a secondary press opened on a Workspace row.
#[derive(Clone, Debug)]
pub(crate) struct WorkspaceRowMenu {
    pub(crate) workspace_id: WorkspaceId,
    pub(crate) at: (f32, f32),
}

/// Draws whichever picker dialog is open, one at a time, into `layer`.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if window.model.directory_browser().is_open() {
        directory::view(window, kit, layer);
    } else if window.model.worktree_picker().open {
        worktree::view(window, kit, layer);
    } else if window.model.workspace_picker().is_open() {
        workspace::view(window, kit, layer);
    }
}

/// Parameters for the shared 580-point modal dialog frame drawn over a scrim.
pub(super) struct DialogFrame<'a> {
    pub(super) prefix: &'static str,
    pub(super) title: &'a str,
    pub(super) outlook: Option<&'a str>,
    pub(super) height: Option<f32>,
    pub(super) dismiss_disabled: bool,
    pub(super) dismiss: fn(&mut Window),
    pub(super) key_preview: Option<fn(&mut Window, &KeyEvent, &mut Tx) -> bool>,
    pub(super) body: Vec<El>,
    pub(super) footer: Option<El>,
}

/// Pushes a centred 580-point modal dialog over a scrim into `layer`.
pub(super) fn dialog(frame: DialogFrame<'_>, kit: &Kit, layer: &mut Vec<El>) {
    let padding = 16.0;
    let radius = 12.0;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);

    let mut head_left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(frame.title.to_owned())
                .key(format!("{}-title", frame.prefix))
                .font(title_font)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(remote) = frame.outlook {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key(format!("{}-outlook", frame.prefix))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .truncate()
                .min_w(0.0),
        );
    }

    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .disabled(frame.dismiss_disabled)
        .build(kit)
        .key(format!("{}-close", frame.prefix))
        .size(22.0, 22.0);
    let close_button = if frame.dismiss_disabled {
        close_button
    } else {
        close_button.on_press(frame.dismiss)
    };

    let header = row()
        .key(format!("{}-header", frame.prefix))
        .w_full()
        .px(padding)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], kit.c.border_base)
        .child(head_left)
        .child(close_button);

    let mut body = col()
        .key(format!("{}-body", frame.prefix))
        .w_full()
        .shrink()
        .min_h(0.0)
        .children(frame.body);
    let mut panel = col()
        .key(format!("{}-dialog", frame.prefix))
        .role("dialog")
        .label(frame.title.to_owned())
        .w_full()
        .max_w(DIALOG_WIDTH)
        .max_h(DIALOG_MAX_HEIGHT)
        .shrink()
        .min_h(0.0)
        .radius(radius)
        .fill(kit.c.layer_01);
    if let Some(height) = frame.height {
        panel = panel.h(height);
        body = body.grow(1.0);
    }
    panel = panel.child(header).child(body);
    if let Some(footer) = frame.footer {
        panel = panel.child(footer);
    }
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if frame.dismiss_disabled {
        panel.modal_trap()
    } else {
        panel.modal(true, frame.dismiss).modal_click_outside(true)
    };
    let panel = match frame.key_preview {
        Some(hook) => panel.on_key_preview(hook),
        None => panel,
    };

    layer.push(
        el().key(format!("{}-scrim", frame.prefix))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(kit.c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key(format!("{}-layer", frame.prefix))
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}

/// Replaces `edit`'s text with `text` while keeping its focus flag intact.
pub(super) fn sync_edit(edit: &mut TextEdit, text: &str) {
    let focused = edit.focused;
    *edit = TextEdit::new(text);
    edit.focused = focused;
}

/// Whether no modifier is held with the key.
pub(super) fn bare(mods: Mods) -> bool {
    !(mods.shift || mods.alt || mods.ctrl || mods.cmd || mods.logo)
}

/// Whether `ev` presses the list-navigation keys on `platform`: ↑ and ↓ everywhere, plus ⌃N and ⌃P on macOS alone.
pub(super) fn list_step(platform: Platform, ev: &KeyEvent) -> Option<isize> {
    if bare(ev.mods) {
        match ev.key {
            Key::Up => return Some(-1),
            Key::Down => return Some(1),
            _ => {}
        }
    }
    if platform == Platform::Mac {
        let keys = keys_of(platform);
        if Chord::parse("ctrl+p").is_ok_and(|c| c.matches_on(ev, keys)) {
            return Some(-1);
        }
        if Chord::parse("ctrl+n").is_ok_and(|c| c.matches_on(ev, keys)) {
            return Some(1);
        }
    }
    None
}

/// Whether `ev` matches `spec` on the window's platform.
pub(super) fn chord(window: &Window, ev: &KeyEvent, spec: &str) -> bool {
    Chord::parse(spec).is_ok_and(|chord| chord.matches_on(ev, keys_of(window.platform)))
}

/// Whether `ev` matches `spec` using physical-key matching (required for Option/Alt chords on macOS such as `Alt+H`).
pub(super) fn chord_tx(window: &Window, ev: &KeyEvent, tx: &Tx, spec: &str) -> bool {
    Chord::parse(spec).is_ok_and(|chord| chord.matches_tx_on(ev, tx, keys_of(window.platform)))
}

/// A small muted badge shown inline beside a row's title (`current`, `bare`, `unavailable`).
pub(super) fn badge(label: &str, danger: bool, kit: &Kit) -> El {
    let (bg, fg) = if danger {
        (kit.c.danger.bg, kit.c.danger.fg)
    } else {
        (kit.c.layer_02, kit.c.text_muted)
    };
    el().px(6.0)
        .py(1.0)
        .radius(4.0)
        .fill(bg)
        .child(text(label.to_owned()).font(kit.ty.small).color(fg))
}

impl Window {
    /// Refuses an action bound for an Unreachable Remote, saying why on the composer line.
    fn refuse_if_unreachable(&mut self) -> bool {
        let outlook = self.model.outlook();
        if !self.model.connection().is_unreachable(outlook) {
            return false;
        }
        let Some(remote) = outlook.remote_name() else {
            return false;
        };
        self.model.say(format!(
            "{remote} is unreachable; this waits until it answers"
        ));
        true
    }

    /// Closes every picker dialog and returns the keys to the composer.
    pub(crate) fn close_pickers_and_focus_composer(&mut self) {
        self.pickers.workspace_menu = None;
        self.model.workspace_picker_mut().close();
        self.model.worktree_picker_mut().close();
        self.model.directory_browser_mut().close();
        let mut asks = Vec::new();
        for surface in [
            WorkspaceResolutionSurface::WorktreeList,
            WorkspaceResolutionSurface::WorktreeSelection,
        ] {
            if self.resolution.cancel(surface) {
                asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    surface,
                )));
            }
        }
        if !asks.is_empty() {
            self.reply(asks);
        }
        self.composer.focused = true;
    }

    /// Opens the Workspace Picker for the Outlook's Server ("Switch workspace", ⌘O / Ctrl+O).
    pub(crate) fn open_workspace_picker(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        self.pickers.workspace_menu = None;
        self.model.worktree_picker_mut().close();
        self.model.directory_browser_mut().close();
        let mut asks = Vec::new();
        for surface in [
            WorkspaceResolutionSurface::WorktreeList,
            WorkspaceResolutionSurface::WorktreeSelection,
        ] {
            if self.resolution.cancel(surface) {
                asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    surface,
                )));
            }
        }
        let request = self
            .model
            .workspace_picker_mut()
            .open(DestinationPurpose::Landing);
        self.pickers.workspace_search = TextEdit::new("");
        self.pickers.workspace_search.focused = true;
        asks.push(Ask::Runtime(RuntimeRequest::ListWorkspaces(request)));
        self.reply(asks);
    }

    /// Opens the Directory Browser rooted at the Landing's current directory on the Outlook's Server.
    pub(crate) fn open_directory_browser(&mut self, provenance: DirectoryBrowserProvenance) {
        if self.refuse_if_unreachable() {
            return;
        }
        self.pickers.workspace_menu = None;
        self.model.worktree_picker_mut().close();
        match provenance {
            DirectoryBrowserProvenance::FromWorkspacePicker(_) => {
                self.model.workspace_picker_mut().step_aside();
            }
            _ => {
                self.model.workspace_picker_mut().close();
            }
        }
        let outlook = self.model.outlook().clone();
        let start = self.directory_browser_start();
        let ask = self
            .model
            .directory_browser_mut()
            .open(outlook.clone(), start, provenance);
        self.pickers.browser_path = TextEdit::new(self.model.directory_browser().field());
        self.pickers.browser_path.focused = true;
        self.reply(vec![Ask::Runtime(RuntimeRequest::ListDirectory {
            outlook,
            listing_id: ask.listing_id,
            request: ask.request,
        })]);
    }

    /// Where the Directory Browser starts when opened: the Landing's current Execution Directory, or its Workspace
    /// path when there is no working copy yet.
    fn directory_browser_start(&self) -> PathBuf {
        let landing = self.model.landing();
        landing
            .execution_directory()
            .map(PathBuf::from)
            .unwrap_or_else(|| landing.workspace().path.clone())
    }

    /// Opens the Worktree Selector for the Landing's Repository ("Choose worktree").
    pub(crate) fn open_worktree_picker(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        self.pickers.workspace_menu = None;
        self.model.workspace_picker_mut().close();
        self.model.directory_browser_mut().close();
        self.model
            .worktree_picker_mut()
            .open(DestinationPurpose::Landing);
        let landing = self.model.landing();
        let request = ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: None,
            workspace_id: Some(landing.workspace().id.clone()),
            base: None,
            path: landing
                .execution_directory()
                .map(PathBuf::from)
                .unwrap_or_else(|| landing.workspace().path.clone()),
        };
        let request_id = self
            .resolution
            .begin(WorkspaceResolutionSurface::WorktreeList);
        self.reply(vec![Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            outlook: self.model.outlook().clone(),
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id,
            request,
        })]);
    }

    /// Opens the Sidekick Landing on the Outlook's Server.
    pub(crate) fn open_sidekick(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        self.close_pickers_and_focus_composer();
        let mut asks = self.leave_for_landing();
        let request_id = self.resolution.begin(WorkspaceResolutionSurface::Sidekick);
        asks.push(Ask::Runtime(RuntimeRequest::ResolveSidekickWorkspace {
            outlook: self.model.outlook().clone(),
            request_id,
        }));
        self.reply(asks);
        self.show_draft();
    }

    /// Leaves any open Session or Provisional Session for the Landing, returning any runtime asks that owes.
    fn leave_for_landing(&mut self) -> Vec<Ask> {
        if self.model.open().route().is_none() && self.model.provisional().is_none() {
            return Vec::new();
        }
        let applied = self.apply(ClientEvent::Reader(ReaderAct::Command(
            SemanticSessionCommand::on_view(SemanticCommandId::SessionNew),
        )));
        owed::owed(applied)
    }

    /// Lands in `workspace`, showing it immediately beside a Spinner while its Server resolves `request`.
    pub(super) fn land_in_chosen_workspace(
        &mut self,
        workspace: Workspace,
        request: ResolveWorkspaceRequest,
    ) {
        self.close_pickers_and_focus_composer();
        let mut asks = self.leave_for_landing();
        let request_id = self.resolution.begin_workspace_choice(workspace);
        asks.push(Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            outlook: self.model.outlook().clone(),
            surface: WorkspaceResolutionSurface::WorkspacePicker,
            request_id,
            request,
        }));
        self.reply(asks);
        self.show_draft();
        self.composer.focused = true;
    }

    /// Lands in a directory chosen in the Directory Browser.
    pub(super) fn land_in_chosen_directory(&mut self, chosen: ChosenDirectory) {
        let workspace = Workspace::directory(chosen.path.clone());
        let request = chosen.into_workspace_resolution();
        self.land_in_chosen_workspace(workspace, request);
    }

    /// Lands in a Worktree chosen in the Worktree Selector (either arming a new-Worktree intent or resolving an
    /// existing Worktree).
    pub(super) fn land_in_worktree(&mut self, choice: WorktreeChoice) {
        if let WorktreeChoice::Checkout(checkout) = &choice
            && self.model.worktree_picker().current_checkout() == Some(&checkout.association.id)
        {
            self.model.landing_mut().forget_return();
            self.model.landing_mut().set_new_worktree(None);
            self.close_pickers_and_focus_composer();
            return;
        }
        if let Some(reason) = self.model.worktree_picker().refusal(&choice) {
            self.model.worktree_picker_mut().fail(reason);
            return;
        }
        match choice {
            WorktreeChoice::New => {
                let provider = self
                    .model
                    .landing_agent_selection()
                    .map(|selection| selection.provider.clone())
                    .unwrap_or_else(|| ProviderId::new("none"));
                if self.model.landing().new_worktree().is_none() {
                    let source = ExecutionDirectory {
                        path: self.model.landing().source_directory(),
                    };
                    let intent = PrepareCheckoutRequest {
                        intended_session: None,
                        id: Default::default(),
                        source,
                        prompt: Default::default(),
                        provider,
                    };
                    self.model.landing_mut().set_new_worktree(Some(intent));
                }
                self.close_pickers_and_focus_composer();
            }
            WorktreeChoice::Checkout(checkout) => {
                let request = ResolveWorkspaceRequest {
                    checkout_id: Some(checkout.association.id),
                    remembered_execution_directory: None,
                    workspace_id: Some(self.model.landing().workspace().id.clone()),
                    base: None,
                    path: self.model.landing().workspace().path.clone(),
                };
                self.model.worktree_picker_mut().loading = true;
                let request_id = self
                    .resolution
                    .begin(WorkspaceResolutionSurface::WorktreeSelection);
                self.reply(vec![Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                    outlook: self.model.outlook().clone(),
                    surface: WorkspaceResolutionSurface::WorktreeSelection,
                    request_id,
                    request,
                })]);
            }
        }
    }

    /// Sends a Worktree removal preview or removal ask from the Worktree Selector to the runtime.
    pub(super) fn dispatch_worktree_removal(&mut self, ask: WorktreeRemovalAsk) {
        let outlook = self.model.outlook().clone();
        let request = match ask {
            WorktreeRemovalAsk::Preview { request_id, target } => {
                RuntimeRequest::PreviewCheckoutRemoval {
                    outlook,
                    request_id,
                    target,
                }
            }
            WorktreeRemovalAsk::Remove {
                request_id,
                request,
            } => RuntimeRequest::RemoveCheckout {
                outlook,
                request_id,
                request,
            },
        };
        self.reply(vec![Ask::Runtime(request)]);
    }

    /// Takes a completed Worktree removal result from the runtime, refreshing the Worktree Selector list when a
    /// Worktree was removed.
    pub(crate) fn take_checkout_removal(
        &mut self,
        request_id: shaman_client_model::worktree_picker::CheckoutRemovalId,
        result: Result<shaman_protocol::RemoveCheckoutResult, String>,
    ) -> Vec<Ask> {
        let removed = self.model.take_checkout_removal_result(request_id, result);
        if !removed {
            return Vec::new();
        }
        // Re-resolve the Repository so the Worktree Selector list reflects the removed Worktree.
        let landing = self.model.landing();
        let request = ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: None,
            workspace_id: Some(landing.workspace().id.clone()),
            base: None,
            path: landing
                .execution_directory()
                .map(PathBuf::from)
                .unwrap_or_else(|| landing.workspace().path.clone()),
        };
        let resolve_id = self
            .resolution
            .begin(WorkspaceResolutionSurface::WorktreeList);
        vec![Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            outlook: self.model.outlook().clone(),
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id: resolve_id,
            request,
        })]
    }
}
