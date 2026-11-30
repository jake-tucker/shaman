//! The Icon Picker dialog (spec E17): a search field over a two-group grid of the Icon Catalog's glyphs (`Subject`
//! then `Technology`), with the focused glyph's name beneath.
//!
//! Opens for a Session (from its Sidebar row menu or a press on the band's Icon) and for a Workspace (from a secondary
//! press on its row in the Workspace Picker, stepping the Workspace Picker aside while open). A Remote's Icon is not
//! chosen in the desktop app, and because the desktop app always draws Icons, these entry points always stand
//! regardless of the TUI's `appearance.showIcons` Setting.

use rune::{
    Cursor, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, icon, row, text, text_input,
};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::icon_picker::IconPickerTarget;
use shaman_client_runtime::RuntimeRequest;
use shaman_icons::IconGroup;
use shaman_protocol::{Outlook, SessionReference, WorkspaceId};

use crate::chords::{ListStep, bare_chord, format_chord, list_step, tooltip_with_chord};
use crate::composer::bare;
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

/// Title of the Icon Picker dialog.
pub(crate) const TITLE: &str = "Choose icon";

/// Number of glyph cells per row in the Icon Picker grid.
pub(crate) const ICON_GRID_COLUMNS: usize = 12;

/// Number of grid rows stepped on `PageUp` / `PageDown`.
const ICON_GRID_PAGE_ROWS: usize = 4;

/// Width and height of one glyph cell, in points.
const CELL_SIDE: f32 = 38.0;

/// Dialog width and height, in points.
const DIALOG_WIDTH: f32 = 580.0;
const DIALOG_HEIGHT: f32 = 460.0;
const DIALOG_MAX_HEIGHT: f32 = 520.0;

/// Element key for the cell representing Catalog icon `name`.
pub(crate) fn cell_key(name: &str) -> String {
    format!("icon-cell-{name}")
}

fn group_heading(group: IconGroup) -> (&'static str, &'static str) {
    match group {
        IconGroup::Subject => ("Subject", "icon-picker-group-subject"),
        IconGroup::Technology => ("Technology", "icon-picker-group-technology"),
    }
}

/// Draws the Icon Picker dialog and its scrim into `layer` when open.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(target) = window.dialogs.icon.target() else {
        return;
    };
    let c = &kit.c;
    let origin = target.origin();
    let unreachable = crate::sessions::is_origin_unreachable(window, origin);
    let banner = crate::unreachable::dialog_banner_for_origin(window, origin, "icon-picker", kit);
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));

    let mut head_left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(TITLE)
                .key("icon-picker-title")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(remote) = origin.remote_name() {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key("icon-picker-outlook")
                .font(kit.ty.small)
                .color(c.text_muted)
                .truncate()
                .min_w(0.0),
        );
    }

    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .build(kit)
        .key("icon-picker-close")
        .size(22.0, 22.0)
        .help(tooltip_with_chord("Close", &esc_hint))
        .shortcut_hint(esc_hint.clone())
        .on_press(Window::close_icon_picker);

    let header = row()
        .key("icon-picker-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(head_left)
        .child(close_button);

    let (focused_entry, sections) = window.dialogs.icon.view_grid(ICON_GRID_COLUMNS);
    let focused_name = focused_entry.map(|entry| entry.name);

    let mut search_field = text_input(&window.dialogs.icon_search, kit.ty.body)
        .key("icon-picker-search")
        .label("Search icons")
        .placeholder("Search icons", c.text_faint)
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .autofocus()
        .on_edit(|window: &mut Window| &mut window.dialogs.icon_search)
        .on_input_change(|window: &mut Window, _| {
            let query = window.dialogs.icon_search.text.clone();
            window.dialogs.icon.set_query(&query);
        });
    if let Some(name) = focused_name {
        search_field = search_field.active_descendant(cell_key(name));
    }

    let search_box = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(icon(kit.glyph.search, 14.0).color(c.icon_muted))
        .child(search_field);

    let grid_content = if sections.is_empty() {
        row().key("icon-picker-empty").w_full().padding(16.0).child(
            text("No icons found")
                .font(kit.ty.small)
                .color(c.text_muted),
        )
    } else {
        let mut grid = col().w_full().py(10.0).gap(12.0);
        for section in sections {
            let (heading, heading_key) = group_heading(section.group);
            let mut group_col = col().w_full().gap(6.0).child(
                text(heading)
                    .key(heading_key)
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            );
            let mut rows_col = col().w_full().gap(4.0);
            for grid_row in section.rows {
                let mut r = row().gap(4.0);
                for entry in grid_row {
                    let is_focused = focused_name == Some(entry.name);
                    let glyph_color = if unreachable {
                        c.icon_faint
                    } else {
                        c.icon_base
                    };
                    let name = entry.name;
                    let mut cell = row()
                        .key(cell_key(name))
                        .role("option")
                        .label(name)
                        .focus_selected(is_focused)
                        .disabled(unreachable)
                        .size(CELL_SIDE, CELL_SIDE)
                        .center()
                        .radius(kit.radius.md)
                        .preserve_focus_on_press(true)
                        .on_hover_change(move |window: &mut Window, over: bool, _| {
                            if over {
                                window.dialogs.icon.focus(name);
                            }
                        })
                        .child(icons::glyph(entry.glyph, 18.0, glyph_color));
                    if is_focused {
                        cell = cell.fill(c.layer_03).border(1.5, c.border_focus);
                    }
                    if !unreachable {
                        cell = cell.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window.choose_icon(name);
                            },
                        );
                    }
                    r = r.child(cell);
                }
                rows_col = rows_col.child(r);
            }
            group_col = group_col.child(rows_col);
            grid = grid.child(group_col);
        }
        grid
    };

    let scrollable_grid = col()
        .key("icon-picker-grid")
        .role("listbox")
        .label("Icon catalog")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(16.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(grid_content);

    let footer_left = if let Some(entry) = focused_entry {
        row()
            .gap(8.0)
            .center_y()
            .grow(1.0)
            .min_w(0.0)
            .child(icons::glyph(entry.glyph, 16.0, c.icon_base))
            .child(
                text(entry.name)
                    .key("icon-picker-focused-name")
                    .font(kit.ty.small_medium)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
    } else {
        row().grow(1.0).min_w(0.0).child(
            text("No icons found")
                .key("icon-picker-focused-name")
                .font(kit.ty.small)
                .color(c.text_muted),
        )
    };

    let footer = row()
        .key("icon-picker-footer")
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(footer_left)
        .child(
            text(format!("{enter_hint} choose · {esc_hint} cancel"))
                .key("icon-picker-hints")
                .font(kit.ty.small)
                .color(c.text_faint),
        );

    let panel = col()
        .key("icon-picker-dialog")
        .role("dialog")
        .label(TITLE)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .h(DIALOG_HEIGHT)
        .max_h(DIALOG_MAX_HEIGHT)
        .shrink()
        .min_h(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .children(banner)
        .child(search_box)
        .child(scrollable_grid)
        .child(footer);
    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = panel
        .modal(true, Window::close_icon_picker)
        .modal_click_outside(true)
        .on_key_preview(icon_key);

    layer.push(
        el().key("icon-picker-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("icon-picker-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
    );
}

fn scroll_focused_icon_into_view(window: &Window, tx: &mut Tx) {
    if let Some(entry) = window.dialogs.icon.focused_entry() {
        tx.scroll_into_view_in("icon-picker-grid", cell_key(entry.name));
    }
}

/// Keys while the Icon Picker stands open (search field holding focus): arrows (plus `⌃N`/`⌃P` on macOS) and
/// `PageUp`/`PageDown` move through the two-group grid, `Return` chooses the focused glyph, and `Esc` closes.
fn icon_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.close_icon_picker();
        }
        return true;
    }
    if let Some(step) = list_step(window.platform, ev) {
        match step {
            ListStep::Previous => window.dialogs.icon.move_up(ICON_GRID_COLUMNS),
            ListStep::Next => window.dialogs.icon.move_down(ICON_GRID_COLUMNS),
        }
        scroll_focused_icon_into_view(window, tx);
        return true;
    }
    if bare(ev.mods) {
        match ev.key {
            Key::Left => {
                window.dialogs.icon.move_left();
                scroll_focused_icon_into_view(window, tx);
                return true;
            }
            Key::Right => {
                window.dialogs.icon.move_right();
                scroll_focused_icon_into_view(window, tx);
                return true;
            }
            Key::PageUp => {
                window
                    .dialogs
                    .icon
                    .page_up(ICON_GRID_COLUMNS, ICON_GRID_PAGE_ROWS);
                scroll_focused_icon_into_view(window, tx);
                return true;
            }
            Key::PageDown => {
                window
                    .dialogs
                    .icon
                    .page_down(ICON_GRID_COLUMNS, ICON_GRID_PAGE_ROWS);
                scroll_focused_icon_into_view(window, tx);
                return true;
            }
            Key::Enter => {
                if !tx.key_repeat() {
                    window.choose_focused_icon();
                }
                return true;
            }
            _ => {}
        }
    }
    false
}

impl Window {
    /// Opens the Icon Picker for `session` (from its Sidebar row menu or a press on the band's Icon).
    /// Always available because the desktop app always draws Icons.
    pub(crate) fn open_session_icon_picker(&mut self, session: SessionReference) {
        if self.refuse_origin_if_unreachable(&session.origin) {
            return;
        }
        self.prepare_for_session_dialog();
        self.dialogs.icon_return_to_workspace_picker = false;
        self.dialogs.icon.open(IconPickerTarget::Session(session));
        self.dialogs.icon_search = TextEdit::new("");
        self.dialogs.icon_search.focused = true;
    }

    /// Opens the Icon Picker for a Workspace row from the Workspace Picker's secondary-press menu, stepping the
    /// Workspace Picker aside so closing or choosing returns to it cleanly.
    pub(crate) fn open_workspace_icon_picker(
        &mut self,
        origin: Outlook,
        workspace_id: WorkspaceId,
    ) {
        if self.refuse_origin_if_unreachable(&origin) {
            return;
        }
        let from_workspace_picker = self.model.workspace_picker().is_open();
        self.prepare_for_session_dialog();
        if from_workspace_picker {
            self.model.workspace_picker_mut().step_aside();
        }
        self.dialogs.icon_return_to_workspace_picker = from_workspace_picker;
        self.dialogs.icon.open(IconPickerTarget::Workspace {
            origin,
            workspace_id,
        });
        self.dialogs.icon_search = TextEdit::new("");
        self.dialogs.icon_search.focused = true;
    }

    /// Chooses the currently focused Icon Catalog glyph (on `Return`).
    pub(crate) fn choose_focused_icon(&mut self) {
        let Some(name) = self.dialogs.icon.focused_entry().map(|entry| entry.name) else {
            return;
        };
        self.choose_icon(name);
    }

    /// Chooses Catalog icon `name` for the Icon Picker's target, closes the picker, and sends the update to the
    /// target's Origin.
    pub(crate) fn choose_icon(&mut self, name: &'static str) {
        let Some(target) = self.dialogs.icon.target().cloned() else {
            return;
        };
        if crate::sessions::is_origin_unreachable(self, target.origin()) {
            self.model.present_recovery_now(target.origin());
            return;
        }
        self.close_icon_picker();
        let ask = match target {
            IconPickerTarget::Session(session) => Ask::Runtime(RuntimeRequest::SetSessionIcon {
                session,
                icon: name.to_owned(),
            }),
            IconPickerTarget::Workspace {
                origin,
                workspace_id,
            } => Ask::Runtime(RuntimeRequest::SetWorkspaceIcon {
                origin,
                workspace_id,
                icon: name.to_owned(),
            }),
        };
        self.reply(vec![ask]);
    }

    /// Closes the Icon Picker, stepping back to the Workspace Picker if it was opened from there, or returning focus
    /// to the main view's foot otherwise.
    pub(crate) fn close_icon_picker(&mut self) {
        if !self.dialogs.icon.is_open() {
            return;
        }
        let return_to_workspace_picker =
            std::mem::take(&mut self.dialogs.icon_return_to_workspace_picker);
        self.dialogs.icon.close();
        self.dialogs.icon_search = TextEdit::new("");
        if return_to_workspace_picker {
            self.model.workspace_picker_mut().step_back();
            if self.model.workspace_picker().is_open() {
                let query = self.model.workspace_picker().query().to_owned();
                crate::pickers::sync_edit(&mut self.pickers.workspace_search, &query);
                self.pickers.workspace_search.focused = true;
                return;
            }
        }
        self.restore_focus_after_session_dialog();
    }

    /// Reports a failed Session Icon update on the composer line.
    pub(crate) fn land_session_icon_failed(&mut self, error: String) {
        self.model.say(error);
    }

    /// Reports a failed Workspace Icon update in the Workspace Picker if open, or on the composer line otherwise.
    pub(crate) fn land_workspace_icon_failed(&mut self, origin: &Outlook, error: String) {
        if *origin == *self.model.outlook() && self.model.workspace_picker().is_open() {
            self.model.workspace_picker_mut().refuse(error);
        } else {
            self.model.say(error);
        }
    }
}
