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

use rune::{Chord, El, KeyEvent, Mods, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::{ChosenDirectory, DirectoryBrowserProvenance};
use shaman_client_model::entrance::{
    ClientEvent, ClientTransition, CommandContext, CommandSubject, ReaderAct,
    SemanticSessionCommand,
};
use shaman_client_model::keys::FocusedSurface;
use shaman_client_model::landing::{CHOOSE_WORKSPACE, LandedBy, LandingChosen};
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_model::worktree_picker::{WorktreeChoice, WorktreeRemovalAsk};
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    ExecutionDirectory, ExecutionDirectoryStatus, MoveDestination, Origin, PrepareCheckoutRequest,
    ResolveWorkspaceRequest, ResolvedWorkspace, SessionReference, Workspace, WorkspaceId,
};

use crate::chords::{ListStep, bare_chord, format_chord, tooltip_with_chord};
use crate::composer::keys_of;
use crate::platform::Platform;
use crate::run::Ask;
use crate::window::Window;

mod directory;
pub(crate) mod model;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod tests;
mod workspace;
mod worktree;

pub(crate) use worktree::CHECK_OUT_PULL_REQUEST;

/// How wide each E6 picker dialog stands over the window, in points.
pub(crate) const DIALOG_WIDTH: f32 = 580.0;

/// How tall an E6 picker dialog may grow before its inner list scrolls, in points.
pub(super) const DIALOG_MAX_HEIGHT: f32 = 480.0;

/// How wide the Model Picker dialog stands over the window at most, in points (spec E7).
pub(crate) const MODEL_DIALOG_WIDTH: f32 = 900.0;

/// How tall the Model Picker dialog may grow before its columns scroll, in points.
pub(super) const MODEL_DIALOG_MAX_HEIGHT: f32 = 640.0;

/// What the desktop window holds for its pickers beside the shared model's own state: the Rune text fields and the
/// Workspace Picker row context menu.
#[derive(Clone, Debug)]
pub(crate) struct Pickers {
    pub(crate) workspace_search: TextEdit,
    pub(crate) description_edit: TextEdit,
    pub(crate) browser_path: TextEdit,
    pub(crate) model_search: TextEdit,
    pub(crate) model_focus: model::ModelPickerFocus,
    pub(crate) workspace_menu: Option<WorkspaceRowMenu>,
}

impl Default for Pickers {
    fn default() -> Self {
        Self {
            workspace_search: TextEdit::new(""),
            description_edit: TextEdit::new(""),
            browser_path: TextEdit::new(""),
            model_search: TextEdit::new(""),
            model_focus: model::ModelPickerFocus::default(),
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
    if window.model.model_picker().is_open() {
        model::view(window, kit, layer);
    } else if window.model.worktree_picker().open && window.model.worktree_picker().asks_which() {
        worktree::view(window, kit, layer);
    } else if window.model.directory_browser().is_open() {
        directory::view(window, kit, layer);
    } else if window.model.worktree_picker().open {
        worktree::view(window, kit, layer);
    } else if window.model.workspace_picker().is_open() {
        workspace::view(window, kit, layer);
    }
}

/// Parameters for the shared modal dialog frame drawn over a scrim.
pub(super) struct DialogFrame<'a> {
    pub(super) prefix: &'static str,
    pub(super) platform: Platform,
    pub(super) title: &'a str,
    pub(super) machine: Option<&'a str>,
    pub(super) banner: Option<El>,
    pub(super) max_width: f32,
    pub(super) max_height: f32,
    pub(super) height: Option<f32>,
    pub(super) dismiss_disabled: bool,
    pub(super) dismiss: fn(&mut Window, &mut Tx),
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
    if let Some(remote) = frame.machine {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key(format!("{}-origin", frame.prefix))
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
        let esc_hint = format_chord(frame.platform, bare_chord(ModelKey::Esc));
        close_button
            .help(tooltip_with_chord("Close", &esc_hint))
            .shortcut_hint(esc_hint)
            .on_press(frame.dismiss)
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
        .max_w(frame.max_width)
        .max_h(frame.max_height)
        .shrink()
        .min_h(0.0)
        .radius(radius)
        .fill(kit.c.layer_01);
    if let Some(height) = frame.height {
        panel = panel.h(height);
        body = body.grow(1.0);
    }
    panel = panel.child(header).children(frame.banner).child(body);
    if let Some(footer) = frame.footer {
        panel = panel.child(footer);
    }
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if frame.dismiss_disabled {
        panel.modal_trap()
    } else {
        panel
            .modal_tx(true, frame.dismiss)
            .modal_click_outside(true)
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
pub(crate) fn sync_edit(edit: &mut TextEdit, text: &str) {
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
    crate::chords::list_step(platform, ev).map(ListStep::delta)
}

/// Whether `ev` matches `spec` on the window's platform.
pub(super) fn chord(window: &Window, ev: &KeyEvent, spec: &str) -> bool {
    Chord::parse(spec).is_ok_and(|chord| chord.matches_on(ev, keys_of(window.platform)))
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
    /// Whether any picker dialog (Model Picker, Workspace Picker, Worktree Selector, or Directory Browser) is open.
    pub(crate) fn has_picker_open(&self) -> bool {
        self.model.model_picker().is_open()
            || self.model.workspace_picker().is_open()
            || self.model.worktree_picker().open
            || self.model.directory_browser().is_open()
    }

    /// Refuses an act of the Landing's while its Server is an Unreachable Remote, saying why on the composer line and
    /// revealing the standing unreachable line immediately if still inside its 1-second grace.
    pub(super) fn refuse_landing_if_unreachable(&mut self) -> bool {
        self.model.refuse_landing_if_unreachable().is_some()
    }

    /// Refuses an act on what is in view, the open Session or the Landing, while its Server is an Unreachable Remote.
    pub(super) fn refuse_view_if_unreachable(&mut self) -> bool {
        let origin = self.model.open_origin().clone();
        self.model.refuse_origin_if_unreachable(&origin).is_some()
    }

    /// The Server the picker dialog drawn reads.
    fn picker_origin(&self) -> &Origin {
        if self.model.model_picker().is_open() {
            self.model.model_picker().active_origin()
        } else if self.model.directory_browser().is_open() {
            self.model.directory_browser().server()
        } else if self.model.worktree_picker().open {
            self.model.worktree_picker_origin()
        } else {
            self.model.workspace_picker().origin()
        }
    }

    /// Refuses a choosing or mutating action inside an already-open picker dialog while its Remote is Unreachable.
    /// Ends any remaining 1-second grace so the dialog's own unreachable notice shows at once, leaving the dialog open
    /// and its rows intact.
    pub(super) fn refuse_dialog_act_if_unreachable(&mut self) -> bool {
        let origin = self.picker_origin().clone();
        if !self.model.connection().is_unreachable(&origin) {
            return false;
        }
        self.model.present_recovery_now(&origin);
        true
    }

    /// Carries on any open picker dialog for `origin` once `origin` answers again: re-fetches listings that failed
    /// or stalled while `origin` was Unreachable, leaving already-loaded rows intact and newly re-enabled.
    pub(crate) fn carry_on_pickers_after_recovery(
        &mut self,
        origin: &shaman_protocol::Origin,
        asks: &mut Vec<Ask>,
    ) {
        if self.model.workspace_picker().is_open()
            && self.model.workspace_picker().origin() == origin
            && (self.model.workspace_picker().error().is_some()
                || self.model.workspace_picker().is_loading())
        {
            let purpose = self
                .model
                .workspace_picker()
                .purpose()
                .cloned()
                .unwrap_or(DestinationPurpose::Landing(LandedBy::Choice));
            let request = self.model.open_workspace_picker(purpose);
            asks.push(Ask::Runtime(RuntimeRequest::ListWorkspaces(request)));
        }
        if self.model.worktree_picker().open
            && self.model.worktree_picker_origin() == origin
            && (self.model.worktree_picker().error.is_some()
                || self.model.worktree_picker().loading)
        {
            if self.model.worktree_picker().is_moving() {
                self.model.worktree_picker_mut().error = None;
                self.model.worktree_picker_mut().await_move_reading();
                if let Some(ask) = self.read_move_picker_ask(origin.clone()) {
                    asks.push(ask);
                }
            } else {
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
                    .model
                    .resolutions_mut()
                    .begin(WorkspaceResolutionSurface::WorktreeList);
                self.model.worktree_picker_mut().error = None;
                self.model.worktree_picker_mut().loading = true;
                asks.push(Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                    origin: origin.clone(),
                    surface: WorkspaceResolutionSurface::WorktreeList,
                    request_id,
                    request,
                }));
            }
        }
        if self.model.directory_browser().is_open()
            && self.model.directory_browser().server() == origin
            && (self.model.directory_browser().root_refusal().is_some()
                || self.model.directory_browser().root_is_loading())
        {
            let root = self.model.directory_browser().root().to_path_buf();
            let provenance = self
                .model
                .directory_browser()
                .provenance()
                .cloned()
                .unwrap_or(DirectoryBrowserProvenance::Standalone(
                    DestinationPurpose::Landing(LandedBy::Choice),
                ));
            let ask = self
                .model
                .directory_browser_mut()
                .open(origin.clone(), root, provenance);
            asks.push(Ask::Runtime(RuntimeRequest::ListDirectory {
                origin: origin.clone(),
                listing_id: ask.listing_id,
                request: ask.request,
            }));
        }
    }

    /// Closes the Model Picker model state and clears any pending Settings `AgentSelection` target.
    pub(super) fn close_model_picker_state(&mut self) {
        self.model.model_picker_mut().close();
        self.settings.clear_agent_picker_target();
    }

    /// Closes the Directory Browser model state and clears any pending Settings `FromListEditor` target.
    fn close_directory_browser(&mut self) {
        self.model.directory_browser_mut().close();
        self.settings.clear_list_browser_target();
    }

    /// Fallback root on the local Server when no Landing browse root is known: the local Server's home directory, or
    /// the current Landing directory when it already stands on `Origin::Local` (never leaking a Remote path onto
    /// `Origin::Local`).
    fn local_directory_browser_home(&self) -> PathBuf {
        self.model
            .checkouts_and_paths()
            .paths_for(&Origin::Local)
            .and_then(|paths| paths.home.as_ref().map(PathBuf::from))
            .unwrap_or_else(|| {
                if *self.model.landing_origin() == Origin::Local {
                    self.directory_browser_start()
                } else {
                    PathBuf::new()
                }
            })
    }

    /// Closes every picker dialog and cancels any picker-bound workspace resolutions without altering composer focus,
    /// returning the runtime asks that owe cancellation.
    pub(crate) fn close_all_pickers(&mut self) -> Vec<Ask> {
        self.pickers.workspace_menu = None;
        self.pickers.workspace_search.focused = false;
        self.pickers.description_edit.focused = false;
        self.pickers.browser_path.focused = false;
        self.pickers.model_search.focused = false;
        self.pickers.model_focus = model::ModelPickerFocus::Search;
        self.close_model_picker_state();
        self.model.workspace_picker_mut().close();
        self.model.worktree_picker_mut().close();
        self.close_directory_browser();
        let mut asks = Vec::new();
        for surface in [
            WorkspaceResolutionSurface::WorktreeList,
            WorkspaceResolutionSurface::WorktreeSelection,
            WorkspaceResolutionSurface::MovePicker,
            WorkspaceResolutionSurface::MoveWorkspace,
        ] {
            if self.model.resolutions_mut().cancel(surface) {
                asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    surface,
                )));
            }
        }
        asks
    }

    /// Closes every picker dialog and returns the keys to the composer.
    pub(crate) fn close_pickers_and_focus_composer(&mut self) {
        let asks = self.close_all_pickers();
        if !asks.is_empty() {
            self.reply(asks);
        }
        self.set_model_focus(FocusedSurface::Main);
        self.composer.focused = true;
    }

    /// Opens the Workspace Picker for the Landing's Server ("Switch workspace", ⌘O / Ctrl+O).
    pub(crate) fn open_workspace_picker(&mut self) {
        self.open_workspace_picker_for(LandedBy::Choice);
    }

    /// Opens it for what is picked there to be where the Landing goes as `landed_by` says.
    pub(crate) fn open_workspace_picker_for(&mut self, landed_by: LandedBy) {
        if self.refuse_landing_if_unreachable() {
            return;
        }
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.pickers.workspace_menu = None;
        self.close_model_picker_state();
        self.model.worktree_picker_mut().close();
        self.close_directory_browser();
        let mut asks = Vec::new();
        for surface in [
            WorkspaceResolutionSurface::WorktreeList,
            WorkspaceResolutionSurface::WorktreeSelection,
            WorkspaceResolutionSurface::MovePicker,
            WorkspaceResolutionSurface::MoveWorkspace,
        ] {
            if self.model.resolutions_mut().cancel(surface) {
                asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    surface,
                )));
            }
        }
        let request = self
            .model
            .open_workspace_picker(DestinationPurpose::Landing(landed_by));
        self.composer.focused = false;
        self.pickers.workspace_search = TextEdit::new("");
        self.pickers.workspace_search.focused = true;
        asks.push(Ask::Runtime(RuntimeRequest::ListWorkspaces(request)));
        self.reply(asks);
    }

    /// Opens the Directory Browser rooted at the Landing's (or, during a Move, the open Session's) directory on the
    /// Landing's Server, at the local Landing's browse root when opened from a Settings `TextList` (`FromListEditor`),
    /// or at the local home directory when opened from Onboarding.
    pub(crate) fn open_directory_browser(&mut self, provenance: DirectoryBrowserProvenance) {
        let for_onboarding = provenance == DirectoryBrowserProvenance::FromOnboarding;
        let for_list_editor = provenance == DirectoryBrowserProvenance::FromListEditor;
        let origin = match provenance.purpose() {
            _ if for_onboarding || for_list_editor => Origin::Local,
            Some(DestinationPurpose::Move { session }) => session.origin.clone(),
            _ => self.model.landing_origin().clone(),
        };
        if !for_onboarding
            && !for_list_editor
            && (self.model.refuse_origin_if_unreachable(&origin).is_some()
                || self.refuse_browsing_if_not_allowed(&origin))
        {
            return;
        }
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.pickers.workspace_menu = None;
        self.close_model_picker_state();
        let moving = provenance
            .purpose()
            .is_some_and(DestinationPurpose::is_move);
        let mut asks = Vec::new();
        match &provenance {
            DirectoryBrowserProvenance::FromMovePicker(_) => {
                self.model.worktree_picker_mut().step_aside();
                self.model.workspace_picker_mut().close();
            }
            DirectoryBrowserProvenance::FromWorkspacePicker(_) => {
                self.model.workspace_picker_mut().step_aside();
                if !moving {
                    self.model.worktree_picker_mut().close();
                }
                if self
                    .model
                    .resolutions_mut()
                    .cancel(WorkspaceResolutionSurface::MoveWorkspace)
                {
                    asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                        WorkspaceResolutionSurface::MoveWorkspace,
                    )));
                }
            }
            _ => {
                self.model.worktree_picker_mut().close();
                self.model.workspace_picker_mut().close();
            }
        }
        let start = if for_onboarding {
            self.local_directory_browser_home()
        } else if for_list_editor {
            let root = self
                .model
                .landing()
                .browse_root(self.model.landing_origin(), &Origin::Local);
            if root.as_os_str().is_empty() {
                self.local_directory_browser_home()
            } else {
                root
            }
        } else if moving {
            self.open_session_directory()
                .unwrap_or_else(|| self.directory_browser_start())
        } else {
            self.directory_browser_start()
        };
        let ask = self
            .model
            .directory_browser_mut()
            .open(origin.clone(), start, provenance);
        self.composer.focused = false;
        self.pickers.browser_path = TextEdit::new(self.model.directory_browser().field());
        self.pickers.browser_path.focused = true;
        asks.push(Ask::Runtime(RuntimeRequest::ListDirectory {
            origin,
            listing_id: ask.listing_id,
            request: ask.request,
        }));
        self.reply(asks);
    }

    /// Where the Directory Browser starts when opened: where the Landing stands.
    fn directory_browser_start(&self) -> PathBuf {
        let origin = self.model.landing_origin();
        self.model.landing().browse_root(origin, origin)
    }

    /// Opens the Worktree Selector for the Landing's Repository ("Choose worktree").
    pub(crate) fn open_worktree_picker(&mut self) {
        if self.refuse_landing_if_unreachable() {
            return;
        }
        if self.model.open().reference().is_some() {
            self.model
                .say("Start a new session before choosing a worktree".to_owned());
            return;
        }
        if self.model.landing_is_resolving() {
            return;
        }
        if self.model.landing_stands_nowhere() {
            self.model.say(CHOOSE_WORKSPACE.to_owned());
            return;
        }
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.composer.focused = false;
        self.pickers.workspace_menu = None;
        self.close_model_picker_state();
        self.model.workspace_picker_mut().close();
        self.close_directory_browser();
        self.model
            .worktree_picker_mut()
            .open(DestinationPurpose::Landing(LandedBy::Choice));
        self.model.worktree_picker_mut().offer_pull_requests();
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
            .model
            .resolutions_mut()
            .begin(WorkspaceResolutionSurface::WorktreeList);
        self.reply(vec![Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin: self.model.landing_origin().clone(),
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id,
            request,
        })]);
    }

    /// Opens the Sidekick Landing on the Landing's Server.
    pub(crate) fn open_sidekick(&mut self) {
        if self.refuse_landing_if_unreachable() {
            return;
        }
        self.close_pickers_and_focus_composer();
        self.close_issues_quietly();
        let mut asks = self.leave_for_landing();
        let request_id = self
            .model
            .resolutions_mut()
            .begin(WorkspaceResolutionSurface::Sidekick);
        asks.push(Ask::Runtime(RuntimeRequest::ResolveSidekickWorkspace {
            origin: self.model.landing_origin().clone(),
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

    /// Lands in `workspace`, as `landed_by` says, showing it immediately beside a Spinner while its Server resolves `request`.
    pub(super) fn land_in_chosen_workspace(
        &mut self,
        workspace: Workspace,
        request: ResolveWorkspaceRequest,
        landed_by: LandedBy,
    ) {
        self.close_pickers_and_focus_composer();
        let mut asks = self.leave_for_landing();
        let request_id = match self.model.choose_landing_workspace(workspace, landed_by) {
            LandingChosen::Stand(place) => {
                self.reply(asks);
                self.adopt_resolved_landing(*place);
                let asks = self.landed_in(landed_by);
                self.reply(asks);
                self.show_draft();
                return;
            }
            LandingChosen::Resolve { request_id } => request_id,
        };
        asks.push(Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin: self.model.landing_origin().clone(),
            surface: WorkspaceResolutionSurface::WorkspacePicker,
            request_id,
            request,
        }));
        self.reply(asks);
        self.show_draft();
        self.composer.focused = true;
    }

    /// Lands in a directory chosen in the Directory Browser.
    pub(super) fn land_in_chosen_directory(
        &mut self,
        chosen: ChosenDirectory,
        landed_by: LandedBy,
    ) {
        let workspace = Workspace::directory(chosen.path.clone());
        let request = chosen.into_workspace_resolution();
        self.land_in_chosen_workspace(workspace, request, landed_by);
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
                let Some(provider) = self.model.worktree_provider() else {
                    self.model
                        .worktree_picker_mut()
                        .fail("Choose an agent first".to_owned());
                    return;
                };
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
                    .model
                    .resolutions_mut()
                    .begin(WorkspaceResolutionSurface::WorktreeSelection);
                self.reply(vec![Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                    origin: self.model.landing_origin().clone(),
                    surface: WorkspaceResolutionSurface::WorktreeSelection,
                    request_id,
                    request,
                })]);
            }
        }
    }

    /// Sends a Worktree removal preview or removal ask from the Worktree Selector to the runtime.
    pub(super) fn dispatch_worktree_removal(&mut self, ask: WorktreeRemovalAsk) {
        let origin = self.model.worktree_picker_origin().clone();
        let request = match ask {
            WorktreeRemovalAsk::Preview { request_id, target } => {
                RuntimeRequest::PreviewCheckoutRemoval {
                    origin,
                    request_id,
                    target,
                }
            }
            WorktreeRemovalAsk::Remove {
                request_id,
                request,
            } => RuntimeRequest::RemoveCheckout {
                origin,
                request_id,
                request,
            },
        };
        self.reply(vec![Ask::Runtime(request)]);
    }

    /// Takes a completed Worktree removal preview or removal result from the runtime.
    pub(crate) fn take_checkout_removal(
        &mut self,
        request_id: shaman_client_model::worktree_picker::CheckoutRemovalId,
        result: Result<shaman_protocol::RemoveCheckoutResult, String>,
    ) -> Vec<Ask> {
        let _ = self.model.take_checkout_removal_result(request_id, result);
        Vec::new()
    }

    // ---- Move session picker & flow (spec E17 / E2) ----

    /// Runs `SemanticCommandId::SessionMove`, either opening the Move Picker (no path) or moving the open Session
    /// directly to `path` (`/move <path>`). Refuses a Sidekick's Session, one whose Provider cannot Move one, or when no
    /// Session is open.
    pub(crate) fn invoke_session_move(&mut self, path: Option<String>) -> bool {
        let context = CommandContext {
            in_sidekick_workspace: self.open_session_in_sidekick_workspace(),
        };
        let applied = self.apply(ClientEvent::Reader(ReaderAct::Command(
            SemanticSessionCommand {
                id: SemanticCommandId::SessionMove,
                subject: path.map_or(CommandSubject::View, CommandSubject::Text),
                context,
            },
        )));
        if let Some(session) = applied.opens_move_picker {
            return self.open_move_picker(session);
        }
        if matches!(applied.transition, ClientTransition::MoveSession { .. }) {
            let mut asks = self.close_move_pickers();
            asks.extend(owed::owed(applied));
            self.reply(asks);
            return true;
        }
        false
    }

    /// Opens the Move Picker on `session` and reads the open Session's Repository from its own Server.
    pub(crate) fn open_move_picker(&mut self, session: SessionReference) -> bool {
        let Some(_) = self.model.open().snapshot() else {
            let asks = self.close_move_pickers();
            if !asks.is_empty() {
                self.reply(asks);
            }
            self.model.say("Open a session to move it".to_owned());
            return false;
        };
        self.model.clear_composer_line();
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.composer.focused = false;
        self.pickers.workspace_menu = None;
        self.close_model_picker_state();
        self.model.workspace_picker_mut().close();
        self.close_directory_browser();
        let mut asks = Vec::new();
        if let Some(ask) = self.dialogs.close_all() {
            asks.push(ask);
        }
        for surface in [
            WorkspaceResolutionSurface::WorktreeList,
            WorkspaceResolutionSurface::WorktreeSelection,
            WorkspaceResolutionSurface::MovePicker,
            WorkspaceResolutionSurface::MoveWorkspace,
        ] {
            if self.model.resolutions_mut().cancel(surface) {
                asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    surface,
                )));
            }
        }
        let origin = session.origin.clone();
        self.model
            .worktree_picker_mut()
            .open(DestinationPurpose::Move { session });
        if let Some(ask) = self.read_move_picker_ask(origin) {
            asks.push(ask);
        }
        self.reply(asks);
        true
    }

    /// Builds a `WorkspaceResolutionSurface::MovePicker` ask for the open Session's Repository on `origin`.
    pub(crate) fn read_move_picker_ask(&mut self, origin: Origin) -> Option<Ask> {
        let snapshot = self.model.open().snapshot()?;
        let request = ResolveWorkspaceRequest {
            checkout_id: None,
            remembered_execution_directory: Some(snapshot.session.execution_directory.clone()),
            workspace_id: Some(snapshot.session.workspace.id.clone()),
            base: None,
            path: snapshot.session.workspace.path.clone(),
        };
        let surface = WorkspaceResolutionSurface::MovePicker;
        let request_id = self.model.resolutions_mut().begin(surface);
        Some(Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin,
            surface,
            request_id,
            request,
        }))
    }

    /// Swaps the Move Picker's contents for the Workspace Picker, keeping the Move Picker stepped aside for Esc.
    pub(super) fn open_move_workspace_picker(&mut self, purpose: DestinationPurpose) {
        self.model.worktree_picker_mut().step_aside();
        self.pickers.workspace_menu = None;
        let request = self.model.open_workspace_picker(purpose);
        self.pickers.workspace_search = TextEdit::new("");
        self.pickers.workspace_search.focused = true;
        self.reply(vec![Ask::Runtime(RuntimeRequest::ListWorkspaces(request))]);
    }

    /// Closes every picker belonging to a Move chain and cancels any pending Move resolutions, leaving Landing pickers
    /// untouched.
    pub(crate) fn close_move_pickers(&mut self) -> Vec<Ask> {
        let mut asks = Vec::new();
        for surface in [
            WorkspaceResolutionSurface::MovePicker,
            WorkspaceResolutionSurface::MoveWorkspace,
        ] {
            if self.model.resolutions_mut().cancel(surface) {
                asks.push(Ask::Runtime(RuntimeRequest::CancelWorkspaceResolution(
                    surface,
                )));
            }
        }
        let moving =
            |purpose: Option<&DestinationPurpose>| purpose.is_some_and(DestinationPurpose::is_move);
        if moving(self.model.worktree_picker().purpose()) {
            self.model.worktree_picker_mut().close();
        }
        if moving(self.model.workspace_picker().purpose()) {
            self.pickers.workspace_menu = None;
            self.model.workspace_picker_mut().close();
        }
        if moving(self.model.directory_browser().purpose()) {
            self.close_directory_browser();
        }
        asks
    }

    /// Closes the pickers choosing where a Session of `origin` is to Move, which no longer lets this side Move it.
    pub(crate) fn let_go_of_moves_on(&mut self, origin: &Origin) -> Vec<Ask> {
        let moves_there = [
            self.model.worktree_picker().purpose(),
            self.model.workspace_picker().purpose(),
            self.model.directory_browser().purpose(),
        ]
        .into_iter()
        .flatten()
        .any(|purpose| {
            matches!(purpose, DestinationPurpose::Move { session } if &session.origin == origin)
        });
        if !moves_there {
            return Vec::new();
        }
        let asks = self.close_move_pickers();
        self.set_model_focus(FocusedSurface::Main);
        self.composer.focused = true;
        asks
    }

    /// Says why a Move choice was refused in whichever picker asked (Directory Browser stands over Workspace Picker).
    pub(crate) fn refuse_move_choice(&mut self, refusal: String) {
        if self.model.directory_browser().is_open() {
            self.model.directory_browser_mut().refuse(refusal);
        } else {
            self.model.workspace_picker_mut().refuse(refusal);
        }
    }

    /// Where the open Session currently works, if hydrated.
    pub(super) fn open_session_directory(&self) -> Option<PathBuf> {
        self.model
            .open()
            .snapshot()
            .map(|snapshot| snapshot.session.execution_directory.path.clone())
    }

    /// Moves `session` to a Worktree chosen in the Move Picker. Choosing the Worktree the Session already stands in
    /// asks for its current Execution Directory (so a Session beneath the root stays put, and a waiting Move cancels).
    pub(super) fn move_to_worktree(&mut self, session: SessionReference, choice: WorktreeChoice) {
        if let WorktreeChoice::Checkout(checkout) = &choice
            && self.model.worktree_picker().current_checkout() == Some(&checkout.association.id)
            && let Some(directory) = self.open_session_directory()
        {
            self.issue_move_to(session, directory);
            return;
        }
        if let Some(reason) = self.model.worktree_picker().refusal(&choice) {
            self.model.worktree_picker_mut().refuse(reason);
            return;
        }
        match choice {
            WorktreeChoice::New => {
                let Some(directory) = self.model.worktree_picker().repository_directory() else {
                    return;
                };
                self.issue_move(session, MoveDestination::NewWorktree { directory });
            }
            WorktreeChoice::Checkout(checkout) => {
                self.issue_move_to(session, checkout.association.root);
            }
        }
    }

    /// Resolves a Workspace (or bare Repository in the Directory Browser) chosen as a Move destination.
    pub(super) fn resolve_move_workspace(
        &mut self,
        origin: Origin,
        request: ResolveWorkspaceRequest,
    ) {
        let surface = WorkspaceResolutionSurface::MoveWorkspace;
        let request_id = self.model.resolutions_mut().begin(surface);
        self.reply(vec![Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin,
            surface,
            request_id,
            request,
        })]);
    }

    /// Acts on a Workspace resolved for a Move: asks which Worktree for a bare Repository, refuses an unavailable or
    /// unknown Workspace inside the picker that asked, or sends the Move to the Server.
    pub(crate) fn move_to_resolved_workspace(&mut self, context: ResolvedWorkspace) -> Vec<Ask> {
        let Some(DestinationPurpose::Move { session }) = self
            .model
            .directory_browser()
            .purpose()
            .or(self.model.workspace_picker().purpose())
            .cloned()
        else {
            return Vec::new();
        };
        match (&context.execution_status, &context.execution_directory) {
            (ExecutionDirectoryStatus::RequiresWorkingCopy, _) => {
                self.pickers.workspace_menu = None;
                self.model.workspace_picker_mut().step_aside();
                self.model
                    .worktree_picker_mut()
                    .ask_which(DestinationPurpose::Move { session }, context);
                Vec::new()
            }
            (ExecutionDirectoryStatus::Unavailable { reason }, _) => {
                self.refuse_move_choice(reason.clone());
                Vec::new()
            }
            (ExecutionDirectoryStatus::Available, None) => {
                self.refuse_move_choice("That workspace names no directory to work in".to_owned());
                Vec::new()
            }
            (ExecutionDirectoryStatus::Available, Some(directory)) => {
                let path = directory.path.clone();
                self.issue_move_asks(session, MoveDestination::Directory { path })
            }
            (ExecutionDirectoryStatus::Unknown, _) => {
                self.refuse_move_choice(
                    "That workspace stands in a way this Shaman does not know".to_owned(),
                );
                Vec::new()
            }
        }
    }

    /// Closes the Move Picker chain, restores keys to the composer, and asks `session`'s Server to Move it.
    pub(super) fn issue_move_asks(
        &mut self,
        session: SessionReference,
        destination: MoveDestination,
    ) -> Vec<Ask> {
        let mut asks = self.close_move_pickers();
        self.set_model_focus(FocusedSurface::Main);
        self.composer.focused = true;
        let applied = self.apply(ClientEvent::Reader(ReaderAct::MoveTo {
            session,
            destination,
        }));
        asks.extend(owed::owed(applied));
        asks
    }

    /// Asks `session`'s Server to Move it to `destination` and replies immediately.
    pub(super) fn issue_move(&mut self, session: SessionReference, destination: MoveDestination) {
        let asks = self.issue_move_asks(session, destination);
        self.reply(asks);
    }

    /// Asks `session`'s Server to Move it to `path` and replies immediately.
    pub(super) fn issue_move_to(&mut self, session: SessionReference, path: PathBuf) {
        self.issue_move(session, MoveDestination::Directory { path });
    }

    /// Follows a Move that applied to the open Session: keeps a Sidebar narrowed to `left` following the Session to
    /// its new Workspace, and refreshes any open Move Picker. The Landing stays where it is.
    pub(crate) fn follow_open_session_move(&mut self, left: &WorkspaceId, asks: &mut Vec<Ask>) {
        if let Some(DestinationPurpose::Move { session }) =
            self.model.worktree_picker().purpose().cloned()
        {
            self.model.worktree_picker_mut().await_move_reading();
            if let Some(ask) = self.read_move_picker_ask(session.origin) {
                asks.push(ask);
            }
        }
        if self.model.open_session_is_subagent() {
            return;
        }
        let Some(workspace) = self
            .model
            .open()
            .snapshot()
            .map(|snapshot| snapshot.session.workspace.clone())
        else {
            return;
        };
        let origin = self.model.open_origin().clone();
        self.model
            .sidebar_mut()
            .follow_move(&origin, left, workspace);
    }
}
