//! The Command Palette: a second surface beside the composer's `/` list over one shared catalog and one matcher
//! (`shaman_client_model::palette`, ADR-0084, spec E11).
//!
//! Opens by `⇧⌘P` / `Ctrl+Shift+P` (`SemanticCommandId::CommandPaletteOpen`) and by the button in the band right after
//! the Sidebar's toggle (absent in whole-window states). Stands at the top centre of the window just under the band,
//! 560 points wide, showing up to twelve rows, with a search field reading `"Search commands"` and no scrim.
//!
//! - Empty query: the five groups stand in order under small headers the list keys pass over; dimmed rows keep their
//!   place.
//! - Non-empty query: no headers; rows are ordered by score — enabled commands first, then dimmed ones, then any
//!   matching TUI-only command, last and dimmed, reading `"in the terminal"` where a key would be.
//! - A dimmed row is reached by the list keys, read by a screen reader as dimmed (`aria_disabled`) with its reason as
//!   its description, and does nothing on `Return` or press.
//! - Choosing an enabled row shuts the palette and runs the command; a command that opens a picker opens it in the
//!   palette's place. `Esc`, a press outside, or `⇧⌘P` / `Ctrl+Shift+P` shuts the palette and gives the keys back to
//!   where they were.

use rune::{
    Cursor, El, GrowthSpec, Icon, Key, KeyEvent, TextEdit, Tx, col, el, icon, row, text, text_input,
};
use rune_kit::popover::fit_scroll;
use rune_kit::{
    ControlSize, IconButton, IconButtonMetrics, IconButtonVariant, Kit, PopupRowMetrics,
};
use shaman_client_model::client::{AvailabilityContext, PaneVisibility};
use shaman_client_model::commands::{CommandGroup, SemanticCommandId};
use shaman_client_model::keys::{ComposerMode, FocusedSurface, KeySurface};
use shaman_client_model::palette::{PaletteCommand, PaletteRow};
use shaman_protocol::ClientKind;

use crate::chords::{command_label, list_step, pressed, tooltip_with_chord};
use crate::composer::bare;
use crate::platform::Controls;
use crate::window::{BAND, Window};

#[cfg(test)]
mod tests;

/// How wide the Command Palette panel stands over the window, in points.
pub(crate) const PALETTE_WIDTH: f32 = 560.0;

/// Maximum number of rows shown before the palette list scrolls.
pub(crate) const PALETTE_MAX_VISIBLE_ROWS: usize = 12;

/// Number of command rows stepped on `PageUp` / `PageDown`.
const PALETTE_PAGE_STEP: isize = PALETTE_MAX_VISIBLE_ROWS as isize;

/// Vertical breathing room between the band's bottom edge and the palette panel, in points.
const PALETTE_TOP_OFFSET: f32 = 8.0;

/// Points between the Sidebar's toggle and the palette button in the band.
const PALETTE_BUTTON_GAP: f32 = 4.0;

/// Points between the palette button and the toolbar's first item while the Sidebar is closed.
const PALETTE_AFTER_GAP: f32 = 8.0;

/// Element keys for the palette button and overlay surfaces.
pub(crate) const PALETTE_BUTTON_KEY: &str = "palette-button";
pub(crate) const PALETTE_LAYER_KEY: &str = "palette-layer";
pub(crate) const PALETTE_PANEL_KEY: &str = "palette-panel";
pub(crate) const PALETTE_SEARCH_KEY: &str = "palette-search";
pub(crate) const PALETTE_LIST_KEY: &str = "palette-list";
pub(crate) const PALETTE_EMPTY_KEY: &str = "palette-empty";

/// User-visible words.
pub(crate) const PALETTE_BUTTON_LABEL: &str = "Command palette";
pub(crate) const PALETTE_PLACEHOLDER: &str = "Search commands";
pub(crate) const IN_THE_TERMINAL: &str = "in the terminal";

/// The band button's glyph: a command-prompt frame matching Rune's `SIDEBAR` and `INSPECTOR` 1pt stroke icons.
static PALETTE_ICON: Icon = Icon {
    name: "shaman-command-palette",
    view: 16.0,
    body: r#"<rect x="2" y="3" width="12" height="10" rx="2" stroke="currentColor" stroke-width="1" fill="none"/><path d="M5 6.5L7.5 8.5L5 10.5M8.5 10.5H11" stroke="currentColor" stroke-width="1" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The gap passed to `SidebarToggle::gap` so the toolbar clears both the Sidebar's toggle and the palette button when
/// the Sidebar is closed.
pub(crate) fn sidebar_toggle_gap(button_side: f32) -> f32 {
    PALETTE_BUTTON_GAP + button_side + PALETTE_AFTER_GAP
}

/// Element key for a group header row in the palette.
pub(crate) const fn palette_header_key(group: CommandGroup) -> &'static str {
    match group {
        CommandGroup::Session => "palette-header-session",
        CommandGroup::Workspace => "palette-header-workspace",
        CommandGroup::Agent => "palette-header-agent",
        CommandGroup::View => "palette-header-view",
        CommandGroup::App => "palette-header-app",
    }
}

/// Element key for a command row in the palette.
pub(crate) fn palette_row_key(id: SemanticCommandId) -> String {
    format!("palette-row-{}", id.as_str())
}

/// Element key for a command row's title text.
pub(crate) fn palette_row_title_key(id: SemanticCommandId) -> String {
    format!("palette-row-{}-title", id.as_str())
}

/// Element key for a dimmed listed command row's inline reason text.
pub(crate) fn palette_row_reason_key(id: SemanticCommandId) -> String {
    format!("palette-row-{}-reason", id.as_str())
}

/// Element key for a command row's trailing key hint (or `"in the terminal"`).
pub(crate) fn palette_row_key_hint_key(id: SemanticCommandId) -> String {
    format!("palette-row-{}-key", id.as_str())
}

/// Desktop-only state for the Command Palette beside the shared model's `CommandPalette`: the Rune text editor for its
/// search box and where keyboard focus stood before it opened.
#[derive(Clone, Debug)]
pub(crate) struct PaletteViewState {
    pub(crate) search: TextEdit,
    pub(crate) return_to: Option<KeySurface>,
}

impl Default for PaletteViewState {
    fn default() -> Self {
        Self {
            search: TextEdit::new(""),
            return_to: None,
        }
    }
}

/// The square size of a regular icon button in `kit`, in points.
pub(crate) fn band_button_side(kit: &Kit) -> f32 {
    kit.metrics
        .icon_button
        .unwrap_or_else(|| IconButtonMetrics::kit(kit))
        .get(ControlSize::Regular)
        .size
}

/// The button in the band after the Sidebar's toggle, standing on all three platforms when attached (and absent in
/// whole-window states, where `panes` is not drawn).
pub(crate) fn band_button(window: &Window, kit: &Kit, controls: Controls) -> El {
    let side = band_button_side(kit);
    // Matches `SplitView`'s own placement of `sidebar-toggle`: 8 points past the traffic lights, or 12 from the edge
    // when there are none.
    let lights = if controls.leading > 0.0 {
        controls.leading + 8.0
    } else {
        12.0
    };
    let x = lights + side + PALETTE_BUTTON_GAP;
    let y = (BAND - side) / 2.0;

    let mut button = IconButton::new(&PALETTE_ICON)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Regular)
        .expanded(window.model.command_palette().is_open())
        .label(PALETTE_BUTTON_LABEL)
        .on_press_tx(Window::toggle_palette)
        .build(kit)
        .key(PALETTE_BUTTON_KEY)
        .preserve_focus_on_press(true);
    if let Some(chord) = command_label(window.platform, SemanticCommandId::CommandPaletteOpen) {
        button = button
            .help(tooltip_with_chord(PALETTE_BUTTON_LABEL, &chord))
            .shortcut_hint(chord);
    } else {
        button = button.help(PALETTE_BUTTON_LABEL);
    }
    let mut positioned = button.absolute(x, y);
    if window.panes.sidebar.is_peeking() {
        positioned = positioned.raise();
    }
    positioned
}

/// Draws the Command Palette panel into `layer` when open, at top-centre just under the band with no scrim.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if !window.model.command_palette().is_open() {
        return;
    }
    let c = &kit.c;
    let rows = window.command_palette_rows();
    let active = window.model.active_palette_command(&rows);
    let active_key = active.map(palette_row_key);

    let mut search_field = text_input(&window.palette.search, kit.ty.body)
        .key(PALETTE_SEARCH_KEY)
        .label(PALETTE_PLACEHOLDER)
        .placeholder(PALETTE_PLACEHOLDER, c.text_faint)
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .autofocus()
        .on_edit(|window: &mut Window| &mut window.palette.search)
        .on_input_change(|window: &mut Window, _| {
            let query = window.palette.search.text.clone();
            window.model.command_palette_mut().set_query(&query);
        });
    if let Some(active_key) = active_key {
        search_field = search_field.active_descendant(active_key);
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

    // Workaround over Rune at rev `07bf8c5`: `rune_kit::PopupList::build_list` has no group-header rows and filters
    // disabled items out of `active` while marking them `.disabled(true)` rather than `.aria_disabled(true)`, whereas
    // E11 requires dimmed rows to remain reachable by the list keys (`focus_selected`) and announced via
    // `aria_disabled`. Building the same virtualized list directly over `PopupRowMetrics`, `fit_scroll`, and
    // `scroll_bar` goes away once `PopupList` supports non-selectable group headers and keyboard-reachable
    // `aria_disabled` items that stay eligible for `active`.
    let row_m = kit
        .metrics
        .popup_row
        .unwrap_or_else(|| PopupRowMetrics::kit(kit));
    let row_h = row_m.height;
    let row_r = row_m.radius;
    let max_height = PALETTE_MAX_VISIBLE_ROWS as f32 * row_h;
    let command_count = rows
        .iter()
        .filter(|row| matches!(row, PaletteRow::Command(_)))
        .count();

    let list_body = if rows.is_empty() {
        el().key(PALETTE_EMPTY_KEY)
            .w_full()
            .h(row_h)
            .px(12.0)
            .center_y()
            .child(
                text("No commands found")
                    .font(kit.ty.ui_compact)
                    .color(c.text_weak),
            )
    } else {
        let mut virtual_rows = col()
            .key("palette-rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtualize(row_h)
            .reveal_selected(true);
        let mut command_pos = 0usize;
        for entry in &rows {
            match entry {
                PaletteRow::Header(group) => {
                    virtual_rows = virtual_rows.child(header_row(*group, row_h, kit));
                }
                PaletteRow::Command(cmd) => {
                    command_pos += 1;
                    let is_active = active == Some(cmd.id);
                    virtual_rows = virtual_rows.child(command_row(
                        window,
                        cmd,
                        command_pos,
                        command_count,
                        is_active,
                        row_h,
                        row_r,
                        kit,
                    ));
                }
            }
        }
        let viewport_h = (rows.len() as f32 * row_h).min(max_height);
        let viewport = fit_scroll(virtual_rows)
            .key(PALETTE_LIST_KEY)
            .role("listbox")
            .label(PALETTE_BUTTON_LABEL)
            .h(viewport_h)
            .min_h(row_h)
            .clip_soft(0.0);
        rune_kit::scroll_bar(kit, "palette-scroll", PALETTE_LIST_KEY, viewport)
            .w_full()
            .shrink()
            .min_h(0.0)
    };

    let list_container = col()
        .w_full()
        .padding(4.0)
        .shrink()
        .min_h(0.0)
        .instant_changes()
        .preserve_focus_on_press(true)
        .child(list_body);

    let panel = col()
        .key(PALETTE_PANEL_KEY)
        .role("dialog")
        .label(PALETTE_BUTTON_LABEL)
        .w_full()
        .max_w(PALETTE_WIDTH)
        .shrink()
        .min_h(0.0)
        .radius(12.0)
        .fill(c.layer_01)
        .child(search_box)
        .child(list_container);
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, Window::dismiss_palette)
        .on_key_preview(palette_key);

    // Placed at top centre just under the band, with no scrim.
    layer.push(
        col()
            .key(PALETTE_LAYER_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pt(BAND + PALETTE_TOP_OFFSET)
            .px(16.0)
            .items_center()
            .child(panel),
    );
}

/// One non-selectable group header row passed over by the list keys.
fn header_row(group: CommandGroup, row_h: f32, kit: &Kit) -> El {
    row()
        .key(palette_header_key(group))
        .role("presentation")
        .disabled(true)
        .w_full()
        .h(row_h)
        .px(8.0)
        .center_y()
        .preserve_focus_on_press(true)
        .on_press(|_: &mut Window| {})
        .child(
            text(group.title())
                .font(kit.ty.small_medium)
                .color(kit.c.text_faint)
                .truncate()
                .min_w(0.0),
        )
}

/// One command row: title on the left, optional inline dimmed reason after the title, and formatted chord (or
/// `"in the terminal"` for TUI commands) on the right.
#[allow(clippy::too_many_arguments)]
fn command_row(
    window: &Window,
    cmd: &PaletteCommand,
    position: usize,
    total: usize,
    is_active: bool,
    row_h: f32,
    row_r: f32,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let id = cmd.id;
    let row_key = palette_row_key(id);
    let is_dimmed = cmd.is_dimmed();
    let title_color = if is_dimmed { c.text_muted } else { c.text_base };

    let mut item = row()
        .key(row_key)
        .role("option")
        .label(cmd.title)
        .position_in_set(position, total)
        .focus_selected(is_active)
        .w_full()
        .h(row_h)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(row_r)
        .preserve_focus_on_press(true);
    if is_active {
        item = item.fill(c.hover);
    }
    if is_dimmed {
        let reason = cmd.reason().unwrap_or("");
        item = item.aria_disabled(true).description(reason);
    }

    let inline_reason = (is_dimmed && !cmd.tui_only)
        .then(|| cmd.reason().filter(|reason| !reason.is_empty()))
        .flatten();
    if let Some(reason) = inline_reason {
        item = item
            .child(
                text(cmd.title)
                    .key(palette_row_title_key(id))
                    .font(kit.ty.ui_compact)
                    .color(title_color)
                    .nowrap()
                    .a11y_hidden(),
            )
            .child(
                text(reason)
                    .key(palette_row_reason_key(id))
                    .font(kit.ty.small)
                    .color(c.text_weak)
                    .grow(1.0)
                    .shrink()
                    .truncate()
                    .min_w(0.0)
                    .a11y_hidden(),
            );
    } else {
        item = item.child(
            text(cmd.title)
                .key(palette_row_title_key(id))
                .font(kit.ty.ui_compact)
                .color(title_color)
                .grow(1.0)
                .shrink()
                .truncate()
                .min_w(0.0)
                .a11y_hidden(),
        );
    }

    if cmd.tui_only {
        item = item.child(
            text(IN_THE_TERMINAL)
                .key(palette_row_key_hint_key(id))
                .font(kit.ty.small)
                .color(c.text_faint)
                .nowrap()
                .a11y_hidden(),
        );
    } else if let Some(chord) = command_label(window.platform, id) {
        let chord_color = if is_dimmed {
            c.text_faint
        } else {
            c.text_muted
        };
        item = item.child(
            text(chord)
                .key(palette_row_key_hint_key(id))
                .font(kit.ty.small)
                .color(chord_color)
                .nowrap()
                .a11y_hidden(),
        );
    }

    item = item.on_hover(move |window: &mut Window| {
        window.model.command_palette_mut().select(id);
    });
    if is_dimmed {
        item.on_press(|_: &mut Window| {})
    } else {
        item.cursor(Cursor::Pointer)
            .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                window.activate_palette_command(id, tx);
            })
    }
}

/// Keys while the Command Palette stands open (search field holding focus).
fn palette_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.reconnect_overlay_open() {
        return false;
    }
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.dismiss_palette(tx);
        }
        return true;
    }
    if pressed(window.platform, ev) == Some(SemanticCommandId::CommandPaletteOpen) {
        if !tx.key_repeat() {
            window.dismiss_palette(tx);
        }
        return true;
    }
    if let Some(step) = list_step(window.platform, ev) {
        let rows = window.command_palette_rows();
        window.model.move_palette_selection(&rows, step.delta());
        return true;
    }
    if bare(ev.mods) {
        match ev.key {
            Key::PageUp => {
                let rows = window.command_palette_rows();
                window
                    .model
                    .page_palette_selection(&rows, -PALETTE_PAGE_STEP);
                return true;
            }
            Key::PageDown => {
                let rows = window.command_palette_rows();
                window
                    .model
                    .page_palette_selection(&rows, PALETTE_PAGE_STEP);
                return true;
            }
            Key::Enter => {
                let rows = window.command_palette_rows();
                if let Some(active) = window.model.active_palette_command(&rows) {
                    window.activate_palette_command(active, tx);
                }
                return true;
            }
            _ => {}
        }
    }
    false
}

impl Window {
    /// Whether the open Session lives in its Server's Sidekick Workspace.
    pub(crate) fn open_session_in_sidekick_workspace(&self) -> bool {
        let Some(reference) = self.model.open().reference() else {
            return false;
        };
        if self.model.open().snapshot().is_some_and(|snapshot| {
            self.model
                .checkouts_and_paths()
                .paths_for(&reference.origin)
                .is_some_and(|paths| paths.is_sidekick_workspace(&snapshot.session.workspace.path))
        }) {
            return true;
        }
        self.model
            .subagent_tree()
            .tree_for(reference)
            .is_some_and(|tree| tree.is_sidekicks() && tree.top_level_reference() == *reference)
    }

    /// Client-side facts passed to `ClientModel::command_availability` for both the Command Palette and window chords.
    pub(crate) fn availability_context(&self) -> AvailabilityContext<'_> {
        let provider_name = self.model.agent_selection().map(|selection| {
            self.model
                .model_picker()
                .provider_display_name(&selection.provider)
        });
        AvailabilityContext {
            client: ClientKind::Desktop,
            compaction_refusal: None,
            provider_name,
            in_sidekick_workspace: self.open_session_in_sidekick_workspace(),
            sessions_beneath_working: self.model.sessions_beneath_working()
                || !self.model.subagent_picker_rows().is_empty(),
            current_model: self.model.current_model_descriptor(),
        }
    }

    /// Current pane visibility passed to `ClientModel::command_title` and `ClientModel::palette_rows`.
    pub(crate) fn pane_visibility(&self) -> PaneVisibility {
        PaneVisibility {
            sidebar_shown: self.panes.sidebar.is_open(),
            aside_shown: self.panes.aside.is_open(),
        }
    }

    /// Current rows for the Command Palette against the window's live model and panes.
    pub(crate) fn command_palette_rows(&self) -> Vec<PaletteRow> {
        let ctx = self.availability_context();
        let panes = self.pane_visibility();
        self.model.command_palette_rows(&ctx, panes)
    }

    /// Whether the Command Palette may open right now: attached, with no overlay or menu standing over the window.
    pub(crate) fn can_open_palette(&self) -> bool {
        !self.window_covered()
    }

    /// Opens the Command Palette when nothing stands over the window, remembering where the keys rested.
    pub(crate) fn open_palette(&mut self) -> bool {
        if !self.can_open_palette() {
            return false;
        }
        let return_to = self.model.key_surface();
        self.palette.return_to = Some(return_to);
        self.palette.search = TextEdit::new("");
        self.palette.search.focused = true;
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.aside_focused = false;
        self.queue.focused = false;
        self.model.command_palette_mut().open();
        self.synced_surface = Some(KeySurface::CommandPalette);
        true
    }

    /// Opens the Command Palette when closed (if nothing stands over the window), or shuts it and restores the keys
    /// when already open.
    pub(crate) fn toggle_palette(&mut self, tx: &mut Tx) {
        if self.model.command_palette().is_open() {
            self.dismiss_palette(tx);
        } else {
            let _ = self.open_palette();
        }
    }

    /// Shuts the Command Palette and clears its search box and focus return target without restoring focus to the
    /// previous surface (used when another transition takes over the window, such as leaving a Remote, pressing an OS
    /// Notification, or ending a Server run).
    pub(crate) fn close_palette_quietly(&mut self) {
        self.palette.return_to = None;
        self.palette.search.focused = false;
        self.palette.search = TextEdit::new("");
        self.model.command_palette_mut().close();
    }

    /// Shuts the Command Palette without running anything and gives the keys back to where they were.
    pub(crate) fn dismiss_palette(&mut self, tx: &mut Tx) {
        if !self.model.command_palette().is_open() {
            return;
        }
        let return_to = self.palette.return_to.take();
        self.palette.search.focused = false;
        self.palette.search = TextEdit::new("");
        self.model.command_palette_mut().close();
        let target = return_to.unwrap_or_else(|| self.model.key_surface());
        self.restore_focus_to(target, tx);
    }

    /// Runs `id` if it is currently available in the palette; a dimmed (or TUI-only) row does nothing and keeps the
    /// palette open. Choosing an enabled command shuts the palette first, then runs the command (so a command that
    /// opens a picker opens it in the palette's place).
    pub(crate) fn activate_palette_command(&mut self, id: SemanticCommandId, tx: &mut Tx) {
        let rows = self.command_palette_rows();
        let Some(cmd) = rows.iter().find_map(|row| match row {
            PaletteRow::Command(cmd) if cmd.id == id => Some(cmd),
            _ => None,
        }) else {
            return;
        };
        if cmd.is_dimmed() {
            return;
        }

        let return_to = self.palette.return_to.take();
        self.palette.search.focused = false;
        self.palette.search = TextEdit::new("");
        self.model.command_palette_mut().close();

        let _ = self.run_command(id, tx);

        // If the command opened a picker, dialog, or menu, or quit, or explicitly moved focus to another surface,
        // leave focus where the command placed it.
        if self.overlay_open()
            || self.has_open_menu()
            || (id == SemanticCommandId::TranscriptFocus
                && self.model.key_surface() == KeySurface::Transcript)
            || matches!(
                id,
                SemanticCommandId::ApplicationExit
                    | SemanticCommandId::SessionNew
                    | SemanticCommandId::SessionList
                    | SemanticCommandId::SessionSidekick
                    | SemanticCommandId::QueuedPromptsOpen
                    | SemanticCommandId::ApprovalOpen
                    | SemanticCommandId::SubagentBrowse
                    | SemanticCommandId::SidebarScopeChoose
            )
        {
            self.synced_surface = Some(self.model.key_surface());
            return;
        }

        // For commands that act in place (e.g. toggling a pane, settling, toggling folds/groups), return keys to
        // whichever surface now stands (which respects a pane toggle having moved focus off a hidden pane).
        let current = self.model.key_surface();
        let target = match return_to {
            Some(previous) if previous == current => previous,
            _ => current,
        };
        self.restore_focus_to(target, tx);
    }

    /// Restores Rune focus and surface flags to `target` after the palette closes.
    fn restore_focus_to(&mut self, target: KeySurface, tx: &mut Tx) {
        match target {
            KeySurface::Sidebar
                if self.panes.sidebar.is_open() || self.panes.sidebar.is_peeking() =>
            {
                self.set_model_focus(FocusedSurface::Sidebar);
                self.aside_focused = false;
                self.queue.focused = false;
                self.composer.focused = false;
                self.sidebar.search.focused = true;
                self.synced_surface = Some(self.model.key_surface());
            }
            KeySurface::Aside if self.panes.aside.is_open() => {
                self.set_model_focus(FocusedSurface::Aside);
                self.aside_focused = true;
                self.queue.focused = false;
                self.composer.focused = false;
                self.sidebar.search.focused = false;
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown("aside", false);
            }
            KeySurface::SubagentPicker if self.model.subagent_picker().is_open() => {
                self.aside_focused = false;
                self.queue.focused = false;
                self.composer.focused = false;
                self.sidebar.search.focused = false;
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown(crate::subagent::SUBAGENT_PICKER_KEY, false);
            }
            KeySurface::QueuedPrompts
                if matches!(
                    self.model.composer_mode(),
                    ComposerMode::QueuedPrompts { .. }
                ) =>
            {
                self.aside_focused = false;
                self.composer.focused = false;
                self.sidebar.search.focused = false;
                self.queue.focused = true;
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown(crate::composer::queue::QUEUED_PROMPTS_KEY, true);
            }
            KeySurface::Intervention if self.model.has_open_intervention() => {
                self.aside_focused = false;
                self.queue.focused = false;
                self.composer.focused = false;
                self.sidebar.search.focused = false;
                self.intervention_focused = None;
                self.synced_surface = Some(self.model.key_surface());
                self.focus_open_intervention(tx);
            }
            KeySurface::NoticeStrip if self.notices.current().is_some() => {
                self.set_model_focus(FocusedSurface::NoticeStrip);
                self.aside_focused = false;
                self.queue.focused = false;
                self.composer.focused = false;
                self.sidebar.search.focused = false;
                self.synced_surface = Some(self.model.key_surface());
            }
            KeySurface::Transcript => {
                if !self.focus_transcript(tx) {
                    self.focus_main_foot(tx);
                }
            }
            _ => {
                self.focus_main_foot(tx);
            }
        }
    }

    /// Carries out `"Choose sidebar scope"` (`SemanticCommandId::SidebarScopeChoose`): opens the Sidebar or its peek
    /// and opens its scope & Outlook selector menu.
    pub(crate) fn choose_sidebar_scope(&mut self, tx: &mut Tx) {
        self.leave_aside();
        self.model.close_subagent_picker();
        self.panes.open_or_peek_sidebar();
        self.set_model_focus(FocusedSurface::Sidebar);
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.sidebar.choosing_scope = true;
        self.synced_surface = Some(self.model.key_surface());
        tx.focus_when_shown("sidebar-scope", false);
    }
}
