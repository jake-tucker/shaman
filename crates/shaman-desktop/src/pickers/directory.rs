//! The Directory Browser dialog: path field with way up, indented directory tree, hidden-entries toggle, and a primary
//! button naming the directory it would start in.

use rune::{Cursor, El, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::checkouts_and_paths::{
    CheckoutStateForm, CheckoutStateLabel, CheckoutStateReading, workspace_icon,
};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey, Modifiers};
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::{
    ChosenDirectory, DirectoryBrowserProvenance, DirectoryBrowserRowKind, DirectoryListingAsk,
    RowKey,
};
use shaman_client_model::keys::FocusedSurface;
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{CheckoutKind, DirectorySourceControl, Workspace};

use super::{
    DIALOG_MAX_HEIGHT, DIALOG_WIDTH, DialogFrame, badge, bare, dialog, list_step, sync_edit,
};
use crate::chords::{bare_chord, button_label_with_key, format_chord, matches_tx};
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

/// What the Directory Browser dialog is titled.
pub(crate) const TITLE: &str = "Browse for a workspace";

/// What the Directory Browser dialog is titled when choosing a workspace root during onboarding.
pub(crate) const ONBOARDING_TITLE: &str = "Choose a workspace root";

/// Draws the Directory Browser dialog into `layer`.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let browser = window.model.directory_browser();
    let for_onboarding = browser.opened_from_onboarding();
    let for_list_editor = browser.opened_from_list_editor();
    let machine = if for_onboarding || for_list_editor {
        None
    } else {
        browser.server().remote_name()
    };
    let unreachable = window.model.connection().is_unreachable(browser.server());
    let banner =
        crate::unreachable::dialog_banner(window, browser.server(), "directory-browser", kit);
    let c = &kit.c;

    let up_button = IconButton::new(kit.glyph.chevron_up)
        .variant(IconButtonVariant::Neutral)
        .control_size(ControlSize::Small)
        .label("Up to parent directory")
        .help("Up to parent directory")
        .disabled(!browser.can_go_up() || unreachable)
        .on_press(Window::directory_browser_up)
        .build(kit)
        .key("directory-browser-up")
        .preserve_focus_on_press(true);

    let path_field = text_input(&window.pickers.browser_path, kit.ty.body)
        .key("directory-browser-path")
        .label("Directory path")
        .placeholder("Type a directory path", c.text_faint)
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .autofocus()
        .on_edit(|window: &mut Window| &mut window.pickers.browser_path)
        .on_input_change(|window: &mut Window, _| window.directory_browser_path_edited())
        .on_input_key(path_input_key);

    let path_row = row()
        .key("directory-browser-path-row")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(up_button)
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .px(8.0)
                .py(5.0)
                .radius(6.0)
                .fill(c.bg_base)
                .border(1.0, c.border_base)
                .child(path_field),
        );

    let mut body = vec![path_row];

    if browser.root_is_loading() {
        body.push(
            row()
                .key("directory-browser-loading")
                .w_full()
                .px(14.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .child(Spinner::new().size(13.0).build(kit))
                .child(text("Loading…").font(kit.ty.small).color(c.text_muted)),
        );
    }
    if let Some(refusal) = browser.root_refusal() {
        body.push(
            row()
                .key("directory-browser-root-error")
                .w_full()
                .px(14.0)
                .py(6.0)
                .fill(c.danger.bg)
                .child(
                    text(refusal.to_owned())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(refusal) = browser.refusal() {
        body.push(
            row()
                .key("directory-browser-refusal")
                .w_full()
                .px(14.0)
                .py(6.0)
                .fill(c.danger.bg)
                .child(
                    text(refusal.to_owned())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }
    if window
        .model
        .resolutions()
        .is_pending(WorkspaceResolutionSurface::MoveWorkspace)
    {
        body.push(
            row()
                .key("directory-browser-reading")
                .w_full()
                .px(14.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .child(Spinner::new().size(13.0).build(kit))
                .child(
                    text("Reading that workspace…")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        );
    }

    let root_name = if browser.stands_on_drive_list() {
        "Drives".to_owned()
    } else {
        window
            .model
            .checkouts_and_paths()
            .workspace_name(browser.server(), browser.root())
    };
    let paths = window
        .model
        .checkouts_and_paths()
        .paths_for(browser.server());
    let known: Vec<Workspace> = window
        .model
        .workspace_picker()
        .listed_workspaces(browser.server());
    let current_workspace_id = window
        .model
        .directory_browser_workspace()
        .map(|workspace| &workspace.id);

    let mut tree_rows = col().w_full().py(4.0).gap(2.0);
    for (index, item) in browser.rows().into_iter().enumerate() {
        let indent = (item.depth as f32) * 16.0;
        match item.kind {
            DirectoryBrowserRowKind::Directory {
                name,
                key,
                opened,
                focused,
                source_control,
            } => {
                let display_name = name.unwrap_or_else(|| root_name.clone());
                let matched_workspace = known
                    .iter()
                    .find(|workspace| workspace.path == key.directory());
                let is_current = matched_workspace
                    .is_some_and(|workspace| Some(&workspace.id) == current_workspace_id);
                let glyph = matched_workspace
                    .map(|workspace| workspace_icon(workspace, paths.as_ref()))
                    .unwrap_or(shaman_icons::FOLDER);
                let chevron = if opened {
                    kit.glyph.triangle_down
                } else {
                    kit.glyph.triangle_right
                };
                let row_key = format!("directory-browser-row-{index}");
                let press_key = key.clone();
                let double_key = key.clone();
                let name_color = if unreachable {
                    c.text_muted
                } else {
                    c.text_base
                };
                let mut line = row()
                    .key(row_key.clone())
                    .role("treeitem")
                    .label(display_name.clone())
                    // Pressing a row ends the grace before the loss is drawn, so it still answers while disabled.
                    .aria_disabled(unreachable)
                    .aria_disabled_pressable(true)
                    .w_full()
                    .pl(10.0 + indent)
                    .pr(10.0)
                    .py(6.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .hover_fill(c.hover)
                    .cursor(if unreachable {
                        Cursor::Default
                    } else {
                        Cursor::Pointer
                    })
                    .preserve_focus_on_press(true)
                    .on_press(move |window: &mut Window| {
                        window.directory_browser_press_row(press_key.clone());
                    })
                    .on_double_press(move |window: &mut Window, tx: &mut Tx| {
                        window.directory_browser_double_press_row(double_key.clone(), tx);
                    })
                    .child(icon(chevron, 11.0).color(c.icon_muted))
                    .child(icons::glyph(glyph, 13.0, c.icon_muted))
                    .child(
                        text(display_name)
                            .key(format!("{row_key}-name"))
                            .font(kit.ty.ui_medium)
                            .color(name_color)
                            .truncate()
                            .min_w(0.0),
                    )
                    .child(el().grow(1.0));
                if focused {
                    line = line.fill(c.layer_02);
                }
                if is_current {
                    line = line.child(badge("current", false, kit));
                }
                match source_control {
                    Some(DirectorySourceControl::BareRepository) => {
                        line = line.child(badge("bare", false, kit));
                    }
                    Some(DirectorySourceControl::RepositoryRoot { revision }) => {
                        let reading = CheckoutStateReading {
                            kind: CheckoutKind::Main,
                            revision: revision.as_ref(),
                        };
                        line = line.child(checkout_chip(reading, kit));
                    }
                    Some(DirectorySourceControl::LinkedWorktreeRoot { revision }) => {
                        let reading = CheckoutStateReading {
                            kind: CheckoutKind::Linked,
                            revision: revision.as_ref(),
                        };
                        line = line.child(checkout_chip(reading, kit));
                    }
                    None
                    | Some(DirectorySourceControl::Plain)
                    | Some(DirectorySourceControl::Unknown) => {}
                }
                tree_rows = tree_rows.child(line);
            }
            DirectoryBrowserRowKind::Loading => {
                tree_rows = tree_rows.child(
                    row()
                        .key(format!("directory-browser-row-loading-{index}"))
                        .w_full()
                        .pl(28.0 + indent)
                        .pr(10.0)
                        .py(4.0)
                        .gap(6.0)
                        .center_y()
                        .child(Spinner::new().size(12.0).build(kit))
                        .child(text("Loading…").font(kit.ty.small).color(c.text_muted)),
                );
            }
            DirectoryBrowserRowKind::Refused(reason) => {
                tree_rows = tree_rows.child(
                    row()
                        .key(format!("directory-browser-row-error-{index}"))
                        .w_full()
                        .pl(28.0 + indent)
                        .pr(10.0)
                        .py(4.0)
                        .child(text(reason).font(kit.ty.small).color(c.danger.fg).wrap()),
                );
            }
        }
    }

    body.push(
        col()
            .key("directory-browser-tree")
            .role("tree")
            .label("Directories")
            .focusable(true)
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .px(6.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .on_key(tree_key)
            .child(tree_rows),
    );

    let moving = browser.purpose().is_some_and(DestinationPurpose::is_move);
    let focused_name = browser.focused_directory().map(|dir| {
        window
            .model
            .checkouts_and_paths()
            .workspace_name(browser.server(), dir)
    });
    let (choose_label, choose_enabled) = match focused_name {
        Some(name) if for_onboarding || for_list_editor => (format!("Add {name}"), true),
        Some(name) if moving => (format!("Move to {name}"), true),
        Some(name) => (format!("Start in {name}"), true),
        None => ("Choose a directory".to_owned(), false),
    };

    let showing_hidden = browser.shows_hidden();
    let hidden_label = if showing_hidden {
        "Showing hidden"
    } else {
        "Show hidden"
    };
    let hidden_hint = format_chord(
        window.platform,
        ModelChord::new(ModelKey::Char('h'), Modifiers::ALT),
    );
    let hidden_toggle = Button::new(hidden_label)
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label_with(button_label_with_key(hidden_label, hidden_hint))
        .on_press(Window::directory_browser_toggle_hidden)
        .build(kit)
        .key("directory-browser-hidden")
        .preserve_focus_on_press(true);

    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
    let footer = row()
        .key("directory-browser-footer")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(hidden_toggle)
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .label_with(button_label_with_key("Cancel", esc_hint))
                .on_press(Window::escape_directory_browser)
                .build(kit)
                .key("directory-browser-cancel"),
        )
        .child(
            Button::new(choose_label.clone())
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(!choose_enabled || unreachable)
                .label_with(button_label_with_key(choose_label, enter_hint))
                .on_press(Window::directory_browser_choose_focused)
                .build(kit)
                .key("directory-browser-choose"),
        );

    let title = if for_onboarding {
        ONBOARDING_TITLE
    } else if for_list_editor {
        window.settings.list_browser_title().unwrap_or(TITLE)
    } else if moving {
        super::worktree::MOVE_TITLE
    } else {
        TITLE
    };

    dialog(
        DialogFrame {
            prefix: "directory-browser",
            platform: window.platform,
            title,
            machine,
            banner,
            max_width: DIALOG_WIDTH,
            max_height: DIALOG_MAX_HEIGHT,
            height: Some(440.0),
            dismiss_disabled: false,
            dismiss: Window::escape_directory_browser,
            key_preview: Some(dialog_key),
            body,
            footer: Some(footer),
        },
        kit,
        layer,
    );
}

fn checkout_chip(reading: CheckoutStateReading<'_>, kit: &Kit) -> El {
    let mut chip = row().gap(4.0).center_y();
    if let Some(glyph) = reading.glyph() {
        chip = chip.child(icons::glyph(glyph, 12.0, kit.c.icon_muted));
    }
    chip.child(
        text(CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text())
            .font(kit.ty.small)
            .color(kit.c.text_muted),
    )
}

/// Dialog-level keys that work from both the path field and the tree: Esc, Alt+H, and ↑/↓ (plus ⌃N/⌃P on Mac).
fn dialog_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.escape_directory_browser(tx);
        }
        return true;
    }
    if matches_tx(
        window.platform,
        ev,
        tx,
        ModelChord::new(ModelKey::Char('h'), Modifiers::ALT),
    ) {
        window.directory_browser_toggle_hidden();
        return true;
    }
    if let Some(delta) = list_step(window.platform, ev) {
        if delta < 0 {
            window.model.directory_browser_mut().select_previous();
        } else {
            window.model.directory_browser_mut().select_next();
        }
        return true;
    }
    false
}

/// Keys while the path field holds focus: Return chooses the focused directory, Tab completes a partial filter or
/// lets Rune move focus to the tree.
fn path_input_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Enter && bare(ev.mods) {
        if !tx.key_repeat() {
            window.directory_browser_choose_focused(tx);
        }
        return true;
    }
    if ev.key == Key::Tab && bare(ev.mods) {
        if !window.model.directory_browser().filter().is_empty()
            && window.directory_browser_complete_path()
        {
            return true;
        }
        // Nothing partial typed to complete: let Rune's Tab advance focus to the tree.
        return false;
    }
    false
}

/// Keys while the directory tree holds focus: → steps in, ← goes up, Space toggles open/close, Return chooses.
fn tree_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !bare(ev.mods) {
        return false;
    }
    match &ev.key {
        Key::Right => {
            window.directory_browser_enter_focused();
            true
        }
        Key::Left => {
            window.directory_browser_focus_parent();
            true
        }
        Key::Text(s) if s == " " => {
            window.directory_browser_toggle_focused();
            true
        }
        Key::Enter => {
            if !tx.key_repeat() {
                window.directory_browser_choose_focused(tx);
            }
            true
        }
        _ => false,
    }
}

impl Window {
    fn dispatch_directory_ask(&mut self, ask: Option<DirectoryListingAsk>) {
        let Some(ask) = ask else {
            return;
        };
        let origin = self.model.directory_browser().server().clone();
        if self.model.connection().is_unreachable(&origin) {
            self.model.present_recovery_now(&origin);
            return;
        }
        self.reply(vec![Ask::Runtime(RuntimeRequest::ListDirectory {
            origin,
            listing_id: ask.listing_id,
            request: ask.request,
        })]);
    }

    fn sync_browser_path_from_model(&mut self) {
        let field = self.model.directory_browser().field().to_owned();
        if self.pickers.browser_path.text != field {
            sync_edit(&mut self.pickers.browser_path, &field);
        }
    }

    /// Syncs an edit in the path field into the shared `DirectoryBrowser` model and lists any newly entered root.
    pub(super) fn directory_browser_path_edited(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            self.sync_browser_path_from_model();
            return;
        }
        let field = self.pickers.browser_path.text.clone();
        let ask = self.model.directory_browser_mut().set_field(&field);
        self.dispatch_directory_ask(ask);
    }

    /// Completes the path field's partial filter, answering whether the field changed.
    pub(super) fn directory_browser_complete_path(&mut self) -> bool {
        if self.refuse_dialog_act_if_unreachable() {
            return false;
        }
        let (changed, ask) = self.model.directory_browser_mut().complete_field_checked();
        self.sync_browser_path_from_model();
        self.dispatch_directory_ask(ask);
        changed
    }

    /// Steps the Directory Browser root up to its parent directory.
    pub(crate) fn directory_browser_up(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let ask = self.model.directory_browser_mut().go_up();
        self.sync_browser_path_from_model();
        self.dispatch_directory_ask(ask);
    }

    /// Toggles showing hidden directories (`Alt+H`).
    pub(crate) fn directory_browser_toggle_hidden(&mut self) {
        self.model.directory_browser_mut().toggle_hidden();
    }

    /// Single press on a tree row: focuses it and toggles it open or closed.
    pub(super) fn directory_browser_press_row(&mut self, key: RowKey) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let ask = self.model.directory_browser_mut().toggle_row(key);
        self.sync_browser_path_from_model();
        self.dispatch_directory_ask(ask);
    }

    /// Double press on a tree row: focuses and chooses that directory.
    pub(super) fn directory_browser_double_press_row(&mut self, key: RowKey, tx: &mut Tx) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let _ = self.model.directory_browser_mut().focus_row(key.clone());
        if self.model.directory_browser().focused() == &key {
            self.directory_browser_choose_focused(tx);
        }
    }

    /// Steps into the focused directory (`→` in tree).
    pub(super) fn directory_browser_enter_focused(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let ask = self.model.directory_browser_mut().enter_focused();
        self.sync_browser_path_from_model();
        self.dispatch_directory_ask(ask);
    }

    /// Moves focus to the parent directory or closes an open focused directory (`←` in tree).
    pub(super) fn directory_browser_focus_parent(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let ask = self.model.directory_browser_mut().focus_parent();
        self.sync_browser_path_from_model();
        self.dispatch_directory_ask(ask);
    }

    /// Toggles the focused directory open or closed (`Space` in tree).
    pub(super) fn directory_browser_toggle_focused(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let ask = self.model.directory_browser_mut().toggle_focused();
        self.sync_browser_path_from_model();
        self.dispatch_directory_ask(ask);
    }

    /// Chooses the currently focused directory (`Return` or the primary button).
    pub(crate) fn directory_browser_choose_focused(&mut self, tx: &mut Tx) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        if self
            .model
            .directory_browser()
            .purpose()
            .is_some_and(DestinationPurpose::is_move)
            && self.model.directory_browser().focused_is_bare()
        {
            let origin = self.model.directory_browser().server().clone();
            let request = self.model.directory_browser().focused_resolution();
            self.resolve_move_workspace(origin, request);
            return;
        }
        let Some((provenance, chosen)) = self.model.directory_browser_mut().choose_focused() else {
            return;
        };
        let purpose = match provenance {
            DirectoryBrowserProvenance::Standalone(purpose) => purpose,
            DirectoryBrowserProvenance::FromWorkspacePicker(purpose) => {
                self.pickers.workspace_menu = None;
                self.model.workspace_picker_mut().close();
                purpose
            }
            DirectoryBrowserProvenance::FromMovePicker(purpose) => {
                self.model.worktree_picker_mut().close();
                purpose
            }
            DirectoryBrowserProvenance::FromOnboarding => {
                self.onboarding_choose_root_directory(chosen.path);
                return;
            }
            DirectoryBrowserProvenance::FromListEditor => {
                self.pickers.browser_path.focused = false;
                self.settings_choose_list_directory(chosen.path, tx);
                return;
            }
        };
        self.conclude_directory(purpose, chosen);
    }

    fn conclude_directory(&mut self, purpose: DestinationPurpose, chosen: ChosenDirectory) {
        match purpose {
            DestinationPurpose::Landing(landed_by) => {
                self.land_in_chosen_directory(chosen, landed_by)
            }
            DestinationPurpose::Move { session } => self.issue_move_to(session, chosen.path),
        }
    }

    /// Dismisses the Directory Browser: returns to the Workspace Picker, Move Picker, Onboarding, or Settings
    /// `TextList` `Browse…` button when opened from one, or closes back to the composer otherwise.
    pub(crate) fn escape_directory_browser(&mut self, tx: &mut Tx) {
        if self
            .model
            .resolutions_mut()
            .cancel(WorkspaceResolutionSurface::MoveWorkspace)
        {
            self.reply(vec![Ask::Runtime(
                RuntimeRequest::CancelWorkspaceResolution(
                    WorkspaceResolutionSurface::MoveWorkspace,
                ),
            )]);
        }
        match self.model.directory_browser_mut().close() {
            Some(DirectoryBrowserProvenance::FromWorkspacePicker(_)) => {
                self.model.workspace_picker_mut().step_back();
                let query = self.model.workspace_picker().query().to_owned();
                sync_edit(&mut self.pickers.workspace_search, &query);
                self.pickers.workspace_search.focused = true;
            }
            Some(DirectoryBrowserProvenance::FromMovePicker(_)) => {
                self.model.worktree_picker_mut().step_back();
            }
            Some(DirectoryBrowserProvenance::FromOnboarding) => {}
            Some(DirectoryBrowserProvenance::FromListEditor) => {
                self.pickers.browser_path.focused = false;
                self.settings_cancel_list_directory(tx);
            }
            _ => {
                self.set_model_focus(FocusedSurface::Main);
                self.composer.focused = true;
            }
        }
    }
}
