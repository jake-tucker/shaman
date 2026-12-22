//! The Workspace Picker dialog and its inline Description editor.

use rune::{
    Cursor, El, Key, KeyEvent, PointerPress, ScrollSpec, TextEdit, Tx, auto_grow, col, el, icon,
    row, text, text_input,
};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, MenuItem, Spinner, context_menu};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey};
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::DirectoryBrowserProvenance;
use shaman_client_model::landing::LandedBy;
use shaman_client_model::workspace_picker::{
    DescriptionEdit, WorkspacePickerChoice, WorkspacePickerRowKind,
};
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::MAX_WORKSPACE_DESCRIPTION_CHARS;

use super::{
    DIALOG_MAX_HEIGHT, DIALOG_WIDTH, DialogFrame, WorkspaceRowMenu, badge, bare, chord, dialog,
    list_step, sync_edit,
};
use crate::chords::{bare_chord, button_label_with_key, format_chord};
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

/// What the Workspace Picker dialog is titled.
pub(crate) const TITLE: &str = "Switch workspace";

/// What the Browse row reads while no search query is typed.
pub(crate) const BROWSE: &str = "Browse directories…";

/// What the button and menu entry to edit a Workspace's Description read.
pub(crate) const EDIT_DESCRIPTION: &str = "Edit description";

/// What the menu entry to choose a Workspace's Icon reads.
pub(crate) const CHOOSE_ICON: &str = "Choose icon";

/// Draws the Workspace Picker (or its Description editor while open) into `layer`.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let picker = window.model.workspace_picker();
    let machine = picker.origin().remote_name();
    let unreachable = window.model.connection().is_unreachable(picker.origin());
    let no_browsing = window.model.why_browsing_not_allowed(picker.origin());
    let banner =
        crate::unreachable::dialog_banner(window, picker.origin(), "workspace-picker", kit);
    if let Some(editor) = picker.description_editor() {
        let saving = editor.saving;
        let over = editor.kept_chars > MAX_WORKSPACE_DESCRIPTION_CHARS;
        let read_only = window.model.access_on(editor.origin).why_not_operated();
        let savable = !(saving || over || unreachable || read_only.is_some());
        let title = format!("Describe {}", editor.name);
        let status = if saving {
            ("Saving…".to_owned(), kit.c.text_muted)
        } else if let Some(why) = read_only.or_else(|| editor.error.map(str::to_owned)) {
            (why, kit.c.danger.fg)
        } else if editor.kept_chars == 0 {
            (
                "Save it blank to let Shaman describe it".to_owned(),
                kit.c.text_muted,
            )
        } else if over {
            (
                format!(
                    "{}/{MAX_WORKSPACE_DESCRIPTION_CHARS} · over the limit",
                    editor.kept_chars
                ),
                kit.c.danger.fg,
            )
        } else {
            (
                format!("{}/{MAX_WORKSPACE_DESCRIPTION_CHARS}", editor.kept_chars),
                kit.c.text_muted,
            )
        };

        let field = text_input(&window.pickers.description_edit, kit.ty.body)
            .key("workspace-description-input")
            .label(title.clone())
            .placeholder("Describe this workspace", kit.c.text_faint)
            .color(kit.c.text_base)
            .w_full()
            .min_w(0.0)
            .autofocus()
            .on_edit(|window: &mut Window| &mut window.pickers.description_edit)
            .on_input_change(|window: &mut Window, _| {
                let text = window.pickers.description_edit.text.clone();
                window
                    .model
                    .workspace_picker_mut()
                    .set_description_text(&text);
            });

        let body = vec![
            col()
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .child(
                    col()
                        .w_full()
                        .padding(10.0)
                        .radius(8.0)
                        .fill(kit.c.bg_base)
                        .border(1.0, kit.c.border_base)
                        .child(auto_grow(field, 2, 6)),
                )
                .child(
                    text(status.0)
                        .key("workspace-description-status")
                        .font(kit.ty.small)
                        .color(status.1)
                        .wrap(),
                ),
        ];

        let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
        let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
        let footer = row()
            .key("workspace-description-footer")
            .w_full()
            .px(16.0)
            .py(12.0)
            .gap(8.0)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base)
            .child(el().grow(1.0))
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(saving)
                    .label_with(button_label_with_key("Cancel", esc_hint))
                    .on_press(Window::cancel_workspace_description)
                    .build(kit)
                    .key("workspace-description-cancel"),
            )
            .child(
                Button::new("Save")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small)
                    .disabled(!savable)
                    .label_with(button_label_with_key("Save", enter_hint))
                    .on_press(Window::save_workspace_description)
                    .build(kit)
                    .key("workspace-description-save"),
            );

        dialog(
            DialogFrame {
                prefix: "workspace-picker",
                platform: window.platform,
                title: &title,
                machine,
                banner,
                max_width: DIALOG_WIDTH,
                max_height: DIALOG_MAX_HEIGHT,
                height: None,
                dismiss_disabled: saving,
                dismiss: |w, _| w.cancel_workspace_description(),
                key_preview: Some(description_key),
                body,
                footer: Some(footer),
            },
            kit,
            layer,
        );
        return;
    }

    let c = &kit.c;
    let rows = picker.rows();

    let search_field = text_input(&window.pickers.workspace_search, kit.ty.body)
        .key("workspace-picker-search")
        .label("Search workspaces")
        .placeholder("Search workspaces", c.text_faint)
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .autofocus()
        .on_edit(|window: &mut Window| &mut window.pickers.workspace_search)
        .on_input_change(|window: &mut Window, _| {
            let query = window.pickers.workspace_search.text.clone();
            window.model.workspace_picker_mut().set_query(&query);
        });

    let search_box = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(icon(kit.glyph.search, 14.0).color(c.icon_muted))
        .child(search_field);

    let mut body = vec![search_box];

    if let Some(error) = picker.error() {
        body.push(
            row()
                .key("workspace-picker-error")
                .w_full()
                .px(14.0)
                .py(8.0)
                .fill(c.danger.bg)
                .child(
                    text(error.to_owned())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }
    if let Some(refusal) = picker.refusal() {
        body.push(
            row()
                .key("workspace-picker-refusal")
                .w_full()
                .px(14.0)
                .py(8.0)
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
                .key("workspace-picker-reading")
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

    let list_content = if picker.is_loading() {
        row()
            .key("workspace-picker-loading")
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .center_y()
            .child(Spinner::new().size(14.0).build(kit))
            .child(
                text("Loading workspaces…")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
    } else if rows.is_empty() {
        row()
            .key("workspace-picker-empty")
            .w_full()
            .padding(16.0)
            .child(
                text("No workspaces found")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
    } else {
        let mut list = col().w_full().py(4.0).gap(2.0);
        for (index, item) in rows.into_iter().enumerate() {
            let selected = item.selected;
            match item.kind {
                WorkspacePickerRowKind::Browse => {
                    let disabled = unreachable || no_browsing.is_some();
                    let mut browse_row = row()
                        .key("workspace-picker-browse")
                        .role("option")
                        .label(BROWSE)
                        .description(no_browsing.clone().unwrap_or_default())
                        .disabled(disabled)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .child(icons::glyph(shaman_icons::FOLDER, 14.0, c.icon_muted))
                        .child(
                            text(BROWSE)
                                .font(kit.ty.ui_medium)
                                .color(if disabled { c.text_muted } else { c.text_base })
                                .truncate()
                                .min_w(0.0),
                        )
                        .children(no_browsing.clone().map(|why| {
                            crate::restricted::note("workspace-picker-browse-why", why, kit)
                        }));
                    if !disabled {
                        browse_row = browse_row
                            .hover_fill(c.hover)
                            .cursor(Cursor::Pointer)
                            .on_press(|window: &mut Window| {
                                let purpose = window
                                    .model
                                    .workspace_picker()
                                    .purpose()
                                    .cloned()
                                    .unwrap_or(DestinationPurpose::Landing(LandedBy::Choice));
                                window.open_directory_browser(
                                    DirectoryBrowserProvenance::FromWorkspacePicker(purpose),
                                );
                            });
                    }
                    if selected {
                        browse_row = browse_row.fill(c.layer_02);
                    }
                    list = list.child(browse_row);
                }
                WorkspacePickerRowKind::Workspace(entry) => {
                    let unavailable = entry.unavailable.is_some();
                    let glyph = entry.icon.unwrap_or(shaman_icons::FOLDER);
                    let id_press = entry.workspace_id.clone();
                    let id_menu = entry.workspace_id.clone();
                    let key = format!("workspace-picker-row-{index}");
                    let name_color = if unavailable || unreachable {
                        c.text_muted
                    } else {
                        c.text_base
                    };
                    let mut line = row()
                        .key(key.clone())
                        .role("option")
                        .label(entry.name.clone())
                        .disabled(unreachable)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .on_secondary_press(move |window: &mut Window, at: PointerPress, _| {
                            window
                                .model
                                .workspace_picker_mut()
                                .select_workspace(&id_menu);
                            window.pickers.workspace_menu = Some(WorkspaceRowMenu {
                                workspace_id: id_menu.clone(),
                                at: (at.x, at.y),
                            });
                        })
                        .child(icons::glyph(glyph, 14.0, c.icon_muted))
                        .child(
                            text(entry.name.clone())
                                .key(format!("{key}-name"))
                                .font(kit.ty.ui_medium)
                                .color(name_color)
                                .truncate()
                                .min_w(0.0),
                        );
                    if !unreachable {
                        line = line.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window
                                    .model
                                    .workspace_picker_mut()
                                    .select_workspace(&id_press);
                                window.activate_workspace_picker_selection();
                            },
                        );
                    }
                    if selected {
                        line = line.fill(c.layer_02);
                    }
                    if entry.label != entry.name {
                        line = line.child(
                            text(entry.label.clone())
                                .key(format!("{key}-root"))
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        );
                    } else {
                        line = line.child(el().grow(1.0));
                    }
                    if entry.current {
                        line =
                            line.child(badge("current", false, kit).key(format!("{key}-current")));
                    }
                    if entry.bare {
                        line = line.child(badge("bare", false, kit).key(format!("{key}-bare")));
                    }
                    if unavailable {
                        line = line.child(
                            badge("unavailable", true, kit).key(format!("{key}-unavailable")),
                        );
                    }
                    list = list.child(line);
                }
            }
        }
        list
    };

    let scrollable_list = col()
        .key("workspace-picker-list")
        .role("listbox")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(6.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list_content);

    let mut menu_layer = Vec::new();
    let list_with_menu = row_menu(window, scrollable_list, kit, &mut menu_layer);
    body.push(list_with_menu);

    let footer = if picker.selected_target().is_some() {
        let description = picker.selected_description();
        let (desc_text, desc_color) = match description {
            Some(description) if !description.trim().is_empty() => (description, c.text_muted),
            _ => ("No description".to_owned(), c.text_faint),
        };
        let edit_hint = format_chord(window.platform, ModelChord::primary('e'));
        Some(
            row()
                .key("workspace-picker-description-section")
                .w_full()
                .px(14.0)
                .py(10.0)
                .gap(10.0)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                .child(
                    text(desc_text)
                        .key("workspace-picker-description")
                        .font(kit.ty.small)
                        .color(desc_color)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    Button::new(EDIT_DESCRIPTION)
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .disabled(unreachable)
                        .label_with(button_label_with_key(EDIT_DESCRIPTION, edit_hint))
                        .on_press(Window::open_workspace_description_editor)
                        .build(kit)
                        .key("workspace-picker-edit-description")
                        .preserve_focus_on_press(true),
                ),
        )
    } else {
        None
    };

    let title = if picker.purpose().is_some_and(DestinationPurpose::is_move) {
        super::worktree::MOVE_TITLE
    } else {
        TITLE
    };

    dialog(
        DialogFrame {
            prefix: "workspace-picker",
            platform: window.platform,
            title,
            machine,
            banner,
            max_width: DIALOG_WIDTH,
            max_height: DIALOG_MAX_HEIGHT,
            height: Some(420.0),
            dismiss_disabled: false,
            dismiss: |w, _| w.escape_workspace_picker(),
            key_preview: Some(picker_key),
            body,
            footer,
        },
        kit,
        layer,
    );
    // Keep the Workspace row's context menu above the dialog's own scrim and panel so pointer presses reach it.
    layer.extend(menu_layer);
}

/// Wraps the Workspace Picker list with the secondary-press context menu ("Choose icon" and "Edit description").
fn row_menu(window: &Window, list: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let menu = window.pickers.workspace_menu.as_ref();
    let point = menu.map(|menu| PointerPress {
        x: menu.at.0,
        y: menu.at.1,
    });
    let mut built = context_menu("workspace-row-menu", list, point)
        .label("Workspace")
        .min_width(180.0)
        // Dismissal through `on_close_tx`, as `sessions/menu.rs` does.
        .on_close_tx(|window: &mut Window, _| window.pickers.workspace_menu = None);
    if let Some(menu) = menu {
        let icon_workspace_id = menu.workspace_id.clone();
        let describe_workspace_id = menu.workspace_id.clone();
        let origin = window.model.workspace_picker().origin().clone();
        let refused = window.model.acts_on_origin_are_refused(&origin);
        built = built
            .item(
                MenuItem::new(CHOOSE_ICON)
                    .key("workspace-row-menu-icon")
                    .disabled(refused)
                    .on_select(move |window: &mut Window| {
                        window.pickers.workspace_menu = None;
                        window
                            .model
                            .workspace_picker_mut()
                            .select_workspace(&icon_workspace_id);
                        window
                            .open_workspace_icon_picker(origin.clone(), icon_workspace_id.clone());
                    }),
            )
            .item(
                MenuItem::new(EDIT_DESCRIPTION)
                    .key("workspace-row-menu-describe")
                    .disabled(refused)
                    .on_select(move |window: &mut Window| {
                        window.pickers.workspace_menu = None;
                        window
                            .model
                            .workspace_picker_mut()
                            .select_workspace(&describe_workspace_id);
                        window.open_workspace_description_editor();
                    }),
            );
    }
    built
        .build(kit, layer)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
}

/// Keys while the Workspace Picker stands (search field holding focus).
fn picker_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        window.escape_workspace_picker();
        return true;
    }
    if let Some(delta) = list_step(window.platform, ev) {
        if delta < 0 {
            window.model.workspace_picker_mut().select_previous();
        } else {
            window.model.workspace_picker_mut().select_next();
        }
        return true;
    }
    if bare(ev.mods) {
        match ev.key {
            Key::PageUp => {
                window.model.workspace_picker_mut().page_previous();
                return true;
            }
            Key::PageDown => {
                window.model.workspace_picker_mut().page_next();
                return true;
            }
            Key::Enter => {
                window.activate_workspace_picker_selection();
                return true;
            }
            _ => {}
        }
    }
    if chord(window, ev, "mod+e") {
        window.open_workspace_description_editor();
        return true;
    }
    if chord(window, ev, "mod+o") {
        if let Some(why) = window
            .model
            .why_browsing_not_allowed(window.model.workspace_picker().origin())
        {
            window.model.workspace_picker_mut().refuse(why);
        } else if !window.refuse_dialog_act_if_unreachable() {
            let purpose = window
                .model
                .workspace_picker()
                .purpose()
                .cloned()
                .unwrap_or(DestinationPurpose::Landing(LandedBy::Choice));
            window.open_directory_browser(DirectoryBrowserProvenance::FromWorkspacePicker(purpose));
        }
        return true;
    }
    false
}

/// Keys while the Description editor stands inside the Workspace Picker dialog.
fn description_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let saving = window
        .model
        .workspace_picker()
        .description_editor()
        .is_some_and(|editor| editor.saving);
    if ev.key == Key::Escape {
        if !saving {
            window.cancel_workspace_description();
        }
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        if !saving {
            window.save_workspace_description();
        }
        return true;
    }
    false
}

impl Window {
    /// Dismisses the Workspace Picker: closes any row context menu, or when opened for a Move steps back to the Move
    /// Picker (cancelling any in-flight `MoveWorkspace` resolution), or closes back to the composer otherwise.
    pub(crate) fn escape_workspace_picker(&mut self) {
        if self.pickers.workspace_menu.is_some() {
            self.pickers.workspace_menu = None;
            return;
        }
        let moving = self
            .model
            .workspace_picker()
            .purpose()
            .is_some_and(DestinationPurpose::is_move);
        if moving {
            self.model.workspace_picker_mut().close();
            self.pickers.workspace_search.focused = false;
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
            self.model.worktree_picker_mut().step_back();
        } else {
            self.close_pickers_and_focus_composer();
        }
    }

    /// Activates the currently highlighted row in the Workspace Picker.
    pub(super) fn activate_workspace_picker_selection(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let purpose = self
            .model
            .workspace_picker()
            .purpose()
            .cloned()
            .unwrap_or(DestinationPurpose::Landing(LandedBy::Choice));
        let Some(choice) = self.model.workspace_picker_mut().offer_selected() else {
            return;
        };
        // A Workspace to begin in is stood in as it is listed; anything else is asked after.
        let asks_there = match &choice {
            WorkspacePickerChoice::Browse => true,
            WorkspacePickerChoice::Workspace(_) => purpose.is_move(),
            WorkspacePickerChoice::Refused(_) => false,
        };
        if asks_there
            && let Some(why) = self
                .model
                .why_browsing_not_allowed(self.model.workspace_picker().origin())
        {
            self.model.workspace_picker_mut().refuse(why);
            return;
        }
        match choice {
            WorkspacePickerChoice::Browse => {
                self.open_directory_browser(DirectoryBrowserProvenance::FromWorkspacePicker(
                    purpose,
                ));
            }
            WorkspacePickerChoice::Workspace(workspace) => match purpose {
                DestinationPurpose::Landing(landed_by) => {
                    let request = self
                        .model
                        .landing()
                        .workspace_request(self.model.landing_origin(), &workspace);
                    self.land_in_chosen_workspace(workspace, request, landed_by);
                }
                DestinationPurpose::Move { session } => {
                    let request = self
                        .model
                        .landing()
                        .workspace_request(&session.origin, &workspace);
                    self.resolve_move_workspace(session.origin, request);
                }
            },
            WorkspacePickerChoice::Refused(reason) => {
                self.model.workspace_picker_mut().refuse(reason);
            }
        }
    }

    /// Opens the Description editor for the focused Workspace in the Workspace Picker.
    pub(crate) fn open_workspace_description_editor(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let access = self.model.access_on(self.model.workspace_picker().origin());
        if let Some(why) = access.why_not_operated() {
            self.model.workspace_picker_mut().refuse(why);
            return;
        }
        self.pickers.workspace_menu = None;
        let Some((origin, workspace_id)) = self.model.workspace_picker().selected_target() else {
            return;
        };
        if self
            .model
            .workspace_picker_mut()
            .open_description_editor(origin, workspace_id)
        {
            let initial = self
                .model
                .workspace_picker()
                .description_editor()
                .map(|editor| editor.text.to_owned())
                .unwrap_or_default();
            self.pickers.description_edit = TextEdit::new(initial);
            self.pickers.description_edit.focused = true;
        }
    }

    /// Cancels the Description editor unless a save is in flight, returning keys to the search field.
    pub(crate) fn cancel_workspace_description(&mut self) {
        if self
            .model
            .workspace_picker()
            .description_editor()
            .is_some_and(|editor| editor.saving)
        {
            return;
        }
        self.model.workspace_picker_mut().cancel_description();
        self.search_workspaces_again();
    }

    /// Returns the keys to the Workspace Picker's search field, the Description editor having closed over it.
    fn search_workspaces_again(&mut self) {
        let query = self.model.workspace_picker().query().to_owned();
        sync_edit(&mut self.pickers.workspace_search, &query);
        self.pickers.workspace_search.focused = true;
    }

    /// Closes the Description editor over a Workspace of `origin`, which no longer lets this side change one, unless
    /// something was written in it: that stays, saying why it cannot be saved.
    pub(crate) fn let_go_of_description_on(&mut self, origin: &shaman_protocol::Origin) {
        if self
            .model
            .workspace_picker_mut()
            .let_go_of_description_on(origin)
        {
            self.search_workspaces_again();
        }
    }

    /// Submits the Description editor draft to its Workspace's Origin.
    pub(crate) fn save_workspace_description(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        // The editor says why already.
        let takes_none = self
            .model
            .workspace_picker()
            .description_editor()
            .is_some_and(|editor| !self.model.access_on(editor.origin).operates());
        if takes_none {
            return;
        }
        let Some(DescriptionEdit {
            origin,
            workspace_id,
            path,
            text: description,
        }) = self.model.workspace_picker_mut().save_description()
        else {
            return;
        };
        self.reply(vec![Ask::Runtime(
            RuntimeRequest::SetWorkspaceDescription {
                origin,
                workspace_id,
                path,
                description,
            },
        )]);
    }
}
