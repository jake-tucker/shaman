//! The desktop app's settings view: a modal sheet over a scrim with two tabs a segmented switcher in its header
//! chooses between (spec #919, Slice G). **General** lists every Client Setting the app reads that takes fixed named
//! values, under the schema's group headings in schema order (spec E12, seam 2), in a sheet `680 pt` wide.
//! **Providers** widens the sheet to `900×640 pt` and manages every Provider its Server hosts ([`providers`]).
//!
//! The General tab names no Setting in this module's code: it picks rows purely by [`lists_setting`] over a
//! `&'static [SettingDescriptor]` table (defaulting to [`SCHEMA`]), chooses each row's control purely by
//! [`control_kind`] (a switch for a two-choice `true`/`false` Setting, a segmented control otherwise), formats values
//! in words derived from their Config Document spelling, and applies or resets each change through the same Server
//! administration call the TUI's settings panel makes. The Providers tab changes its Settings through that call too.
//!
//! The settings view is usable at any time once attached, every value in it being its Server's.

use std::collections::HashMap;

use rune::{
    Cursor, El, Icon, Key as RuneKey, KeyEvent, LiveRegion, ScrollSpec, TextStyle, Tx, col, el,
    row, text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, SegmentedMetrics,
    Switch,
};
use shaman_client_model::chord::{Chord, Key as ModelKey};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    ClientKind, EffectiveSettings, SettingScope,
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

/// Maximum width of the settings modal sheet, in points (spec E12).
pub(crate) const SHEET_MAX_WIDTH: f32 = 680.0;

/// Minimum clearance between the settings modal sheet and any window edge, in points (spec E12).
pub(crate) const SHEET_MARGIN: f32 = 24.0;

/// Sheet width below which each row stacks its control beneath its label and description (spec E12).
pub(crate) const STACK_THRESHOLD: f32 = 560.0;

/// Maximum height of the settings modal sheet, in points, capped further by the window's own height minus margins.
const SHEET_MAX_HEIGHT: f32 = 680.0;

/// Foot note shown at the bottom of the settings view: what it does not change (spec #919, G1).
pub(crate) const FOOT_NOTE: &str =
    "Serving, workspace roots, and derivation settings are changed in the TUI.";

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
pub(crate) const SETTINGS_LIST_KEY: &str = "settings-list";
pub(crate) const SETTINGS_ROWS_KEY: &str = "settings-rows";
pub(crate) const SETTINGS_FOOT_KEY: &str = "settings-foot";
pub(crate) const SETTINGS_TABS_KEY: &str = "settings-tabs";
pub(crate) const SETTINGS_BACK_KEY: &str = "settings-back";
pub(crate) const SETTINGS_FOOT_NOTE_KEY: &str = "settings-foot-note";

/// The sheet's header height on both tabs, and its footer's on the Providers tab: fixed, so the Providers tab's body
/// between them has a height of its own to bound its scroll viewports by.
pub(crate) const HEADER_HEIGHT: f32 = 52.0;
pub(crate) const FOOTER_HEIGHT: f32 = 48.0;

/// The width of the header's tab switcher.
const TABS_WIDTH: f32 = 210.0;

/// The tabs of the settings view, in the order its switcher shows them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SettingsTab {
    #[default]
    General,
    Providers,
}

impl SettingsTab {
    pub(crate) const ALL: [Self; 2] = [Self::General, Self::Providers];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Providers => "Providers",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0)
    }
}

/// Element key for a tab's segment in the header's switcher.
pub(crate) fn tab_key(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => "settings-tab-general",
        SettingsTab::Providers => "settings-tab-providers",
    }
}

/// The Sidebar foot's gear icon, drawn with 1pt strokes matching Rune's built-in shell icons.
pub(crate) static GEAR_ICON: Icon = Icon {
    name: "shaman-settings-gear",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.25" stroke="currentColor" stroke-width="1" fill="none"/><circle cx="8" cy="8" r="4.75" stroke="currentColor" stroke-width="1" fill="none"/><path d="M8 1.75v1.5M8 12.75v1.5M1.75 8h1.5M12.75 8h1.5M3.58 3.58l1.06 1.06M11.36 11.36l1.06 1.06M12.42 3.58l-1.06 1.06M4.64 11.36l-1.06 1.06" stroke="currentColor" stroke-width="1" stroke-linecap="round"/>"#,
};

/// Element key for a group heading in the settings list.
pub(crate) fn group_key(group: SettingGroup) -> String {
    format!("settings-group-{}", group.name())
}

/// Element key for a Setting's row (its single accessible item).
pub(crate) fn row_key(setting_key: &str) -> String {
    format!("settings-row-{setting_key}")
}

/// Element key for the modified-from-default dot before a row's label.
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

/// Element key for a modified row's "Reset" pointer press target.
pub(crate) fn row_reset_key(setting_key: &str) -> String {
    format!("settings-reset-{setting_key}")
}

/// Element key for a row's save-failure error line.
pub(crate) fn row_error_key(setting_key: &str) -> String {
    format!("settings-error-{setting_key}")
}

/// The kind of control a listed Setting takes, derived solely from its choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlKind {
    /// A boolean toggle: exactly two choices spelled `"true"` and `"false"` (in either order).
    Switch { off_index: usize, on_index: usize },
    /// A segmented control presenting each choice in schema order.
    Segments,
}

/// Whether `descriptor` is listed in the desktop app's minimal settings view: a Client Setting governing the desktop
/// app whose accepted values are a non-empty fixed set of named choices.
pub(crate) fn lists_setting(descriptor: &SettingDescriptor) -> bool {
    matches!(descriptor.scope, SettingScope::Client { .. })
        && descriptor.scope.offered_to(ClientKind::Desktop)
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

/// The heading for `group` in plain sentence-cased words (`"Appearance"`, `"General"`, `"Transcript"`,
/// `"Source control"`, etc.).
pub(crate) fn group_heading(group: SettingGroup) -> String {
    words_from_spelling(group.name())
}

/// Every listed row of `schema`, grouped under non-empty groups in `SettingGroup::ALL` order, with rows inside each
/// group kept in `schema`'s order and tagged with their flat index `0..N`.
pub(crate) fn grouped_rows(
    schema: &'static [SettingDescriptor],
) -> Vec<(SettingGroup, Vec<(usize, &'static SettingDescriptor)>)> {
    let mut groups = Vec::new();
    let mut flat_index = 0usize;
    for group in SettingGroup::ALL {
        let mut entries = Vec::new();
        for descriptor in schema {
            if descriptor.group == group && lists_setting(descriptor) {
                entries.push((flat_index, descriptor));
                flat_index += 1;
            }
        }
        if !entries.is_empty() {
            groups.push((group, entries));
        }
    }
    groups
}

/// Every listed row of `schema` in flat top-to-bottom display order (matching [`grouped_rows`]).
pub(crate) fn listed_rows(schema: &'static [SettingDescriptor]) -> Vec<&'static SettingDescriptor> {
    grouped_rows(schema)
        .into_iter()
        .flat_map(|(_, entries)| entries.into_iter().map(|(_, descriptor)| descriptor))
        .collect()
}

/// An optimistic in-flight Setting mutation awaiting the Server's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingEdit {
    request_id: u64,
    choice_index: usize,
}

/// State held on [`Window`] for the desktop app's settings view.
#[derive(Clone)]
pub(crate) struct SettingsView {
    open: bool,
    schema: &'static [SettingDescriptor],
    /// The tab on show.
    pub(crate) tab: SettingsTab,
    /// What the Providers tab holds.
    pub(crate) providers: providers::ProvidersView,
    pub(crate) selected: usize,
    next_request_id: u64,
    pending: HashMap<&'static str, PendingEdit>,
    errors: HashMap<&'static str, &'static str>,
    /// Debug/test scene override forcing the narrow (`< 560` pt) stacked layout at default snapshot size.
    #[cfg(any(debug_assertions, test))]
    pub(crate) narrow_preview: bool,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self {
            open: false,
            schema: SCHEMA,
            tab: SettingsTab::General,
            providers: providers::ProvidersView::default(),
            selected: 0,
            next_request_id: 1,
            pending: HashMap::new(),
            errors: HashMap::new(),
            #[cfg(any(debug_assertions, test))]
            narrow_preview: false,
        }
    }
}

impl SettingsView {
    /// Whether the settings sheet is currently open.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Replaces the schema table the view lists from, for tests verifying schema-driven row and control selection.
    #[cfg(test)]
    pub(crate) fn set_schema(&mut self, schema: &'static [SettingDescriptor]) {
        self.schema = schema;
        self.selected = 0;
        self.pending.clear();
        self.errors.clear();
    }

    /// Opens the settings sheet for a debug scene without needing a `Tx`.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_open(&mut self) {
        self.open = true;
        self.tab = SettingsTab::General;
        self.selected = 0;
        self.errors.clear();
    }

    /// Closes the settings sheet in a debug scene without needing a `Tx`.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_close(&mut self) {
        self.close();
    }

    /// Opens the settings sheet on its Providers tab for a debug scene, as though `inventory` had been read.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_providers(
        &mut self,
        inventory: shaman_protocol::ProviderInventory,
        selected: Option<&str>,
    ) {
        self.pose_open();
        self.tab = SettingsTab::Providers;
        self.providers.pose(inventory, selected);
    }

    /// Closes the settings sheet without touching focus (used when a notification press dismisses all overlays).
    pub(crate) fn close(&mut self) {
        self.open = false;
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
        self.pending.clear();
        self.errors.clear();
        self.providers.clear_transient();
    }

    /// Drops any optimistic pending edit whose target choice now matches the authoritative `settings` snapshot.
    pub(crate) fn reconcile_settings(&mut self, settings: &EffectiveSettings) {
        let schema = self.schema;
        self.pending.retain(|key, pending| {
            let Some(descriptor) = schema.iter().find(|d| d.key == *key) else {
                return false;
            };
            effective_choice_index(descriptor, settings) != Some(pending.choice_index)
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

    /// The choice index currently displayed for `descriptor` (optimistic pending value, else authoritative snapshot).
    fn displayed_choice_index(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> Option<usize> {
        if let Some(pending) = self.pending.get(descriptor.key) {
            return Some(pending.choice_index);
        }
        effective_choice_index(descriptor, settings)
    }

    /// Whether `descriptor`'s currently displayed value differs from its built-in default.
    fn row_differs_from_default(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> bool {
        if let Some(pending) = self.pending.get(descriptor.key)
            && let Some(choices) = fixed_choices(descriptor)
            && let Some(choice) = choices.get(pending.choice_index)
        {
            return choice.mutation() != descriptor.built_in_default();
        }
        !descriptor.holds_default(settings)
    }
}

fn effective_choice_index(
    descriptor: &SettingDescriptor,
    settings: &EffectiveSettings,
) -> Option<usize> {
    let choices = fixed_choices(descriptor)?;
    let current = descriptor.effective(settings)?;
    choices
        .iter()
        .position(|choice| choice.value == current.value)
}

fn default_choice_index(descriptor: &SettingDescriptor) -> usize {
    let Some(choices) = fixed_choices(descriptor) else {
        return 0;
    };
    descriptor
        .default_choice()
        .and_then(|default| {
            choices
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

/// Accessible description for a row: the Setting's own description, plus `"changed from default"` where the dot is
/// drawn.
fn accessible_description(descriptor: &SettingDescriptor, modified: bool) -> String {
    if modified {
        format!("{}, changed from default", descriptor.description)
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
        self.settings.tab = SettingsTab::General;
        self.settings.selected = 0;
        self.settings.errors.clear();
        self.settings.providers.shut();
        self.synced_surface = None;
        let focus_target = listed_rows(self.settings.schema)
            .first()
            .map(|descriptor| row_key(descriptor.key))
            .unwrap_or_else(|| SETTINGS_CLOSE_KEY.to_owned());
        tx.focus_when_shown(focus_target, false);
    }

    /// Shuts the settings view and returns keyboard focus to the main view's foot.
    pub(crate) fn close_settings(&mut self, tx: &mut Tx) {
        if !self.settings.open {
            return;
        }
        self.settings.open = false;
        self.settings.errors.clear();
        self.settings.providers.shut();
        self.focus_main_foot(tx);
    }

    /// Shows `tab`, reading the Providers afresh as their tab shows, and moves the keys to its list.
    pub(crate) fn show_settings_tab(&mut self, tab: SettingsTab, tx: &mut Tx) {
        if !self.settings.open {
            return;
        }
        let was = self.settings.tab;
        self.settings.tab = tab;
        self.settings.providers.leave_subview();
        match tab {
            SettingsTab::General => {
                let target = listed_rows(self.settings.schema)
                    .get(self.settings.selected)
                    .map(|descriptor| row_key(descriptor.key))
                    .unwrap_or_else(|| SETTINGS_CLOSE_KEY.to_owned());
                if was != tab {
                    tx.focus_when_shown(target, false);
                }
            }
            SettingsTab::Providers => {
                if was != tab {
                    self.read_providers();
                    self.focus_providers_list(tx);
                }
            }
        }
    }

    /// Answers the settings view's semantic commands of its own: the tab before or after the one on show, wrapping,
    /// and the Providers tab's. Answers whether `command` did anything.
    pub(crate) fn run_settings_command(&mut self, command: SemanticCommandId, tx: &mut Tx) -> bool {
        let step = match command {
            SemanticCommandId::SettingsTabPrevious => SettingsTab::ALL.len() - 1,
            SemanticCommandId::SettingsTabNext => 1,
            _ => return self.run_providers_command(command, tx),
        };
        let next = SettingsTab::ALL[(self.settings.tab.index() + step) % SettingsTab::ALL.len()];
        self.show_settings_tab(next, tx);
        tx.focus_when_shown(tab_key(next), true);
        true
    }

    /// Moves the settings list selection to `row_index`, focuses that row, and keeps it in view.
    fn focus_setting_row(&mut self, row_index: usize, show_ring: bool, tx: &mut Tx) {
        let rows = listed_rows(self.settings.schema);
        if rows.is_empty() {
            return;
        }
        let clamped = row_index.min(rows.len() - 1);
        self.settings.selected = clamped;
        let key = row_key(rows[clamped].key);
        tx.focus(key.clone(), show_ring);
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, key);
    }

    /// Steps the highlighted row by `step` (`↑`/`↓`, or `⌃P`/`⌃N` on macOS), clamping at either end.
    fn move_setting_row(&mut self, step: ListStep, tx: &mut Tx) {
        let rows = listed_rows(self.settings.schema);
        if rows.is_empty() {
            return;
        }
        let current = self.settings.selected.min(rows.len() - 1);
        let next = match step {
            ListStep::Previous => current.saturating_sub(1),
            ListStep::Next => (current + 1).min(rows.len() - 1),
        };
        self.focus_setting_row(next, true, tx);
    }

    /// Picks `choice_index` for the Setting at `row_index`, updating optimistically and asking the Server to pin it.
    fn apply_setting_choice(&mut self, row_index: usize, choice_index: usize) {
        let rows = listed_rows(self.settings.schema);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        self.apply_descriptor_choice(descriptor, choice_index);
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
        let request_id = self.settings.take_request_id();
        self.settings.errors.remove(descriptor.key);
        self.settings.pending.insert(
            descriptor.key,
            PendingEdit {
                request_id,
                choice_index,
            },
        );
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(choice.mutation()),
        })]);
    }

    /// Steps the value of the Setting at `row_index` by `delta` (`←` / `→` or screen-reader Decrement / Increment),
    /// stopping at either end without wrapping.
    pub(crate) fn step_setting_value(&mut self, row_index: usize, delta: i32) {
        if delta == 0 {
            return;
        }
        let rows = listed_rows(self.settings.schema);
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

    /// Advances the Setting at `row_index` to its next value round (wrapping past the last), as `Space` and clicking a
    /// switch do.
    fn cycle_setting_value(&mut self, row_index: usize) {
        let rows = listed_rows(self.settings.schema);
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

    /// Removes the pin on the Setting at `row_index` (`⌘D` / `Ctrl+D` or `"Reset"`), sending `descriptor.reset` to the
    /// Server so its built-in default resumes.
    fn reset_setting(&mut self, row_index: usize) {
        let rows = listed_rows(self.settings.schema);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        self.reset_descriptor(descriptor);
    }

    /// Removes the pin on `descriptor`, sending its reset to the Server so its built-in default resumes.
    pub(crate) fn reset_descriptor(&mut self, descriptor: &'static SettingDescriptor) {
        let default_index = default_choice_index(descriptor);
        let request_id = self.settings.take_request_id();
        self.settings.errors.remove(descriptor.key);
        self.settings.pending.insert(
            descriptor.key,
            PendingEdit {
                request_id,
                choice_index: default_index,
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

/// Sheet-level key preview: `Esc` and `⌘,` / `Ctrl+,` shut the sheet, `Return` does nothing, and `Tab` / `Shift+Tab`
/// pass through to Rune's modal focus trap (keeping the list and close button as the only two Tab stops).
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
    if ev.key == RuneKey::Enter && bare(ev.mods) {
        // Return does nothing in the settings view (spec E12).
        return true;
    }
    false
}

/// List-level key handler, active only while a Setting row inside the list holds focus (not while the close button
/// holds focus).
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.move_setting_row(step, tx);
        return true;
    }
    if matches_chord(window.platform, ev, Chord::primary('d')) {
        if !tx.key_repeat() {
            window.reset_setting(window.settings.selected);
        }
        return true;
    }
    if !bare(ev.mods) {
        return false;
    }
    match &ev.key {
        RuneKey::Left => {
            window.step_setting_value(window.settings.selected, -1);
            true
        }
        RuneKey::Right => {
            window.step_setting_value(window.settings.selected, 1);
            true
        }
        RuneKey::Text(text) if text == " " => {
            if !tx.key_repeat() {
                window.cycle_setting_value(window.settings.selected);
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
            let count = listed_rows(window.settings.schema).len();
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
    let widest = match window.settings.tab {
        SettingsTab::General => SHEET_MAX_WIDTH,
        SettingsTab::Providers => providers::SHEET_WIDTH,
    };
    #[cfg(any(debug_assertions, test))]
    let sheet_width = if window.settings.narrow_preview {
        (STACK_THRESHOLD - 40.0).min(available_width)
    } else {
        available_width.min(widest)
    };
    #[cfg(not(any(debug_assertions, test)))]
    let sheet_width = available_width.min(widest);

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

    let in_subview = window.settings.tab == SettingsTab::Providers
        && window.settings.providers.subview != providers::ProvidersSubview::Detail;
    let header = if in_subview {
        providers::breadcrumb(window, kit, close_button)
    } else {
        header(window, kit, close_button)
    };

    let panel = col()
        .key(SETTINGS_SHEET_KEY)
        .role("dialog")
        .label("Settings")
        .w_full()
        .max_w(sheet_width)
        .min_h(0.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header);
    #[cfg(any(debug_assertions, test))]
    let proto_updates_selected = crate::update_prototype::settings_updates_tab_selected(window);
    #[cfg(not(any(debug_assertions, test)))]
    let proto_updates_selected = false;

    let panel = if proto_updates_selected {
        #[cfg(any(debug_assertions, test))]
        {
            let stacked = sheet_width < STACK_THRESHOLD;
            panel
                .max_h(available_height.min(SHEET_MAX_HEIGHT))
                .shrink()
                .child(
                    col()
                        .key(SETTINGS_LIST_KEY)
                        .w_full()
                        .shrink()
                        .min_h(0.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .children(crate::update_prototype::settings_updates_tab_body(
                            window, stacked, kit,
                        )),
                )
        }
        #[cfg(not(any(debug_assertions, test)))]
        panel
    } else {
        match window.settings.tab {
            SettingsTab::General => {
                let stacked = sheet_width < STACK_THRESHOLD;
                panel
                    .max_h(available_height.min(SHEET_MAX_HEIGHT))
                    .shrink()
                    .child(
                        col()
                            .key(SETTINGS_LIST_KEY)
                            .w_full()
                            .shrink()
                            .min_h(0.0)
                            .scroll(ScrollSpec {
                                stick_bottom: false,
                            })
                            .child(general_rows(window, stacked, kit)),
                    )
                    .child(
                        row()
                            .key(SETTINGS_FOOT_KEY)
                            .w_full()
                            .px(20.0)
                            .py(12.0)
                            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
                            .child(
                                text(FOOT_NOTE)
                                    .key(SETTINGS_FOOT_NOTE_KEY)
                                    .font(kit.ty.small)
                                    .color(c.text_muted)
                                    .wrap(),
                            ),
                    )
            }
            SettingsTab::Providers => {
                // A fixed height, so the body between the fixed header and footer bounds its own scroll viewports.
                let sheet_height = available_height.min(providers::SHEET_HEIGHT);
                let geometry = providers::Geometry {
                    body_height: (sheet_height - HEADER_HEIGHT - FOOTER_HEIGHT - 2.0).max(0.0),
                    narrow: sheet_width < providers::TWO_COLUMN_FLOOR,
                };
                let panel = panel
                    .h(sheet_height)
                    .child(providers::body(window, kit, geometry));
                if in_subview {
                    panel
                } else {
                    panel.child(providers::footer(window, kit, FOOT_NOTE))
                }
            }
        }
    };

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

/// The sheet's header: its title, the tab switcher centred, and "Close".
fn header(window: &Window, kit: &Kit, close_button: El) -> El {
    let c = &kit.c;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);
    row()
        .key(SETTINGS_HEADER_KEY)
        .w_full()
        .h(HEADER_HEIGHT)
        .px(20.0)
        .center_y()
        .gap(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            row().grow(1.0).shrink().min_w(0.0).child(
                text("Settings")
                    .key(SETTINGS_TITLE_KEY)
                    .font(title_font)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0),
            ),
        )
        .child(tab_switcher(window, kit))
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .justify_end()
                .child(close_button),
        )
}

/// The header's segmented switcher between the tabs: one Tab stop, `←`/`→` stepping between them.
fn tab_switcher(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let m = kit
        .metrics
        .segmented
        .unwrap_or_else(|| SegmentedMetrics::kit(kit));
    let inner_h = m.height - 2.0 * m.inset;
    let inner_r = (m.radius - m.inset).max(0.0);
    let font = TextStyle {
        line_height: 13.0,
        ..kit.ty.ui_medium
    };
    let active = window.settings.tab;
    #[cfg(any(debug_assertions, test))]
    let has_proto_updates_tab = crate::update_prototype::uses_dedicated_settings_tab(window);
    #[cfg(not(any(debug_assertions, test)))]
    let has_proto_updates_tab = false;
    #[cfg(any(debug_assertions, test))]
    let proto_updates_on = crate::update_prototype::settings_updates_tab_selected(window);
    #[cfg(not(any(debug_assertions, test)))]
    let proto_updates_on = false;

    let tab_count = if has_proto_updates_tab {
        SettingsTab::ALL.len() + 1
    } else {
        SettingsTab::ALL.len()
    };
    let active_idx = if proto_updates_on {
        SettingsTab::ALL.len()
    } else {
        active.index()
    };
    let mut track = row()
        .key(SETTINGS_TABS_KEY)
        .role("tablist")
        .label("Settings")
        .focus_group()
        .on_key(tabs_key)
        .equal_columns(tab_count)
        .w(if has_proto_updates_tab {
            300.0
        } else {
            TABS_WIDTH
        })
        .h(m.height)
        .center_y()
        .radius(m.radius)
        .fill(c.bg_base)
        .padding(m.inset)
        .gap(m.gap)
        .border(1.0, c.border_base)
        .child(
            el().key("settings-tab-indicator")
                .grid_cell(active_idx)
                .h(inner_h)
                .radius(inner_r)
                .fill(c.layer_02)
                .border(0.5, c.border_strong)
                .token_motion(kit.motion.control),
        );
    for tab in SettingsTab::ALL {
        let on = !proto_updates_on && tab == active;
        let segment = row()
            .key(tab_key(tab))
            .role("tab")
            .label(tab.label())
            .position_in_set(tab.index() + 1, tab_count)
            .focusable(true)
            .focus_selected(on)
            .grid_cell(tab.index())
            .grow(1.0)
            .h(inner_h)
            .px(10.0)
            .center()
            .radius(inner_r)
            .cursor(Cursor::Pointer)
            .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                #[cfg(any(debug_assertions, test))]
                window.proto_update_clear_settings_updates_tab();
                window.show_settings_tab(tab, tx);
            })
            .child(
                text(tab.label())
                    .font(font)
                    .color(if on { c.text_base } else { c.text_muted }),
            );
        track = track.child(if on {
            segment
        } else {
            kit.interactive(segment)
        });
    }
    #[cfg(any(debug_assertions, test))]
    if has_proto_updates_tab {
        let idx = SettingsTab::ALL.len();
        let segment = row()
            .key("settings-tab-proto-updates")
            .role("tab")
            .label("Updates")
            .position_in_set(idx + 1, tab_count)
            .focusable(true)
            .focus_selected(proto_updates_on)
            .grid_cell(idx)
            .grow(1.0)
            .h(inner_h)
            .px(10.0)
            .center()
            .radius(inner_r)
            .cursor(Cursor::Pointer)
            .on_press(Window::proto_update_select_settings_updates_tab)
            .child(text("Updates").font(font).color(if proto_updates_on {
                c.text_base
            } else {
                c.text_muted
            }));
        track = track.child(if proto_updates_on {
            segment
        } else {
            kit.interactive(segment)
        });
    }
    track
}

/// The switcher's keys: `←` and `→` show the tab before or after, wrapping, as the TUI's settings panel does.
fn tabs_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !bare(ev.mods) {
        return false;
    }
    let command = match ev.key {
        RuneKey::Left => SemanticCommandId::SettingsTabPrevious,
        RuneKey::Right => SemanticCommandId::SettingsTabNext,
        _ => return false,
    };
    window.run_settings_command(command, tx)
}

/// The General tab's rows under their group headings.
fn general_rows(window: &Window, stacked: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let groups = grouped_rows(window.settings.schema);
    let total_rows: usize = groups.iter().map(|(_, entries)| entries.len()).sum();
    let selected = if total_rows == 0 {
        0
    } else {
        window.settings.selected.min(total_rows - 1)
    };

    let mut rows_col = col()
        .key(SETTINGS_ROWS_KEY)
        .role("listbox")
        .label("Settings")
        .focus_group()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(2.0)
        .on_key(list_key);

    #[cfg(any(debug_assertions, test))]
    if let Some(top) = crate::update_prototype::settings_general_top(window, stacked, kit) {
        rows_col = rows_col.child(top);
    }

    for (group_idx, (group, entries)) in groups.into_iter().enumerate() {
        let heading = text(group_heading(group))
            .key(group_key(group))
            .role("heading")
            .level(2)
            .font(kit.ty.small)
            .color(c.text_muted)
            .px(8.0)
            .pt(if group_idx == 0 { 4.0 } else { 14.0 })
            .pb(4.0);
        rows_col = rows_col.child(heading);
        for (row_idx, descriptor) in entries {
            rows_col = rows_col.child(setting_row(
                window,
                descriptor,
                row_idx,
                total_rows,
                row_idx == selected,
                stacked,
                kit,
            ));
        }
    }
    #[cfg(any(debug_assertions, test))]
    if let Some(bottom) = crate::update_prototype::settings_general_bottom(window, stacked, kit) {
        rows_col = rows_col.child(bottom);
    }
    rows_col
}

/// Draws one Setting row: a single accessible item whose inner controls are inert (not Tab stops) and hidden from the
/// accessibility tree, wrapped in pointer targets so mouse interaction works directly.
fn setting_row(
    window: &Window,
    descriptor: &'static SettingDescriptor,
    row_idx: usize,
    total_rows: usize,
    is_selected: bool,
    stacked: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let choices = fixed_choices(descriptor).expect("listed settings have fixed choices");
    let kind = control_kind(choices);
    let current_index = window
        .settings
        .displayed_choice_index(descriptor, window.model.settings());
    let modified = window
        .settings
        .row_differs_from_default(descriptor, window.model.settings());
    let error = window.settings.errors.get(descriptor.key).copied();
    let value_words = accessible_value(kind, choices, current_index);
    let description_words = accessible_description(descriptor, modified);

    let mut label_line = row().center_y().gap(6.0);
    if modified {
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
    if modified {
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
                window.settings.selected = row_idx;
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
