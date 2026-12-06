//! The desktop app's settings view: a unified `920×680 pt` modal sheet over a scrim across all seven Setting groups
//! (`General`, `Providers`, `Appearance`, `Transcript`, `Source control`, `Orchestration`, `Experimental`), navigated
//! by a `196 pt` left vertical category rail that collapses monotonically at `760 pt` into a fixed `44 pt`
//! horizontally scrollable single-row pill strip and stacks Setting rows / `Providers` master-detail below `560 pt`.
//!
//! `General` is headed by the "Software update" card (`update::card`), split visually so the summary and action button
//! stand above the list while `updates.mode` renders through the shared Setting row component as row `0` of `General`
//! (and is excluded from `General`'s generic rows so it never duplicates).
//!
//! Every non-Providers group picks rows purely by [`lists_setting`] over a `&'static [SettingDescriptor]` table
//! (defaulting to [`SCHEMA`]), chooses each row's control purely by [`control_kind`], drives pinned indicators,
//! `Reset`, and rail pinned counts from `ClientModel`'s retained pinned Config Document map, and applies or resets
//! changes through the same Server administration call the TUI's settings panel makes.

use std::collections::HashMap;

use rune::{
    Cursor, El, Icon, Key as RuneKey, KeyEvent, LiveRegion, Orientation, ScrollSpec, TextStyle, Tx,
    col, el, row, text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, SegmentedMetrics,
    Switch,
};
use shaman_client_model::{
    chord::{Chord, Key as ModelKey, Modifiers},
    client::ClientModel,
    commands::SemanticCommandId,
    settings::{PANEL_GROUPS, group_descriptors, group_pinned_count, panel_group_index},
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    ClientKind, EffectiveSettings, SettingMutation,
    settings::{SCHEMA, SettingChoice, SettingDescriptor, SettingGroup, SettingValues},
};

use crate::chords::{
    ListStep, bare_chord, command_label, format_chord, list_step, matches as matches_chord,
    pressed, tooltip_with_chord,
};
use crate::composer::bare;
use crate::run::Ask;
use crate::whole_window::ServerStanding;
use crate::window::Window;

pub(crate) mod providers;
#[cfg(test)]
mod tests;

/// Unified maximum width of the settings modal sheet across all seven groups, in points.
pub(crate) const SHEET_MAX_WIDTH: f32 = 920.0;

/// Unified maximum height of the settings modal sheet across all seven groups, in points.
pub(crate) const SHEET_MAX_HEIGHT: f32 = 680.0;

/// Minimum clearance between the settings modal sheet and any window edge, in points.
pub(crate) const SHEET_MARGIN: f32 = 24.0;

/// Width of the left vertical category rail on wide sheets (`>= 760 pt`), in points.
pub(crate) const RAIL_WIDTH: f32 = 196.0;

/// Sheet width below which the left category rail collapses into a fixed `44 pt` horizontal pill strip.
pub(crate) const RAIL_BREAKPOINT: f32 = 760.0;

/// Fixed height of the horizontally scrollable single-row pill strip below `760 pt`, in points.
pub(crate) const PILL_STRIP_HEIGHT: f32 = 44.0;

/// Sheet width below which each Setting row stacks its control beneath its label and description (and `Providers`
/// stacks its master-detail panes).
pub(crate) const STACK_THRESHOLD: f32 = 560.0;

/// Row error shown when saving or resetting a Setting fails (spec E12).
pub(crate) const SAVE_FAILED_MESSAGE: &str = "Couldn't save. Shaman's server isn't answering.";

/// Element keys for the settings view and its entry control.
pub(crate) const GEAR_BUTTON_KEY: &str = "sidebar-settings";
pub(crate) const SETTINGS_SCRIM_KEY: &str = "settings-scrim";
pub(crate) const SETTINGS_LAYER_KEY: &str = "settings-layer";
pub(crate) const SETTINGS_SHEET_KEY: &str = "settings-sheet";
pub(crate) const SETTINGS_HEADER_KEY: &str = "settings-header";
pub(crate) const SETTINGS_TITLE_KEY: &str = "settings-title";
pub(crate) const SETTINGS_CLOSE_KEY: &str = "settings-close";
pub(crate) const SETTINGS_RAIL_KEY: &str = "settings-rail";
pub(crate) const SETTINGS_LIST_KEY: &str = "settings-list";
pub(crate) const SETTINGS_ROWS_KEY: &str = "settings-rows";
pub(crate) const SETTINGS_FOOT_KEY: &str = "settings-foot";
pub(crate) const SETTINGS_BACK_KEY: &str = "settings-back";

/// Fixed heights of the sheet's header and the Providers footer, in points.
pub(crate) const HEADER_HEIGHT: f32 = 52.0;
pub(crate) const FOOTER_HEIGHT: f32 = 48.0;

/// The Sidebar foot's gear icon, drawn with 1pt strokes matching Rune's built-in shell icons.
pub(crate) static GEAR_ICON: Icon = Icon {
    name: "shaman-settings-gear",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.25" stroke="currentColor" stroke-width="1" fill="none"/><circle cx="8" cy="8" r="4.75" stroke="currentColor" stroke-width="1" fill="none"/><path d="M8 1.75v1.5M8 12.75v1.5M1.75 8h1.5M12.75 8h1.5M3.58 3.58l1.06 1.06M11.36 11.36l1.06 1.06M12.42 3.58l-1.06 1.06M4.64 11.36l-1.06 1.06" stroke="currentColor" stroke-width="1" stroke-linecap="round"/>"#,
};

/// Element key for a group's rail item or narrow pill.
pub(crate) fn nav_key(group: SettingGroup) -> String {
    format!("settings-nav-{}", group.name())
}

/// Element key for a group's pinned count badge in the rail or narrow pill strip.
pub(crate) fn nav_count_key(group: SettingGroup) -> String {
    format!("settings-nav-count-{}", group.name())
}

/// Element key for a group heading in the settings content area.
pub(crate) fn group_key(group: SettingGroup) -> String {
    format!("settings-group-{}", group.name())
}

/// Element key for a Setting's row (its single accessible item).
pub(crate) fn row_key(setting_key: &str) -> String {
    format!("settings-row-{setting_key}")
}

/// Element key for the pinned indicator dot before a row's label.
pub(crate) fn row_dot_key(setting_key: &str) -> String {
    format!("settings-dot-{setting_key}")
}

/// Element key for a row's label text.
pub(crate) fn row_label_key(setting_key: &str) -> String {
    format!("settings-label-{setting_key}")
}

/// Element key for a row's description text.
pub(crate) fn row_description_key(setting_key: &str) -> String {
    format!("settings-desc-{setting_key}")
}

/// Element key for a row's control container (used to verify beside vs stacked layout).
pub(crate) fn row_control_key(setting_key: &str) -> String {
    format!("settings-control-{setting_key}")
}

/// Element key for a switch row's pointer press target.
pub(crate) fn row_switch_key(setting_key: &str) -> String {
    format!("settings-switch-{setting_key}")
}

/// Element key for one segment's pointer press target on a segmented row.
pub(crate) fn row_segment_key(setting_key: &str, choice_index: usize) -> String {
    format!("settings-segment-{setting_key}-{choice_index}")
}

/// Element key for a pinned row's "Reset" pointer press target.
pub(crate) fn row_reset_key(setting_key: &str) -> String {
    format!("settings-reset-{setting_key}")
}

/// Element key for a row's save-failure error line.
pub(crate) fn row_error_key(setting_key: &str) -> String {
    format!("settings-error-{setting_key}")
}

/// The kind of control a listed Fixed Setting takes, derived solely from its choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlKind {
    /// A boolean toggle: exactly two choices spelled `"true"` and `"false"` (in either order).
    Switch { off_index: usize, on_index: usize },
    /// A segmented control presenting each choice in schema order.
    Segments,
}

/// Whether `descriptor` is listed as a Fixed Setting in the desktop app's settings view: any Client or Server Setting
/// offered to `ClientKind::Desktop` whose accepted values are a non-empty fixed set of named choices.
pub(crate) fn lists_setting(descriptor: &SettingDescriptor) -> bool {
    descriptor.scope.offered_to(ClientKind::Desktop)
        && matches!(descriptor.values, SettingValues::Fixed(choices) if !choices.is_empty())
}

/// The fixed choices of `descriptor`, where it is a Fixed Setting.
fn fixed_choices(descriptor: &SettingDescriptor) -> Option<&'static [SettingChoice]> {
    match descriptor.values {
        SettingValues::Fixed(choices) if !choices.is_empty() => Some(choices),
        _ => None,
    }
}

/// Picks the control kind for `choices`: nothing marks a Setting as a toggle except its choices spelled `true`/`false`.
pub(crate) fn control_kind(choices: &[SettingChoice]) -> ControlKind {
    if choices.len() == 2 {
        let off = choices.iter().position(|choice| choice.value == "false");
        let on = choices.iter().position(|choice| choice.value == "true");
        if let (Some(off_index), Some(on_index)) = (off, on) {
            return ControlKind::Switch {
                off_index,
                on_index,
            };
        }
    }
    ControlKind::Segments
}

/// Converts a Config Document spelling (such as `"all_workspaces"` or `"detailed"`) into plain sentence-cased words
/// (`"All workspaces"`, `"Detailed"`).
pub(crate) fn words_from_spelling(spelling: &str) -> String {
    let replaced = spelling.replace(['_', '-'], " ");
    let mut out = String::with_capacity(replaced.len());
    let mut first = true;
    for ch in replaced.chars() {
        if first {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            first = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// How `choice` reads in words: its schema plain words where declared, otherwise words made from its Config Document
/// spelling.
pub(crate) fn choice_words(choice: &SettingChoice) -> String {
    match choice.plain {
        Some(plain) => plain.words.to_owned(),
        None => words_from_spelling(choice.value),
    }
}

/// Returns the `updates.mode` descriptor when `schema` declares it in `SettingGroup::General`.
fn software_update_mode_in(
    schema: &'static [SettingDescriptor],
) -> Option<&'static SettingDescriptor> {
    let mode_key = crate::update::card::mode_descriptor().key;
    schema
        .iter()
        .find(|d| d.group == SettingGroup::General && d.key == mode_key && lists_setting(d))
}

/// Every listed row of `schema` belonging to `group` in top-to-bottom display order.
///
/// On `General`, `updates.mode` stands as row `0` (rendered visually inside the bottom half of the Software update
/// card) and is excluded from the generic rows beneath it so it never duplicates. `Providers` is rendered by
/// [`providers`] rather than as a flat list of rows.
pub(crate) fn group_rows(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
) -> Vec<&'static SettingDescriptor> {
    if group == SettingGroup::Providers {
        return Vec::new();
    }
    let mode_key = crate::update::card::mode_descriptor().key;
    if group == SettingGroup::General {
        let mut rows = Vec::new();
        if let Some(mode) = software_update_mode_in(schema) {
            rows.push(mode);
        }
        rows.extend(
            group_descriptors(
                schema,
                SettingGroup::General,
                ClientKind::Desktop,
                &[mode_key],
            )
            .into_iter()
            .filter(|d| lists_setting(d)),
        );
        return rows;
    }
    group_descriptors(schema, group, ClientKind::Desktop, &[])
        .into_iter()
        .filter(|d| lists_setting(d))
        .collect()
}

/// What an optimistic in-flight Setting mutation is asking the Server to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PendingIntent {
    /// Pin the Setting to a Fixed choice or Open value.
    Pin(SettingMutation),
    /// Remove the Setting's pin so its built-in default resumes.
    Reset,
}

/// An optimistic in-flight Setting mutation awaiting the Server's answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingEdit {
    pub(crate) request_id: u64,
    pub(crate) intent: PendingIntent,
}

/// State held on [`Window`] for the desktop app's settings view.
#[derive(Clone)]
pub(crate) struct SettingsView {
    open: bool,
    schema: &'static [SettingDescriptor],
    /// The Setting group on show.
    pub(crate) group: SettingGroup,
    /// What the Providers group holds.
    pub(crate) providers: providers::ProvidersView,
    /// Per-group selected row index while the sheet stays open (reset to `0` on close/reopen).
    selected_by_group: [usize; PANEL_GROUPS.len()],
    next_request_id: u64,
    pending: HashMap<&'static str, PendingEdit>,
    errors: HashMap<&'static str, &'static str>,
    /// Debug/test scene override forcing a specific sheet width (e.g. `660.0` medium, `520.0` narrow) at default
    /// snapshot size.
    #[cfg(any(debug_assertions, test))]
    pub(crate) preview_width: Option<f32>,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self {
            open: false,
            schema: SCHEMA,
            group: SettingGroup::General,
            providers: providers::ProvidersView::default(),
            selected_by_group: [0; PANEL_GROUPS.len()],
            next_request_id: 1,
            pending: HashMap::new(),
            errors: HashMap::new(),
            #[cfg(any(debug_assertions, test))]
            preview_width: None,
        }
    }
}

impl SettingsView {
    /// Whether the settings sheet is currently open.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The remembered selected row index for `group`.
    pub(crate) fn selected_row(&self, group: SettingGroup) -> usize {
        self.selected_by_group[panel_group_index(group)]
    }

    /// Updates the remembered selected row index for `group`.
    pub(crate) fn set_selected_row(&mut self, group: SettingGroup, index: usize) {
        self.selected_by_group[panel_group_index(group)] = index;
    }

    fn reset_navigation(&mut self) {
        self.group = SettingGroup::General;
        self.selected_by_group = [0; PANEL_GROUPS.len()];
    }

    /// Replaces the schema table the view lists from, for tests verifying schema-driven row and control selection.
    #[cfg(test)]
    pub(crate) fn set_schema(&mut self, schema: &'static [SettingDescriptor]) {
        self.schema = schema;
        self.reset_navigation();
        self.pending.clear();
        self.errors.clear();
    }

    /// Opens the settings sheet for a debug scene without needing a `Tx`.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_open(&mut self) {
        self.open = true;
        self.reset_navigation();
        self.errors.clear();
    }

    /// Opens the settings sheet on its Providers group for a debug scene, as though `inventory` had been read.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_providers(
        &mut self,
        inventory: shaman_protocol::ProviderInventory,
        selected: Option<&str>,
    ) {
        self.pose_open();
        self.group = SettingGroup::Providers;
        self.providers.pose(inventory, selected);
    }

    /// Closes the settings sheet without touching focus (used when a notification press dismisses all overlays).
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.reset_navigation();
        self.errors.clear();
        self.providers.shut();
    }

    /// Clears transient in-flight edits and errors (used on Server reattach so fresh Settings refill the sheet).
    pub(crate) fn clear_transient(&mut self) {
        self.pending.clear();
        self.errors.clear();
        self.providers.clear_transient();
    }

    /// Closes the settings sheet and clears all transient state (used when the run ends, so it never shows without a
    /// Server).
    pub(crate) fn close_and_clear(&mut self) {
        self.open = false;
        self.reset_navigation();
        self.pending.clear();
        self.errors.clear();
        self.providers.clear_transient();
    }

    /// Drops any optimistic pending edit whose target value and pin status now match the authoritative `settings`
    /// snapshot and `is_pinned` predicate.
    pub(crate) fn reconcile_settings(
        &mut self,
        settings: &EffectiveSettings,
        is_pinned: impl Fn(&str) -> bool,
    ) {
        let schema = self.schema;
        self.pending.retain(|key, pending| {
            let Some(descriptor) = schema.iter().find(|d| d.key == *key) else {
                return false;
            };
            let settled = match &pending.intent {
                PendingIntent::Pin(target) => {
                    descriptor.in_force(settings) == *target && is_pinned(descriptor.key)
                }
                PendingIntent::Reset => {
                    descriptor.holds_default(settings) && !is_pinned(descriptor.key)
                }
            };
            !settled
        });
    }

    fn pending_key_for(&self, request_id: u64) -> Option<&'static str> {
        self.pending
            .iter()
            .find_map(|(&key, pending)| (pending.request_id == request_id).then_some(key))
    }

    /// Clears any pending edit and error associated with `request_id` after the Server confirms it.
    pub(crate) fn complete_request(&mut self, request_id: u64) {
        if self.providers.settle_setting(request_id, false) {
            return;
        }
        if let Some(key) = self.pending_key_for(request_id) {
            self.pending.remove(key);
            self.errors.remove(key);
        }
    }

    /// Rolls back the optimistic pending edit matching `request_id` and records [`SAVE_FAILED_MESSAGE`] on its row.
    /// Returns `true` if `request_id` matched the row's active in-flight edit.
    pub(crate) fn fail_request(&mut self, request_id: u64) -> bool {
        if self.providers.settle_setting(request_id, true) {
            return true;
        }
        let Some(key) = self.pending_key_for(request_id) else {
            return false;
        };
        self.pending.remove(key);
        self.errors.insert(key, SAVE_FAILED_MESSAGE);
        true
    }

    pub(crate) fn take_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        id
    }

    /// The displayed mutation representing the value in force for `descriptor` (optimistic pending edit, else
    /// authoritative snapshot).
    pub(crate) fn displayed_mutation(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> SettingMutation {
        match self.pending.get(descriptor.key).map(|p| &p.intent) {
            Some(PendingIntent::Pin(mutation)) => mutation.clone(),
            Some(PendingIntent::Reset) => descriptor.built_in_default(),
            None => descriptor.in_force(settings),
        }
    }

    /// Whether `descriptor`'s currently displayed value differs from its built-in default.
    pub(crate) fn row_differs_from_default(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> bool {
        self.displayed_mutation(descriptor, settings) != descriptor.built_in_default()
    }

    /// The named choice index currently displayed for `descriptor` (optimistic pending value, else authoritative
    /// snapshot).
    pub(crate) fn displayed_choice_index(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> Option<usize> {
        let named = descriptor.values.named();
        if let Some(pending) = self.pending.get(descriptor.key) {
            return match &pending.intent {
                PendingIntent::Pin(target) => {
                    named.iter().position(|choice| choice.mutation() == *target)
                }
                PendingIntent::Reset => descriptor
                    .default_choice()
                    .and_then(|default| named.iter().position(|c| c.value == default.value)),
            };
        }
        effective_choice_index(descriptor, settings)
    }

    /// Whether `key` is currently pinned in a Config Document, reconciled with any optimistic in-flight edit
    /// (including when pinned to its own built-in default).
    pub(crate) fn row_is_pinned(&self, key: &str, model: &ClientModel) -> bool {
        match self.pending.get(key).map(|p| &p.intent) {
            Some(PendingIntent::Pin(_)) => true,
            Some(PendingIntent::Reset) => false,
            None => model.is_pinned(key),
        }
    }

    /// Every Setting key currently pinned in `model`, reconciled with any optimistic in-flight edits.
    fn effective_pinned_keys<'a>(&'a self, model: &'a ClientModel) -> Vec<&'a str> {
        let mut keys: Vec<&'a str> = model
            .pinned_settings()
            .iter()
            .map(String::as_str)
            .filter(|key| self.row_is_pinned(key, model))
            .collect();
        for (&key, pending) in &self.pending {
            if matches!(pending.intent, PendingIntent::Pin(_)) {
                keys.push(key);
            }
        }
        keys
    }
}

fn effective_choice_index(
    descriptor: &SettingDescriptor,
    settings: &EffectiveSettings,
) -> Option<usize> {
    let named = descriptor.values.named();
    let current = descriptor.effective(settings)?;
    named
        .iter()
        .position(|choice| choice.value == current.value)
}

fn default_choice_index(descriptor: &SettingDescriptor) -> usize {
    let named = descriptor.values.named();
    descriptor
        .default_choice()
        .and_then(|default| {
            named
                .iter()
                .position(|choice| choice.value == default.value)
        })
        .unwrap_or(0)
}

/// Accessible value string for a row: `"On"` / `"Off"` for a switch, `"<Words>, <pos> of <len>"` for segments.
fn accessible_value(
    kind: ControlKind,
    choices: &[SettingChoice],
    current_index: Option<usize>,
) -> String {
    match kind {
        ControlKind::Switch { on_index, .. } => {
            if current_index == Some(on_index) {
                "On".to_owned()
            } else {
                "Off".to_owned()
            }
        }
        ControlKind::Segments => match current_index.and_then(|idx| Some((idx, choices.get(idx)?)))
        {
            Some((idx, choice)) => {
                format!("{}, {} of {}", choice_words(choice), idx + 1, choices.len())
            }
            None => String::new(),
        },
    }
}

/// Accessible description for a row: the Setting's own description, plus `", pinned"` where pinned.
fn accessible_description(descriptor: &SettingDescriptor, pinned: bool) -> String {
    if pinned {
        format!("{}, pinned", descriptor.description)
    } else {
        descriptor.description.to_owned()
    }
}

impl Window {
    /// Opens the settings view when attached and not already covered by another modal overlay.
    pub(crate) fn open_settings(&mut self, tx: &mut Tx) {
        if !matches!(self.server, ServerStanding::Attached) || self.overlay_open() {
            return;
        }
        self.sidebar.choosing_scope = false;
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.sidebar.resting_on = None;
        self.model.close_subagent_picker();
        self.leave_aside();
        self.queue.focused = false;
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.settings.open = true;
        self.settings.reset_navigation();
        self.settings.errors.clear();
        self.settings.providers.shut();
        self.synced_surface = None;
        let focus_target = group_rows(self.settings.schema, SettingGroup::General)
            .first()
            .map(|descriptor| row_key(descriptor.key))
            .unwrap_or_else(|| SETTINGS_CLOSE_KEY.to_owned());
        tx.focus_when_shown(focus_target, false);
    }

    /// Shuts the settings view, resets per-group row memory, and returns keyboard focus to the main view's foot.
    pub(crate) fn close_settings(&mut self, tx: &mut Tx) {
        if !self.settings.open {
            return;
        }
        self.settings.open = false;
        self.settings.reset_navigation();
        self.settings.errors.clear();
        self.settings.providers.shut();
        self.focus_main_foot(tx);
    }

    /// Whether a Providers subview (`Registry` or `ManualForm`) is currently open, hiding the category rail and
    /// suppressing group cycling.
    fn in_providers_subview(&self) -> bool {
        self.settings.group == SettingGroup::Providers
            && self.settings.providers.subview != providers::ProvidersSubview::Detail
    }

    /// Whether group cycling (`Ctrl+Tab` / `Ctrl+Shift+Tab`) is suppressed by a Providers subview or removal dialog.
    fn group_cycling_suppressed(&self) -> bool {
        self.in_providers_subview()
            || (self.settings.group == SettingGroup::Providers
                && self.settings.providers.removal.is_some())
    }

    /// Switches the displayed group from a rail/pill focus change without moving focus out of the rail.
    fn select_settings_group_from_rail(&mut self, group: SettingGroup) {
        if !self.settings.open || self.group_cycling_suppressed() {
            return;
        }
        let was = self.settings.group;
        self.settings.group = group;
        self.settings.providers.leave_subview();
        if was != SettingGroup::Providers && group == SettingGroup::Providers {
            self.read_providers();
        }
    }

    /// Moves keyboard focus to `group` inside the category rail/pill strip (selection-follows-focus).
    fn focus_rail_group(&mut self, group: SettingGroup, tx: &mut Tx) {
        self.select_settings_group_from_rail(group);
        let key = nav_key(group);
        tx.focus(key.clone(), true);
        tx.scroll_into_view_in(SETTINGS_RAIL_KEY, key);
    }

    /// Moves keyboard focus into the currently shown group's content pane (its remembered row, or the Providers list).
    fn focus_active_group_content(&mut self, show_ring: bool, tx: &mut Tx) {
        if self.settings.group == SettingGroup::Providers {
            self.focus_providers_list(tx);
            return;
        }
        let rows = group_rows(self.settings.schema, self.settings.group);
        let idx = self.settings.selected_row(self.settings.group);
        let target = rows
            .get(idx)
            .or_else(|| rows.first())
            .map(|descriptor| row_key(descriptor.key))
            .unwrap_or_else(|| SETTINGS_CLOSE_KEY.to_owned());
        tx.focus_when_shown(target.clone(), show_ring);
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, target);
    }

    /// Shows `group`, scrolls its rail/pill item into view, reads Providers afresh when entering `Providers`, and
    /// moves focus into the newly shown group's remembered row (or Providers list).
    pub(crate) fn show_settings_group(
        &mut self,
        group: SettingGroup,
        show_ring: bool,
        tx: &mut Tx,
    ) {
        if !self.settings.open || self.group_cycling_suppressed() {
            return;
        }
        self.select_settings_group_from_rail(group);
        tx.scroll_into_view_in(SETTINGS_RAIL_KEY, nav_key(group));
        self.focus_active_group_content(show_ring, tx);
    }

    /// Answers the settings view's semantic commands of its own: cycling groups (`SettingsTabNext` /
    /// `SettingsTabPrevious`, wrapping across all 7 `PANEL_GROUPS` and suppressed inside Providers subviews or removal
    /// confirmation) and the Providers group's commands. Answers whether `command` did anything.
    pub(crate) fn run_settings_command(&mut self, command: SemanticCommandId, tx: &mut Tx) -> bool {
        let step = match command {
            SemanticCommandId::SettingsTabPrevious => PANEL_GROUPS.len() - 1,
            SemanticCommandId::SettingsTabNext => 1,
            _ => return self.run_providers_command(command, tx),
        };
        if !self.settings.open || self.group_cycling_suppressed() {
            return false;
        }
        let current = panel_group_index(self.settings.group);
        let next = PANEL_GROUPS[(current + step) % PANEL_GROUPS.len()];
        self.show_settings_group(next, true, tx);
        true
    }

    /// Moves the active group's selection to `row_index`, focuses that row, and keeps it in view.
    fn focus_setting_row(&mut self, row_index: usize, show_ring: bool, tx: &mut Tx) {
        let group = self.settings.group;
        let rows = group_rows(self.settings.schema, group);
        if rows.is_empty() {
            return;
        }
        let clamped = row_index.min(rows.len() - 1);
        self.settings.set_selected_row(group, clamped);
        let key = row_key(rows[clamped].key);
        tx.focus(key.clone(), show_ring);
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, key);
    }

    /// Steps the highlighted row in the active group by `step` (`↑`/`↓`, or `⌃P`/`⌃N` on macOS), clamping at ends.
    fn move_setting_row(&mut self, step: ListStep, tx: &mut Tx) {
        let group = self.settings.group;
        let rows = group_rows(self.settings.schema, group);
        if rows.is_empty() {
            return;
        }
        let current = self.settings.selected_row(group).min(rows.len() - 1);
        let next = match step {
            ListStep::Previous => current.saturating_sub(1),
            ListStep::Next => (current + 1).min(rows.len() - 1),
        };
        self.focus_setting_row(next, true, tx);
    }

    /// Picks `choice_index` for the Setting at `row_index` in the active group, updating optimistically and asking the
    /// Server to pin it.
    fn apply_setting_choice(&mut self, row_index: usize, choice_index: usize) {
        let rows = group_rows(self.settings.schema, self.settings.group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        self.apply_descriptor_choice(descriptor, choice_index);
    }

    /// Optimistically applies an arbitrary `mutation` (Fixed choice or Open value) for `descriptor` and sends it to
    /// the Server.
    pub(crate) fn apply_descriptor_mutation(
        &mut self,
        descriptor: &'static SettingDescriptor,
        mutation: SettingMutation,
    ) {
        let request_id = self.settings.take_request_id();
        self.settings.errors.remove(descriptor.key);
        self.settings.pending.insert(
            descriptor.key,
            PendingEdit {
                request_id,
                intent: PendingIntent::Pin(mutation.clone()),
            },
        );
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(mutation),
        })]);
    }

    /// Picks `choice_index` for `descriptor`, updating optimistically and asking the Server to pin it.
    pub(crate) fn apply_descriptor_choice(
        &mut self,
        descriptor: &'static SettingDescriptor,
        choice_index: usize,
    ) {
        let Some(choices) = fixed_choices(descriptor) else {
            return;
        };
        let Some(choice) = choices.get(choice_index) else {
            return;
        };
        if self
            .settings
            .displayed_choice_index(descriptor, self.model.settings())
            == Some(choice_index)
            && !self.settings.errors.contains_key(descriptor.key)
        {
            return;
        }
        self.apply_descriptor_mutation(descriptor, choice.mutation());
    }

    /// Steps the value of the Setting at `row_index` in the active group by `delta` (`←` / `→` or screen-reader
    /// Decrement / Increment), stopping at either end without wrapping.
    pub(crate) fn step_setting_value(&mut self, row_index: usize, delta: i32) {
        if delta == 0 {
            return;
        }
        let rows = group_rows(self.settings.schema, self.settings.group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        let Some(choices) = fixed_choices(descriptor) else {
            return;
        };
        let kind = control_kind(choices);
        let current = self
            .settings
            .displayed_choice_index(descriptor, self.model.settings())
            .unwrap_or_else(|| default_choice_index(descriptor));
        let target = match kind {
            ControlKind::Switch {
                off_index,
                on_index,
            } => {
                if delta < 0 {
                    if current == off_index {
                        return;
                    }
                    off_index
                } else {
                    if current == on_index {
                        return;
                    }
                    on_index
                }
            }
            ControlKind::Segments => {
                let step = delta.unsigned_abs() as usize;
                let next = if delta < 0 {
                    current.saturating_sub(step)
                } else {
                    (current + step).min(choices.len() - 1)
                };
                if next == current {
                    return;
                }
                next
            }
        };
        self.apply_setting_choice(row_index, target);
    }

    /// Advances the Setting at `row_index` in the active group to its next value round (wrapping past the last), as
    /// `Space` and clicking a switch do.
    fn cycle_setting_value(&mut self, row_index: usize) {
        let rows = group_rows(self.settings.schema, self.settings.group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        let Some(choices) = fixed_choices(descriptor) else {
            return;
        };
        let kind = control_kind(choices);
        let current = self
            .settings
            .displayed_choice_index(descriptor, self.model.settings())
            .unwrap_or_else(|| default_choice_index(descriptor));
        let target = match kind {
            ControlKind::Switch {
                off_index,
                on_index,
            } => {
                if current == on_index {
                    off_index
                } else {
                    on_index
                }
            }
            ControlKind::Segments => (current + 1) % choices.len(),
        };
        self.apply_setting_choice(row_index, target);
    }

    /// Removes the pin on the Setting at `row_index` in the active group (`⌘D` / `Ctrl+D` or `"Reset"`), sending
    /// `descriptor.reset` to the Server so its built-in default resumes.
    fn reset_setting(&mut self, row_index: usize) {
        let rows = group_rows(self.settings.schema, self.settings.group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        self.reset_descriptor(descriptor);
    }

    /// Removes the pin on `descriptor`, sending its reset to the Server so its built-in default resumes.
    pub(crate) fn reset_descriptor(&mut self, descriptor: &'static SettingDescriptor) {
        let request_id = self.settings.take_request_id();
        self.settings.errors.remove(descriptor.key);
        self.settings.pending.insert(
            descriptor.key,
            PendingEdit {
                request_id,
                intent: PendingIntent::Reset,
            },
        );
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(descriptor.reset.clone()),
        })]);
    }

    /// Handles a failed Setting save from the Server: springs the control back and announces the error.
    pub(crate) fn handle_setting_mutation_failed(&mut self, tx: &mut Tx, request_id: u64) {
        if self.settings.fail_request(request_id) {
            tx.announce(SAVE_FAILED_MESSAGE, LiveRegion::Assertive);
        }
    }
}

/// Sheet-level key preview: `Esc` and `⌘,` / `Ctrl+,` shut the sheet, `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle groups
/// across `PANEL_GROUPS` (suppressed in Providers subviews and removal confirmation), `Return` enters content from the
/// category rail and otherwise does nothing, and bare `Tab` / `Shift+Tab` pass through to Rune's modal focus trap.
fn sheet_key_preview(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == RuneKey::Escape && bare(ev.mods) {
        if !tx.key_repeat()
            && !window.run_settings_command(SemanticCommandId::SettingsProviderLeave, tx)
        {
            window.close_settings(tx);
        }
        return true;
    }
    if pressed(window.platform, ev) == Some(SemanticCommandId::SettingsOpen) {
        if !tx.key_repeat() {
            window.close_settings(tx);
        }
        return true;
    }
    if matches_chord(
        window.platform,
        ev,
        Chord::new(ModelKey::Tab, Modifiers::CONTROL | Modifiers::SHIFT),
    ) {
        if !tx.key_repeat() {
            let _ = window.run_settings_command(SemanticCommandId::SettingsTabPrevious, tx);
        }
        return true;
    }
    if matches_chord(
        window.platform,
        ev,
        Chord::new(ModelKey::Tab, Modifiers::CONTROL),
    ) {
        if !tx.key_repeat() {
            let _ = window.run_settings_command(SemanticCommandId::SettingsTabNext, tx);
        }
        return true;
    }
    if ev.key == RuneKey::Enter && bare(ev.mods) {
        if tx.focus_within(SETTINGS_RAIL_KEY) {
            return false;
        }
        // Return does nothing on the close button or Fixed rows (spec E12).
        return true;
    }
    false
}

/// Category rail / pill strip key handler: arrows (`↑`/`↓`, `⌃P`/`⌃N` on macOS, `←`/`→`) wrap across `PANEL_GROUPS`
/// with selection-follows-focus; `Home`/`End` clamp to first/last; `Enter` steps into the active group's content pane.
fn rail_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == RuneKey::Enter && bare(ev.mods) {
        if !tx.key_repeat() {
            window.focus_active_group_content(true, tx);
        }
        return true;
    }
    let current = panel_group_index(window.settings.group);
    if let Some(step) = list_step(window.platform, ev) {
        let next = match step {
            ListStep::Previous => (current + PANEL_GROUPS.len() - 1) % PANEL_GROUPS.len(),
            ListStep::Next => (current + 1) % PANEL_GROUPS.len(),
        };
        window.focus_rail_group(PANEL_GROUPS[next], tx);
        return true;
    }
    if !bare(ev.mods) {
        return false;
    }
    match ev.key {
        RuneKey::Left => {
            let next = (current + PANEL_GROUPS.len() - 1) % PANEL_GROUPS.len();
            window.focus_rail_group(PANEL_GROUPS[next], tx);
            true
        }
        RuneKey::Right => {
            let next = (current + 1) % PANEL_GROUPS.len();
            window.focus_rail_group(PANEL_GROUPS[next], tx);
            true
        }
        RuneKey::Home => {
            window.focus_rail_group(PANEL_GROUPS[0], tx);
            true
        }
        RuneKey::End => {
            window.focus_rail_group(PANEL_GROUPS[PANEL_GROUPS.len() - 1], tx);
            true
        }
        _ => false,
    }
}

/// List-level key handler, active only while a Setting row inside the list holds focus (not while the close button or
/// category rail holds focus).
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let selected = window.settings.selected_row(window.settings.group);
    if let Some(step) = list_step(window.platform, ev) {
        window.move_setting_row(step, tx);
        return true;
    }
    if matches_chord(window.platform, ev, Chord::primary('d')) {
        if !tx.key_repeat() {
            window.reset_setting(selected);
        }
        return true;
    }
    if !bare(ev.mods) {
        return false;
    }
    match &ev.key {
        RuneKey::Left => {
            window.step_setting_value(selected, -1);
            true
        }
        RuneKey::Right => {
            window.step_setting_value(selected, 1);
            true
        }
        RuneKey::Text(text) if text == " " => {
            if !tx.key_repeat() {
                window.cycle_setting_value(selected);
            }
            true
        }
        RuneKey::PageUp => {
            tx.scroll_page(SETTINGS_LIST_KEY, -1);
            true
        }
        RuneKey::PageDown => {
            tx.scroll_page(SETTINGS_LIST_KEY, 1);
            true
        }
        RuneKey::Home => {
            window.focus_setting_row(0, true, tx);
            true
        }
        RuneKey::End => {
            let count = group_rows(window.settings.schema, window.settings.group).len();
            if count > 0 {
                window.focus_setting_row(count - 1, true, tx);
            }
            true
        }
        _ => false,
    }
}

/// Draws the settings modal sheet over a scrim into `layer` when open, and over it the confirmation a Provider's
/// removal opens.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if !window.settings.open {
        return;
    }
    let c = &kit.c;
    let available_width = (window.layout_width - 2.0 * SHEET_MARGIN).max(0.0);
    let available_height = (window.viewport[1] - 2.0 * SHEET_MARGIN).max(0.0);
    #[cfg(any(debug_assertions, test))]
    let sheet_width = match window.settings.preview_width {
        Some(width) => width.min(available_width),
        None => available_width.min(SHEET_MAX_WIDTH),
    };
    #[cfg(not(any(debug_assertions, test)))]
    let sheet_width = available_width.min(SHEET_MAX_WIDTH);
    let sheet_height = available_height.min(SHEET_MAX_HEIGHT);

    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .build(kit)
        .key(SETTINGS_CLOSE_KEY)
        .size(22.0, 22.0)
        .help(tooltip_with_chord("Close", &esc_hint))
        .shortcut_hint(esc_hint)
        .on_press_tx(Window::close_settings);

    let in_subview = window.in_providers_subview();
    let header = if in_subview {
        providers::breadcrumb(window, kit, close_button)
    } else {
        header(kit, close_button)
    };

    let wide = sheet_width >= RAIL_BREAKPOINT;
    let stacked = sheet_width < STACK_THRESHOLD;
    let inner_height = (sheet_height - HEADER_HEIGHT - 2.0).max(0.0);
    let content_height = if in_subview || wide {
        inner_height
    } else {
        (inner_height - PILL_STRIP_HEIGHT).max(0.0)
    };

    let content = if window.settings.group == SettingGroup::Providers {
        let geometry = providers::Geometry {
            body_height: (content_height - FOOTER_HEIGHT).max(0.0),
            narrow: sheet_width < providers::TWO_COLUMN_FLOOR,
        };
        let mut pane = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(content_height)
            .min_h(0.0)
            .child(providers::body(window, kit, geometry));
        if !in_subview {
            pane = pane.child(providers::footer(window, kit));
        }
        pane
    } else {
        group_content(window, content_height, stacked, kit)
    };

    let body = if in_subview {
        content
    } else if wide {
        row()
            .w_full()
            .h(inner_height)
            .min_h(0.0)
            .child(vertical_category_rail(window, kit))
            .child(content)
    } else {
        col()
            .w_full()
            .h(inner_height)
            .min_h(0.0)
            .child(horizontal_pill_strip(window, kit))
            .child(content)
    };

    let panel = col()
        .key(SETTINGS_SHEET_KEY)
        .role("dialog")
        .label("Settings")
        .w_full()
        .max_w(sheet_width)
        .h(sheet_height)
        .min_h(0.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body);

    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, Window::close_settings)
        .modal_click_outside(true)
        .on_key_preview(sheet_key_preview);

    layer.push(
        el().key(SETTINGS_SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key(SETTINGS_LAYER_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(SHEET_MARGIN)
            .center()
            .child(panel),
    );
    providers::removal::view(window, kit, layer);
}

/// The sheet's header: `"Settings"` on the left and the `Close` button on the right.
fn header(kit: &Kit, close_button: El) -> El {
    let c = &kit.c;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);
    row()
        .key(SETTINGS_HEADER_KEY)
        .w_full()
        .h(HEADER_HEIGHT)
        .px(20.0)
        .center_y()
        .justify_between()
        .gap(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text("Settings")
                .key(SETTINGS_TITLE_KEY)
                .font(title_font)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .child(close_button)
}

/// Count of pinned Settings in `group` for desktop, reconciled with optimistic in-flight edits.
fn rail_pinned_count(window: &Window, group: SettingGroup) -> usize {
    let pinned_keys = window.settings.effective_pinned_keys(&window.model);
    group_pinned_count(
        window.settings.schema,
        group,
        ClientKind::Desktop,
        pinned_keys,
    )
}

/// Shared tab item for both the wide vertical category rail and the medium/compact horizontal pill strip.
fn category_nav_item(
    window: &Window,
    idx: usize,
    group: SettingGroup,
    horizontal: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let selected = group == window.settings.group;
    let pinned_count = rail_pinned_count(window, group);
    let label_font = match (horizontal, selected) {
        (false, true) => kit.ty.ui_medium,
        (false, false) => kit.ty.ui,
        (true, true) => kit.ty.small_medium,
        (true, false) => kit.ty.small,
    };
    let mut label = text(group.label()).font(label_font).color(if selected {
        c.text_base
    } else {
        c.text_muted
    });
    if !horizontal {
        label = label.truncate().grow(1.0).min_w(0.0);
    }

    let mut item = row()
        .key(nav_key(group))
        .role("tab")
        .label(group.label())
        .position_in_set(idx + 1, PANEL_GROUPS.len())
        .focusable(true)
        .focus_selected(selected)
        .on_focus_change(move |window: &mut Window, focused: bool, _| {
            if focused {
                window.select_settings_group_from_rail(group);
            }
        })
        .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
            window.show_settings_group(group, false, tx);
        })
        .center_y()
        .cursor(Cursor::Pointer)
        .hover_fill(c.hover)
        .child(label);

    item = if horizontal {
        item.px(10.0).py(6.0).gap(5.0).radius(6.0)
    } else {
        item.w_full()
            .px(10.0)
            .py(8.0)
            .radius(7.0)
            .justify_between()
            .gap(6.0)
    };
    if selected {
        item = item.fill(c.layer_02);
    }
    if pinned_count > 0 {
        item = item.description(format!("{pinned_count} pinned")).child(
            text(pinned_count.to_string())
                .key(nav_count_key(group))
                .font(kit.ty.small)
                .color(c.text_faint)
                .a11y_hidden(),
        );
    }
    item
}

/// Left vertical category rail (`196 pt` wide) shown at sheet widths `>= 760 pt`.
fn vertical_category_rail(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let mut rail = col()
        .key(SETTINGS_RAIL_KEY)
        .role("tablist")
        .label("Settings")
        .orientation(Orientation::Vertical)
        .focus_group()
        .on_key(rail_key)
        .w(RAIL_WIDTH)
        .h_full()
        .min_h(0.0)
        .px(10.0)
        .py(12.0)
        .gap(2.0)
        .fill(c.bg_base)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for (idx, group) in PANEL_GROUPS.into_iter().enumerate() {
        rail = rail.child(category_nav_item(window, idx, group, false, kit));
    }
    rail
}

/// Fixed `44 pt` horizontally scrollable single-row pill strip shown at sheet widths `< 760 pt`.
fn horizontal_pill_strip(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let mut strip = row()
        .key(SETTINGS_RAIL_KEY)
        .role("tablist")
        .label("Settings")
        .orientation(Orientation::Horizontal)
        .focus_group()
        .on_key(rail_key)
        .w_full()
        .h(PILL_STRIP_HEIGHT)
        .min_w(0.0)
        .px(12.0)
        .gap(4.0)
        .center_y()
        .fill(c.bg_base)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .scroll_x();

    for (idx, group) in PANEL_GROUPS.into_iter().enumerate() {
        strip = strip.child(category_nav_item(window, idx, group, true, kit));
    }
    strip
}

/// Renders the scrollable content pane for any non-Providers group.
fn group_content(window: &Window, content_height: f32, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let group = window.settings.group;
    let rows = group_rows(window.settings.schema, group);
    let has_update_card =
        group == SettingGroup::General && software_update_mode_in(window.settings.schema).is_some();

    let mut scroll = col()
        .key(SETTINGS_LIST_KEY)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(content_height)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text(group.label())
                .key(group_key(group))
                .role("heading")
                .level(2)
                .font(TextStyle {
                    size: 16.0,
                    line_height: 22.0,
                    ..kit.ty.ui_medium
                })
                .color(c.text_base)
                .px(20.0)
                .pt(14.0)
                .pb(4.0),
        );

    if has_update_card {
        scroll = scroll.child(
            col()
                .w_full()
                .px(12.0)
                .pt(4.0)
                .child(crate::update::card::summary_view(window, kit)),
        );
    }

    scroll = scroll.child(group_rows_view(
        window,
        group,
        &rows,
        has_update_card,
        stacked,
        kit,
    ));

    scroll
}

/// Renders the active non-Providers group's rows inside a single roving `listbox` `focus_group`.
fn group_rows_view(
    window: &Window,
    group: SettingGroup,
    rows: &[&'static SettingDescriptor],
    has_update_card: bool,
    stacked: bool,
    kit: &Kit,
) -> El {
    let total_rows = rows.len();
    let selected = if total_rows == 0 {
        0
    } else {
        window.settings.selected_row(group).min(total_rows - 1)
    };

    let mut rows_col = col()
        .key(SETTINGS_ROWS_KEY)
        .role("listbox")
        .label(group.label())
        .focus_group()
        .w_full()
        .px(12.0)
        .pt(if has_update_card { 0.0 } else { 8.0 })
        .pb(12.0)
        .gap(2.0)
        .on_key(list_key);

    for (row_idx, &descriptor) in rows.iter().enumerate() {
        let placement = RowPlacement {
            group,
            index: row_idx,
            total: total_rows,
            selected: row_idx == selected,
            stacked,
        };
        let row_el = setting_row(window, descriptor, placement, kit);
        if has_update_card && row_idx == 0 {
            rows_col = rows_col.child(crate::update::card::mode_slot(row_el, kit));
        } else {
            rows_col = rows_col.child(row_el);
        }
    }
    rows_col
}

/// Position and layout context for a Setting row inside its group's `listbox`.
#[derive(Clone, Copy)]
pub(crate) struct RowPlacement {
    pub(crate) group: SettingGroup,
    pub(crate) index: usize,
    pub(crate) total: usize,
    pub(crate) selected: bool,
    pub(crate) stacked: bool,
}

/// Draws one Setting row: a single accessible item whose inner controls are inert (not Tab stops) and hidden from the
/// accessibility tree, wrapped in pointer targets so mouse interaction works directly.
pub(crate) fn setting_row(
    window: &Window,
    descriptor: &'static SettingDescriptor,
    placement: RowPlacement,
    kit: &Kit,
) -> El {
    let RowPlacement {
        group,
        index: row_idx,
        total: total_rows,
        selected: is_selected,
        stacked,
    } = placement;
    let c = &kit.c;
    let choices = fixed_choices(descriptor).expect("listed settings have fixed choices");
    let kind = control_kind(choices);
    let current_index = window
        .settings
        .displayed_choice_index(descriptor, window.model.settings());
    let pinned = window.settings.row_is_pinned(descriptor.key, &window.model);
    let error = window.settings.errors.get(descriptor.key).copied();
    let value_words = accessible_value(kind, choices, current_index);
    let description_words = accessible_description(descriptor, pinned);

    let mut label_line = row().center_y().gap(6.0);
    if pinned {
        label_line = label_line.child(
            el().key(row_dot_key(descriptor.key))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(c.bg_accent),
        );
    }
    label_line = label_line.child(
        text(descriptor.label)
            .key(row_label_key(descriptor.key))
            .font(kit.ty.ui_medium)
            .color(c.text_base),
    );

    let text_block = col().gap(2.0).min_w(0.0).child(label_line).child(
        text(descriptor.description)
            .key(row_description_key(descriptor.key))
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap(),
    );

    let control = match kind {
        ControlKind::Switch { on_index, .. } => {
            let is_on = current_index == Some(on_index);
            el().key(row_switch_key(descriptor.key))
                .cursor(Cursor::Pointer)
                .on_background_press_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.focus_setting_row(row_idx, false, tx);
                    window.cycle_setting_value(row_idx);
                })
                .child(Switch::new(is_on).build(kit).inert())
        }
        ControlKind::Segments => {
            // Workaround over Rune at rev `07bf8c5`: `rune_kit::SegmentedControl` hard-codes `.focus_group()` and
            // `.focusable(true)` segments with `.on_press_tx(...)` and fixed `"segment{i}"` keys. Nesting it inside a
            // settings row would add inner Tab stops (and making it `.inert()` disables per-segment pointer presses),
            // whereas E12 requires the row list to be a single Tab stop and inner controls to stay hidden from the
            // accessibility tree. Building the same track and spring indicator directly over `SegmentedMetrics` and
            // `.on_background_press_tx(...)` goes away once `SegmentedControl` supports non-focusable pointer-only
            // segments with caller-scoped keys.
            let m = kit
                .metrics
                .segmented
                .unwrap_or_else(|| SegmentedMetrics::kit(kit));
            let inner_h = m.height - 2.0 * m.inset;
            let inner_r = (m.radius - m.inset).max(0.0);
            let font = TextStyle {
                line_height: 13.0,
                ..kit.ty.ui
            };
            let mut seg_row = row()
                .equal_columns(choices.len())
                .h(m.height)
                .center_y()
                .radius(m.radius)
                .fill(c.layer_01)
                .padding(m.inset)
                .gap(m.gap)
                .box_shadow(rune::Shadow {
                    spread: 0.5,
                    color: c.border_base,
                    ..Default::default()
                });
            if let Some(sel) = current_index {
                seg_row = seg_row.child(
                    el().key("indicator")
                        .grid_cell(sel)
                        .h(inner_h)
                        .radius(inner_r)
                        .fill(c.bg_base)
                        .box_shadow(rune::Shadow {
                            spread: 0.5,
                            color: c.border_strong,
                            ..Default::default()
                        })
                        .token_motion(kit.motion.control),
                );
            }
            for (choice_idx, choice) in choices.iter().enumerate() {
                let on = current_index == Some(choice_idx);
                let ink = if on { c.text_base } else { c.text_muted };
                let label = text(choice_words(choice)).font(font).color(ink).truncate();
                let mut seg = row()
                    .key(row_segment_key(descriptor.key, choice_idx))
                    .grid_cell(choice_idx)
                    .grow(1.0)
                    .shrink()
                    .h(inner_h)
                    .px(m.padding_x)
                    .center()
                    .radius(inner_r)
                    .cursor(Cursor::Pointer)
                    .on_background_press_tx(move |window: &mut Window, tx: &mut Tx| {
                        window.focus_setting_row(row_idx, false, tx);
                        window.apply_setting_choice(row_idx, choice_idx);
                    })
                    .child(if !on {
                        label.group_color(c.text_base)
                    } else {
                        label
                    });
                if !on {
                    seg = kit.interactive(seg);
                }
                seg_row = seg_row.child(seg);
            }
            seg_row
        }
    };

    let mut controls = row()
        .key(row_control_key(descriptor.key))
        .center_y()
        .gap(8.0)
        .instant_changes();
    if pinned {
        let reset = el()
            .key(row_reset_key(descriptor.key))
            .cursor(Cursor::Pointer)
            .on_background_press_tx(move |window: &mut Window, tx: &mut Tx| {
                window.focus_setting_row(row_idx, false, tx);
                window.reset_setting(row_idx);
            })
            .child(
                Button::new("Reset")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .build(kit)
                    .inert(),
            );
        if stacked {
            controls = controls.child(control).child(reset);
        } else {
            controls = controls.child(reset).child(control);
        }
    } else {
        controls = controls.child(control);
    }

    let content = if stacked {
        col()
            .w_full()
            .gap(8.0)
            .a11y_hidden()
            .child(text_block.w_full())
            .child(controls)
    } else {
        row()
            .w_full()
            .center_y()
            .gap(16.0)
            .a11y_hidden()
            .child(text_block.grow(1.0).shrink())
            .child(controls)
    };

    let mut item = col()
        .key(row_key(descriptor.key))
        .label(descriptor.label)
        .a11y_value(value_words)
        .description(description_words)
        .position_in_set(row_idx + 1, total_rows)
        .focusable(true)
        .focus_selected(is_selected)
        .on_focus_change(move |window: &mut Window, focused: bool, _| {
            if focused {
                window.settings.set_selected_row(group, row_idx);
            }
        })
        .on_step(move |window: &mut Window, delta: i32, _| {
            window.step_setting_value(row_idx, delta);
        })
        .w_full()
        .px(10.0)
        .py(10.0)
        .gap(6.0)
        .radius(8.0)
        .hover_fill(c.hover)
        .child(content);

    item = match kind {
        ControlKind::Switch { on_index, .. } => {
            item.role("switch").checked(current_index == Some(on_index))
        }
        ControlKind::Segments => item.role("option"),
    };

    if is_selected {
        item = item.fill(c.layer_02);
    }
    if let Some(error_text) = error {
        item = item.child(
            text(error_text)
                .key(row_error_key(descriptor.key))
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap()
                .a11y_hidden(),
        );
    }
    item
}

/// Builds the Sidebar foot's settings gear button, carrying its platform-formatted chord in its tooltip and shortcut
/// hint.
pub(crate) fn gear_button(window: &Window, kit: &Kit) -> El {
    let mut button = IconButton::new(&GEAR_ICON)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Settings")
        .on_press_tx(Window::open_settings)
        .build(kit)
        .key(GEAR_BUTTON_KEY)
        .preserve_focus_on_press(true);
    if let Some(chord) = command_label(window.platform, SemanticCommandId::SettingsOpen) {
        button = button
            .help(tooltip_with_chord("Settings", &chord))
            .shortcut_hint(chord);
    } else {
        button = button.help("Settings");
    }
    button
}
