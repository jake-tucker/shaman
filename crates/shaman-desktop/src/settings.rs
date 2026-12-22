//! The desktop app's settings view: a unified `920×680 pt` modal sheet over a scrim across all nine Setting groups
//! (`General`, `Providers`, `Integrations`, `Appearance`, `Transcript`, `Source control`, `Orchestration`, `Remote access`,
//! `Experimental`), navigated by a `196 pt` left vertical category rail that collapses monotonically at `760 pt` into a
//! fixed `44 pt` horizontally scrollable single-row pill strip and stacks Setting rows and either master-detail below
//! `560 pt`.
//!
//! `General` is headed by the "Software update" card (`update::card`), split visually so the summary and action button
//! stand above the list while `updates.mode` renders through the shared Setting row component as row `0` of `General`
//! (and is excluded from `General`'s generic rows so it never duplicates).
//!
//! `Providers` and `Integrations` are master-details of their own ([`providers`], [`integrations`], over [`split`]).
//! Every other group picks rows purely by [`lists_setting`] over a `&'static [SettingDescriptor]` table
//! (defaulting to [`SCHEMA`]), chooses each row's control purely by [`control_kind`], drives pinned indicators,
//! `Reset`, and rail pinned counts from `ClientModel`'s retained pinned Config Document map, and applies or resets
//! changes through the same Server administration call the TUI's settings panel makes. The Remote access rows are
//! followed by serving status, identity, paired peers and remotes, and network sharing.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use rune::{
    Cursor, El, Icon, InputMode, Key as RuneKey, KeyEvent, LiveRegion, Orientation, ScrollSpec,
    TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, SegmentedMetrics,
    Switch,
};
use shaman_client_model::{
    chord::{Chord, Key as ModelKey, Modifiers},
    client::ClientModel,
    commands::SemanticCommandId,
    directory_browser::DirectoryBrowserProvenance,
    model_picker::{ModelPicker, SelectionPart},
    settings::{
        PANEL_GROUPS, diagnostics_for_keys, format_diagnostic, group_badge_summary,
        group_descriptors, panel_group_index, validate_text_list_entry, whole_file_errors,
    },
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    AgentSelection, ClientKind, EffectiveSettings, Origin, SettingMutation, SettingsDiagnostic,
    SettingsDiagnosticSeverity, WorkspacePaths,
    settings::{
        NumericSettingChoice, SCHEMA, SettingChoice, SettingChoiceSurface, SettingDescriptor,
        SettingGroup, SettingValues, TextListSettingChoice, TextSettingChoice,
    },
};

use crate::chords::{
    ListStep, bare_chord, command_label, format_chord, list_step, matches as matches_chord,
    pressed, tooltip_with_chord,
};
use crate::composer::bare;
use crate::icons;
use crate::pickers::sync_edit;
use crate::run::Ask;
use crate::whole_window::ServerStanding;
use crate::window::Window;

mod confirmation;
pub(crate) mod fleet_sharing;
pub(crate) mod identity;
pub(crate) mod integrations;
mod notification_permission;
pub(crate) mod peers;
pub(crate) mod providers;
pub(crate) mod relays;
pub(crate) mod serving;
mod sharing;
pub(crate) mod split;
pub(crate) mod switch;
#[cfg(test)]
mod tests;
pub(crate) mod text_setting;

/// Unified maximum width of the settings modal sheet across all nine groups, in points.
pub(crate) const SHEET_MAX_WIDTH: f32 = 920.0;

/// Unified maximum height of the settings modal sheet across all nine groups, in points.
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
pub(crate) const WSL_KEY: &str = "settings-wsl";
pub(crate) const SETTINGS_LIST_KEY: &str = "settings-list";
pub(crate) const SETTINGS_ROWS_KEY: &str = "settings-rows";
pub(crate) const SETTINGS_FOOT_KEY: &str = "settings-foot";
pub(crate) const SETTINGS_BACK_KEY: &str = "settings-back";
pub(crate) const SETTINGS_WITHIN_KEY: &str = "settings-within";
pub(crate) const SETTINGS_FILE_ERRORS_KEY: &str = "settings-file-errors";
pub(crate) const SETTINGS_FILE_ERRORS_SCROLL_KEY: &str = "settings-file-errors-scroll";

/// Positive `tab_index` shared by primary non-Providers controls (`Close`, category rail, alert banner scroll pane,
/// Software update card action, and Setting rows) so selected Open-row inner controls (`ROW_INNER_TAB_INDEX`) and
/// expanded disclosure `Copy` buttons (default `tab_index(0)`) always follow the settings `listbox` stop rather than
/// preceding a lower selected row.
pub(crate) const MAIN_TAB_INDEX: i32 = 1;

/// Positive `tab_index` for inner interactive controls of the currently selected Open Setting row (numeric `TextEdit`,
/// entry `×` buttons, `TextList` add input, `Add`, `Browse…`) so they immediately follow the selected row
/// (`MAIN_TAB_INDEX`) and precede any expanded disclosure `Copy` buttons (default `tab_index(0)`). Unselected Open
/// rows keep their inner controls out of the Tab cycle (`tab_index(-1)` / `focusable(false)` / `inert()`).
const ROW_INNER_TAB_INDEX: i32 = MAIN_TAB_INDEX + 1;

/// Fixed width of inline monospace numeric inputs, wide enough for the largest schema-accepted integer in cents.
const NUMERIC_INPUT_WIDTH: f32 = 104.0;

const ROW_KEY_PREFIX: &str = "settings-row-";
const ROW_COPY_KEY_PREFIX: &str = "settings-copy-key-";
const ROW_NUMERIC_INPUT_PREFIX: &str = "settings-numeric-input-";
const ROW_LIST_INPUT_KEY_PREFIX: &str = "settings-list-input-";
const ROW_LIST_REMOVE_KEY_PREFIX: &str = "settings-list-remove-";
const ROW_LIST_ADD_KEY_PREFIX: &str = "settings-list-add-";
const ROW_LIST_BROWSE_KEY_PREFIX: &str = "settings-list-browse-";
const ROW_AGENT_CHANGE_KEY_PREFIX: &str = "settings-agent-change-";

/// Row-local chord toggling the focused Setting row's inline metadata disclosure. Like `SettingsReset` (`⌘D`/`Ctrl+D`)
/// and `SettingsTabNext`/`SettingsTabPrevious` (`Ctrl+Tab`), it stays `window: None` in the command catalog so bare
/// `i` never intercepts typing outside a focused Setting row, and is matched/formatted through `chords.rs`.
pub(crate) const DETAILS_TOGGLE_CHORD: Chord = Chord::plain('i');

/// Fixed heights of the sheet's header and the Providers footer, in points.
pub(crate) const HEADER_HEIGHT: f32 = 52.0;
pub(crate) const FOOTER_HEIGHT: f32 = 48.0;

/// Reserved height bounds for the whole-file error banner above the Providers split pane.
const PROVIDERS_FILE_ERROR_BANNER_BASE: f32 = 52.0;
const PROVIDERS_FILE_ERROR_LINE_HEIGHT: f32 = 20.0;
const PROVIDERS_FILE_ERROR_BANNER_MIN: f32 = 44.0;
const PROVIDERS_FILE_ERROR_BANNER_MAX: f32 = 140.0;
/// Minimum body height preserved for Providers beneath the whole-file error banner so the list viewport stays usable
/// above its 80 pt actions footer even in a short window.
const PROVIDERS_BODY_MIN_HEIGHT: f32 = 136.0;

/// The Sidebar foot's gear icon, drawn with 1pt strokes matching Rune's built-in shell icons.
pub(crate) static GEAR_ICON: Icon = Icon {
    name: "shaman-settings-gear",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.25" stroke="currentColor" stroke-width="1" fill="none"/><circle cx="8" cy="8" r="4.75" stroke="currentColor" stroke-width="1" fill="none"/><path d="M8 1.75v1.5M8 12.75v1.5M1.75 8h1.5M12.75 8h1.5M3.58 3.58l1.06 1.06M11.36 11.36l1.06 1.06M12.42 3.58l-1.06 1.06M4.64 11.36l-1.06 1.06" stroke="currentColor" stroke-width="1" stroke-linecap="round"/>"#,
};

/// Info circle icon (16pt view) for the per-row metadata disclosure toggle.
pub(crate) static INFO_ICON: Icon = Icon {
    name: "shaman-settings-info",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.75" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M8 7.25v3.5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><circle cx="8" cy="5.1" r="0.7" fill="currentColor"/>"#,
};

/// Copy icon (16pt view) for copying a Setting's Config Document key.
static COPY_ICON: Icon = Icon {
    name: "shaman-settings-copy",
    view: 16.0,
    body: r#"<rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.5" stroke="currentColor" stroke-width="1.15" fill="none"/><path d="M10.5 5.5V4a1.5 1.5 0 0 0-1.5-1.5H4A1.5 1.5 0 0 0 2.5 4v5A1.5 1.5 0 0 0 4 10.5h1.5" stroke="currentColor" stroke-width="1.15" fill="none"/>"#,
};

/// Element key for a group's rail item or narrow pill.
pub(crate) fn nav_key(group: SettingGroup) -> String {
    format!("settings-nav-{}", group.name())
}

/// Element key for a group's diagnostic indicator dot in the rail or narrow pill strip.
pub(crate) fn nav_dot_key(group: SettingGroup) -> String {
    format!("settings-nav-dot-{}", group.name())
}

/// Element key for a group's pinned count badge in the rail or narrow pill strip.
pub(crate) fn nav_count_key(group: SettingGroup) -> String {
    format!("settings-nav-count-{}", group.name())
}

/// Element key for one formatted whole-file Config Document error line inside [`SETTINGS_FILE_ERRORS_KEY`].
pub(crate) fn file_error_key(index: usize) -> String {
    format!("settings-file-error-{index}")
}

/// Element key for a group heading in the settings content area.
pub(crate) fn group_key(group: SettingGroup) -> String {
    format!("settings-group-{}", group.name())
}

/// Element key for a Setting's row (its single accessible item).
pub(crate) fn row_key(setting_key: &str) -> String {
    format!("{ROW_KEY_PREFIX}{setting_key}")
}

/// Element key for the pinned indicator dot before a row's label.
pub(crate) fn row_dot_key(setting_key: &str) -> String {
    format!("settings-dot-{setting_key}")
}

/// Element key for a row's label text.
pub(crate) fn row_label_key(setting_key: &str) -> String {
    format!("settings-label-{setting_key}")
}

/// Element key for a row's `i` metadata disclosure toggle button.
pub(crate) fn row_info_key(setting_key: &str) -> String {
    format!("settings-info-{setting_key}")
}

/// Element key for a row's expanded inline metadata disclosure block.
pub(crate) fn row_disclosure_key(setting_key: &str) -> String {
    format!("settings-disclosure-{setting_key}")
}

/// Element key for the `Copy` button inside a row's expanded metadata disclosure.
pub(crate) fn row_copy_key(setting_key: &str) -> String {
    format!("{ROW_COPY_KEY_PREFIX}{setting_key}")
}

/// Element key for an inline per-key diagnostic strip inside a Setting row.
pub(crate) fn row_diagnostic_key(setting_key: &str, index: usize) -> String {
    format!("settings-diag-{setting_key}-{index}")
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

/// Element key for a row's save-failure or validation error line.
pub(crate) fn row_error_key(setting_key: &str) -> String {
    format!("settings-error-{setting_key}")
}

/// Element key for one entry row inside a `TextList` Setting row.
pub(crate) fn row_list_entry_key(setting_key: &str, index: usize) -> String {
    format!("settings-list-entry-{setting_key}-{index}")
}

/// Element key for the remove (`×`) button on one entry inside a `TextList` Setting row.
pub(crate) fn row_list_remove_key(setting_key: &str, index: usize) -> String {
    format!("{ROW_LIST_REMOVE_KEY_PREFIX}{setting_key}-{index}")
}

/// Element key for the inline add `TextEdit` inside a `TextList` Setting row.
pub(crate) fn row_list_input_key(setting_key: &str) -> String {
    format!("{ROW_LIST_INPUT_KEY_PREFIX}{setting_key}")
}

/// Element key for the `Add` button inside a `TextList` Setting row.
pub(crate) fn row_list_add_key(setting_key: &str) -> String {
    format!("{ROW_LIST_ADD_KEY_PREFIX}{setting_key}")
}

/// Element key for the `Browse…` button inside a directory-naming `TextList` Setting row.
pub(crate) fn row_list_browse_key(setting_key: &str) -> String {
    format!("{ROW_LIST_BROWSE_KEY_PREFIX}{setting_key}")
}

/// Element key for a pure or hybrid numeric Setting's inline monospace `TextEdit`.
pub(crate) fn row_numeric_input_key(setting_key: &str) -> String {
    format!("{ROW_NUMERIC_INPUT_PREFIX}{setting_key}")
}

/// Element key for a numeric Setting's live formatted preview caption.
pub(crate) fn row_numeric_preview_key(setting_key: &str) -> String {
    format!("settings-numeric-preview-{setting_key}")
}

/// Element key for an Open Setting's read-only custom Config Document value badge (`chosen_at: None`).
pub(crate) fn row_custom_badge_key(setting_key: &str) -> String {
    format!("settings-custom-badge-{setting_key}")
}

/// Element key for the compact pinned-model strip on an `AgentSelection` Setting row.
pub(crate) fn row_agent_strip_key(setting_key: &str) -> String {
    format!("settings-agent-strip-{setting_key}")
}

/// Element key for the `Change…` button beside the pinned-model strip on an `AgentSelection` Setting row.
pub(crate) fn row_agent_change_key(setting_key: &str) -> String {
    format!("{ROW_AGENT_CHANGE_KEY_PREFIX}{setting_key}")
}

/// The kind of control a listed Fixed Setting takes, derived solely from its choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlKind {
    /// A boolean toggle: exactly two choices spelled `"true"` and `"false"` (in either order).
    Switch { off_index: usize, on_index: usize },
    /// A segmented control presenting each choice in schema order.
    Segments,
}

/// Schema-derived control family for a listed Setting row in the desktop app.
#[derive(Clone, Copy)]
pub(crate) enum RowControl {
    /// Fixed boolean toggle (`"true"` / `"false"`).
    Switch { off_index: usize, on_index: usize },
    /// Fixed segmented control presenting each choice in schema order.
    Segments { choices: &'static [SettingChoice] },
    /// Pure Open numeric Setting (`named` empty, `chosen_at: Some(Numeric)`).
    PureNumeric { numeric: NumericSettingChoice },
    /// Hybrid Open Setting combining named choices with an inline numeric mode.
    HybridNumeric {
        named: &'static [SettingChoice],
        numeric: NumericSettingChoice,
    },
    /// Open Setting with an inline list editor (`chosen_at: Some(TextList)`).
    TextList { choice: TextListSettingChoice },
    /// Open Setting with an inline multi-line editor (`chosen_at: Some(Text)`).
    Text { choice: TextSettingChoice },
    /// Open Setting combining named choices with a Setting-mode `ModelPicker` (`chosen_at: Some(AgentSelection)`).
    AgentSelection {
        named: &'static [SettingChoice],
        choice: AgentSelectionChoice,
    },
    /// Open Setting with named choices and no separate choice surface (`chosen_at: None`).
    OpenNamed {
        named: &'static [SettingChoice],
        spell: fn(&EffectiveSettings) -> String,
    },
}

/// Active segment of a hybrid named + numeric Setting (`[named…, Custom]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HybridSegment {
    /// One of the schema's named choices at its slice index.
    Named(usize),
    /// The trailing numeric segment.
    Numeric,
}

impl HybridSegment {
    fn index(self, named_len: usize) -> usize {
        match self {
            Self::Named(idx) => idx,
            Self::Numeric => named_len,
        }
    }

    fn from_index(index: usize, named_len: usize) -> Self {
        if index < named_len {
            Self::Named(index)
        } else {
            Self::Numeric
        }
    }
}

/// Derives the desktop control family for `descriptor` strictly from its `scope`, `values`, and `chosen_at()`.
pub(crate) fn row_control(descriptor: &SettingDescriptor) -> Option<RowControl> {
    if !descriptor.scope.offered_to(ClientKind::Desktop) {
        return None;
    }
    match descriptor.values {
        SettingValues::Fixed(choices) if !choices.is_empty() => Some(match control_kind(choices) {
            ControlKind::Switch {
                off_index,
                on_index,
            } => RowControl::Switch {
                off_index,
                on_index,
            },
            ControlKind::Segments => RowControl::Segments { choices },
        }),
        SettingValues::Open {
            named,
            chosen_at: Some(SettingChoiceSurface::Numeric(numeric)),
            ..
        } => {
            if named.is_empty() {
                Some(RowControl::PureNumeric { numeric })
            } else {
                Some(RowControl::HybridNumeric { named, numeric })
            }
        }
        SettingValues::Open {
            chosen_at: Some(SettingChoiceSurface::TextList(choice)),
            ..
        } => Some(RowControl::TextList { choice }),
        SettingValues::Open {
            chosen_at: Some(SettingChoiceSurface::Text(choice)),
            ..
        } => Some(RowControl::Text { choice }),
        SettingValues::Open {
            named,
            chosen_at: Some(SettingChoiceSurface::AgentSelection { current, pin }),
            ..
        } => Some(RowControl::AgentSelection {
            named,
            choice: AgentSelectionChoice { current, pin },
        }),
        SettingValues::Open {
            named,
            spell,
            chosen_at: None,
            ..
        } if !named.is_empty() => Some(RowControl::OpenNamed { named, spell }),
        _ => None,
    }
}

/// Whether `descriptor` is listed in the desktop app's settings view.
pub(crate) fn lists_setting(descriptor: &SettingDescriptor) -> bool {
    row_control(descriptor).is_some()
}

/// The fixed choices of `descriptor`, where it is a Fixed Setting.
fn fixed_choices(descriptor: &SettingDescriptor) -> Option<&'static [SettingChoice]> {
    match descriptor.values {
        SettingValues::Fixed(choices) if !choices.is_empty() => Some(choices),
        _ => None,
    }
}

/// The `TextList` choice descriptor of `descriptor`, where it is a `TextList` Open Setting.
pub(crate) fn text_list_choice(descriptor: &SettingDescriptor) -> Option<TextListSettingChoice> {
    match descriptor.chosen_at() {
        Some(SettingChoiceSurface::TextList(choice)) => Some(choice),
        _ => None,
    }
}

/// The `AgentSelection` callbacks of an `AgentSelection` Open Setting.
#[derive(Clone, Copy)]
pub(crate) struct AgentSelectionChoice {
    pub(crate) current: fn(&EffectiveSettings) -> Option<AgentSelection>,
    pub(crate) pin: fn(AgentSelection) -> SettingMutation,
}

/// The `AgentSelection` choice callbacks of `descriptor`, where it is an `AgentSelection` Open Setting.
pub(crate) fn agent_selection_choice(
    descriptor: &SettingDescriptor,
) -> Option<AgentSelectionChoice> {
    match descriptor.chosen_at() {
        Some(SettingChoiceSurface::AgentSelection { current, pin }) => {
            Some(AgentSelectionChoice { current, pin })
        }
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

/// Converts a Config Document spelling (such as `"this_machine"` or `"detailed"`) into plain sentence-cased words
/// (`"This machine"`, `"Detailed"`).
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

/// Capitalizes the first character of `text` without altering punctuation or dashes.
fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(text.len());
    for upper in first.to_uppercase() {
        out.push(upper);
    }
    out.push_str(chars.as_str());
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

/// Whether `group` is drawn as a master-detail of its own ([`split`]) rather than as rows of Settings.
fn is_master_detail(group: SettingGroup) -> bool {
    matches!(group, SettingGroup::Providers | SettingGroup::Integrations)
}

/// Every listed row of `schema` belonging to `group` in top-to-bottom display order.
///
/// On `General`, `updates.mode` stands as row `0` (rendered visually inside the bottom half of the Software update
/// card) and is excluded from the generic rows beneath it so it never duplicates. `Providers` and
/// `Integrations` are rendered by [`providers`] and [`integrations`] rather than as flat lists of rows.
pub(crate) fn group_rows(
    schema: &'static [SettingDescriptor],
    group: SettingGroup,
) -> Vec<&'static SettingDescriptor> {
    if is_master_detail(group) {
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
    /// Pin the Setting to a Fixed or named Open choice.
    Pin(SettingMutation),
    /// Pin a `TextList` Open Setting to `entries` via `mutation`.
    PinTextList {
        mutation: SettingMutation,
        entries: Vec<String>,
    },
    /// Pin a text Open Setting to `text` via `mutation`.
    PinText {
        mutation: SettingMutation,
        text: String,
    },
    /// Pin a Numeric Open Setting to `value`, carrying both the typed mutation and its parsed integer so the inline
    /// input, live preview, and accessibility value update optimistically while the Server answers.
    PinNumeric {
        mutation: SettingMutation,
        value: u64,
    },
    /// Pin an `AgentSelection` Open Setting to `selection` via `mutation`.
    PinAgentSelection {
        mutation: SettingMutation,
        selection: AgentSelection,
    },
    /// Remove the Setting's pin so its built-in default resumes.
    Reset,
}

impl PendingIntent {
    /// The pinned [`SettingMutation`] carried by any pin intent, or `None` for [`Self::Reset`].
    fn pinned_mutation(&self) -> Option<&SettingMutation> {
        match self {
            Self::Pin(mutation)
            | Self::PinTextList { mutation, .. }
            | Self::PinText { mutation, .. }
            | Self::PinNumeric { mutation, .. }
            | Self::PinAgentSelection { mutation, .. } => Some(mutation),
            Self::Reset => None,
        }
    }

    /// Whether this intent pins the Setting (as opposed to resetting it).
    fn is_pin(&self) -> bool {
        self.pinned_mutation().is_some()
    }
}

/// Identifies one `TextList` Setting row and its schema choice descriptor across row rendering, mutations, and an
/// open `FromListEditor` Directory Browser.
#[derive(Clone, Copy)]
struct TextListTarget {
    descriptor: &'static SettingDescriptor,
    choice: TextListSettingChoice,
    context: RowContext,
}

/// Identifies one `AgentSelection` Setting row and its schema callbacks across row rendering, mutations, and an
/// open Setting-mode `ModelPicker`.
#[derive(Clone, Copy)]
struct AgentSelectionTarget {
    descriptor: &'static SettingDescriptor,
    choice: AgentSelectionChoice,
    context: RowContext,
}

/// What to do with a `TextList` row's add input after a candidate entry commits.
#[derive(Clone, Copy)]
enum AfterListAdd {
    /// Leave the add input untouched (used when an entry arrives from the Directory Browser).
    KeepDraft,
    /// Clear the add input after pressing the `Add` button.
    ClearInput,
    /// Clear the add input while keeping focus inside it so the reader can keep typing entries on `Enter`.
    ClearInputKeepFocus,
}

/// An optimistic in-flight Setting mutation awaiting the Server's answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PendingEdit {
    pub(crate) request_id: u64,
    pub(crate) intent: PendingIntent,
}

#[derive(Clone, Copy)]
pub(crate) enum AccessOpener {
    Sidebar,
    Session,
    Surface(shaman_client_model::keys::KeySurface),
}

/// State held on [`Window`] for the desktop app's settings view.
#[derive(Clone)]
pub(crate) struct SettingsView {
    access_opener: Option<AccessOpener>,
    pub(crate) switch: Option<switch::Destination>,
    open: bool,
    schema: &'static [SettingDescriptor],
    /// The OS permission behind the Notifications row while the sheet is open.
    pub(crate) notification_permission: notification_permission::NotificationPermission,
    /// The Setting group on show.
    pub(crate) group: SettingGroup,
    /// What the Providers group holds.
    pub(crate) providers: providers::ProvidersView,
    /// What "This machine's identity" holds beneath the Remote access group's rows.
    pub(crate) identity: identity::IdentityView,
    /// What "Paired peers" holds beneath the Remote access group's rows.
    pub(crate) peers: peers::PeersView,
    pub(crate) remote_icon_query: TextEdit,
    pub(crate) remote_name: TextEdit,
    pub(crate) relay_input: TextEdit,
    /// What "Serving status" and "Paired remotes" hold beneath the Remote access group's rows.
    pub(crate) serving: serving::ServingView,
    /// What "Network sharing" holds beneath the Remote access group's rows (#1293).
    pub(crate) fleet_sharing: fleet_sharing::FleetSharingView,
    /// What the Integrations group holds beside the shared model's state.
    pub(crate) integrations: integrations::IntegrationsView,
    /// Per-group selected row index while the sheet stays open (reset to `0` on close/reopen).
    selected_by_group: [usize; PANEL_GROUPS.len()],
    /// Setting keys whose inline `i` metadata disclosure is currently expanded (cleared when Settings closes).
    /// Stored as `String` so both static `SCHEMA` keys and dynamic ACP Provider keys (`provider.<id>.*`) share one set.
    expanded_info: HashSet<String>,
    /// Draft text inputs for inline `TextList` add bars, keyed by Setting key.
    list_inputs: HashMap<&'static str, TextEdit>,
    /// Shared empty `TextEdit` returned when a `TextList` row has no active draft entry yet.
    empty_list_input: TextEdit,
    /// Active `TextList` target while Directory Browser is open with `DirectoryBrowserProvenance::FromListEditor`.
    list_browser_target: Option<TextListTarget>,
    /// Active inline `TextEdit` draft buffers for Open numeric Settings, keyed by Setting key.
    numeric_drafts: HashMap<&'static str, TextEdit>,
    /// What is being written for multi-line text Settings and not yet saved, keyed by Setting key.
    text_drafts: HashMap<&'static str, TextEdit>,
    /// Active `AgentSelection` target while `ModelPicker` is open in Setting mode.
    agent_picker_target: Option<AgentSelectionTarget>,
    /// Structured whole-file error list from the latest snapshot while Settings is open, used to detect live arrivals
    /// independently of path-abbreviation changes on reconnect.
    last_file_errors: Vec<SettingsDiagnostic>,
    /// Laid-out viewport and wrapped content heights of the whole-file error banner scroll pane, used to gate
    /// keyboard focusability on actual overflow rather than a line-count estimate.
    file_error_viewport_h: f32,
    file_error_content_h: f32,
    next_request_id: u64,
    pending: HashMap<&'static str, PendingEdit>,
    errors: HashMap<&'static str, String>,
    /// Debug/test scene override forcing a specific sheet width (e.g. `660.0` medium, `520.0` narrow) at default
    /// snapshot size.
    #[cfg(any(debug_assertions, test))]
    pub(crate) preview_width: Option<f32>,
    /// Debug/test scene override starting the active group list scrolled to its foot so lower rows (`serving.port`,
    /// `serving.bindAddress`, `serving.relays`) stand unclipped in static snapshots.
    #[cfg(any(debug_assertions, test))]
    pub(crate) preview_scroll_bottom: bool,
    /// Put the serving summary first for single-frame invite scenes.
    #[cfg(any(debug_assertions, test))]
    pub(crate) preview_serving: bool,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self {
            open: false,
            access_opener: None,
            switch: None,
            schema: SCHEMA,
            notification_permission: Default::default(),
            group: SettingGroup::General,
            providers: providers::ProvidersView::default(),
            identity: identity::IdentityView::default(),
            peers: peers::PeersView::default(),
            remote_icon_query: TextEdit::new(""),
            remote_name: TextEdit::new(""),
            relay_input: TextEdit::new(""),
            serving: serving::ServingView::default(),
            fleet_sharing: fleet_sharing::FleetSharingView::default(),
            integrations: integrations::IntegrationsView::default(),
            selected_by_group: [0; PANEL_GROUPS.len()],
            expanded_info: HashSet::new(),
            list_inputs: HashMap::new(),
            empty_list_input: TextEdit::new(""),
            list_browser_target: None,
            numeric_drafts: HashMap::new(),
            text_drafts: HashMap::new(),
            agent_picker_target: None,
            last_file_errors: Vec::new(),
            file_error_viewport_h: 0.0,
            file_error_content_h: 0.0,
            next_request_id: 1,
            pending: HashMap::new(),
            errors: HashMap::new(),
            #[cfg(any(debug_assertions, test))]
            preview_width: None,
            #[cfg(any(debug_assertions, test))]
            preview_scroll_bottom: false,
            #[cfg(any(debug_assertions, test))]
            preview_serving: false,
        }
    }
}

impl SettingsView {
    /// Remembers `row_index` for `group` when `context` belongs to a non-Providers group list.
    fn select_row_for_context(&mut self, context: RowContext) {
        if let RowContext::Group { group, index, .. } = context {
            self.set_selected_row(group, index);
        }
    }

    /// Scroll viewport key hosting Setting rows in the currently active group.
    fn active_scroll_container_key(&self) -> &'static str {
        match self.group {
            SettingGroup::Providers => providers::DETAIL_KEY,
            SettingGroup::Integrations => integrations::detail::DETAIL_KEY,
            _ => SETTINGS_LIST_KEY,
        }
    }

    /// Whether the settings sheet is currently open.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The schema table this settings view lists from (defaults to [`SCHEMA`]).
    pub(crate) fn schema(&self) -> &'static [SettingDescriptor] {
        self.schema
    }

    /// Whether the inline metadata disclosure for `key` is currently expanded.
    pub(crate) fn is_info_expanded(&self, key: &str) -> bool {
        self.expanded_info.contains(key)
    }

    /// Expands the inline metadata disclosure for `key` (used by debug scenes and tests).
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn expand_info(&mut self, key: impl Into<String>) {
        self.expanded_info.insert(key.into());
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
        self.access_opener = None;
        self.switch = None;
        self.notification_permission.clear();
        self.group = SettingGroup::General;
        self.selected_by_group = [0; PANEL_GROUPS.len()];
        self.expanded_info.clear();
        self.list_inputs.clear();
        self.list_browser_target = None;
        self.numeric_drafts.clear();
        self.text_drafts.clear();
        self.agent_picker_target = None;
        self.last_file_errors.clear();
        self.file_error_viewport_h = 0.0;
        self.file_error_content_h = 0.0;
    }

    /// The `TextList` add-bar `TextEdit` for `key`, or a shared empty editor when untouched.
    pub(crate) fn list_input(&self, key: &str) -> &TextEdit {
        self.list_inputs.get(key).unwrap_or(&self.empty_list_input)
    }

    /// Mutable access to the `TextList` add-bar `TextEdit` for `key`, creating one on demand.
    pub(crate) fn list_input_mut(&mut self, key: &'static str) -> &mut TextEdit {
        self.list_inputs
            .entry(key)
            .or_insert_with(|| TextEdit::new(""))
    }

    /// Heading for the Directory Browser when opened from a `TextList` Setting row's `Browse…` button.
    pub(crate) fn list_browser_title(&self) -> Option<&'static str> {
        self.list_browser_target.map(|target| target.choice.label())
    }

    /// Clears the active `FromListEditor` Directory Browser target (e.g. when closing all pickers).
    pub(crate) fn clear_list_browser_target(&mut self) {
        self.list_browser_target = None;
    }

    /// Clears the active Setting-mode `ModelPicker` target (e.g. when closing all pickers).
    pub(crate) fn clear_agent_picker_target(&mut self) {
        self.agent_picker_target = None;
    }

    /// The entries currently displayed for a `TextList` Setting (optimistic pending edit, else authoritative snapshot).
    pub(crate) fn displayed_entries(
        &self,
        descriptor: &SettingDescriptor,
        choice: TextListSettingChoice,
        settings: &EffectiveSettings,
    ) -> Vec<String> {
        match self.pending.get(descriptor.key).map(|p| &p.intent) {
            Some(PendingIntent::PinTextList { entries, .. }) => entries.clone(),
            Some(PendingIntent::Reset) => choice.seed(&EffectiveSettings::default()),
            Some(
                PendingIntent::Pin(_)
                | PendingIntent::PinText { .. }
                | PendingIntent::PinNumeric { .. }
                | PendingIntent::PinAgentSelection { .. },
            )
            | None => choice.seed(settings),
        }
    }

    /// The pinned `AgentSelection` currently displayed for an `AgentSelection` Setting (optimistic pending edit,
    /// else authoritative snapshot), or `None` when a named choice is active.
    pub(crate) fn displayed_agent_selection(
        &self,
        descriptor: &SettingDescriptor,
        choice: AgentSelectionChoice,
        settings: &EffectiveSettings,
    ) -> Option<AgentSelection> {
        match self.pending.get(descriptor.key).map(|p| &p.intent) {
            Some(PendingIntent::PinAgentSelection { selection, .. }) => Some(selection.clone()),
            Some(PendingIntent::Pin(_)) => None,
            Some(PendingIntent::Reset) => (choice.current)(&EffectiveSettings::default()),
            Some(
                PendingIntent::PinTextList { .. }
                | PendingIntent::PinText { .. }
                | PendingIntent::PinNumeric { .. },
            )
            | None => (choice.current)(settings),
        }
    }

    /// The active inline numeric `TextEdit` draft for `key`, if one has been created.
    #[cfg(test)]
    pub(crate) fn numeric_draft(&self, key: &str) -> Option<&TextEdit> {
        self.numeric_drafts.get(key)
    }

    /// Returns a mutable reference to `key`'s inline numeric draft, seeding it with `fallback_text` if absent.
    fn numeric_draft_mut(&mut self, key: &'static str, fallback_text: &str) -> &mut TextEdit {
        self.numeric_drafts
            .entry(key)
            .or_insert_with(|| TextEdit::new(fallback_text))
    }

    /// Whether the whole-file Config Document error banner's wrapped content currently overflows its scroll viewport.
    fn file_error_banner_overflowing(&self) -> bool {
        self.file_error_viewport_h > 0.0
            && self.file_error_content_h > self.file_error_viewport_h + 1.0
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
        self.notification_permission
            .pose(rune_notify::Permission::Allowed);
        self.pending.clear();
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

    /// Opens the settings sheet on its Providers group for a debug scene with `inventory: None` (initial load in
    /// flight), showing Native fallback rows beside the quiet inline loading indicator.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_providers_loading(&mut self, selected: Option<&str>) {
        self.pose_open();
        self.group = SettingGroup::Providers;
        self.providers.pose_loading(selected);
    }

    /// Closes the settings sheet without touching focus (used when a notification press dismisses all overlays).
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.reset_navigation();
        self.errors.clear();
        self.providers.shut();
        self.peers.clear();
        self.relay_input = TextEdit::new("");
        self.identity.clear();
        self.serving.clear();
        self.fleet_sharing.clear();
    }

    pub(crate) fn clear_identity_confirmations(&mut self) {
        self.peers.clear_transient();
        self.fleet_sharing.clear();
        self.identity.invalidate_review();
    }

    /// Clears transient in-flight edits and errors (used on Server reattach so fresh Settings refill the sheet).
    pub(crate) fn clear_transient(&mut self) {
        self.switch = None;
        self.pending.clear();
        self.errors.clear();
        self.list_browser_target = None;
        self.numeric_drafts.clear();
        self.agent_picker_target = None;
        self.providers.clear_transient();
        self.peers.clear_transient();
        self.relay_input = TextEdit::new("");
        self.identity.clear();
        self.serving.clear();
        self.fleet_sharing.clear();
    }

    /// Closes the settings sheet and clears all transient state (used when the run ends, so it never shows without a
    /// Server).
    pub(crate) fn close_and_clear(&mut self) {
        self.open = false;
        self.reset_navigation();
        self.pending.clear();
        self.errors.clear();
        self.providers.clear_transient();
        self.peers.clear();
        self.relay_input = TextEdit::new("");
        self.identity.clear();
        self.serving.clear();
        self.fleet_sharing.clear();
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
            let settled = match pending.intent.pinned_mutation() {
                Some(target) => {
                    descriptor.in_force(settings) == *target && is_pinned(descriptor.key)
                }
                None => descriptor.holds_default(settings) && !is_pinned(descriptor.key),
            };
            !settled
        });
        self.providers.reconcile_settings(settings, &is_pinned);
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
        self.numeric_drafts.remove(key);
        self.errors.insert(key, SAVE_FAILED_MESSAGE.to_owned());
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
        match self.pending.get(descriptor.key) {
            Some(pending) => pending
                .intent
                .pinned_mutation()
                .cloned()
                .unwrap_or_else(|| descriptor.built_in_default()),
            None => descriptor.in_force(settings),
        }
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
            return match pending.intent.pinned_mutation() {
                Some(target) => named.iter().position(|choice| choice.mutation() == *target),
                None => descriptor
                    .default_choice()
                    .and_then(|default| named.iter().position(|c| c.value == default.value)),
            };
        }
        effective_choice_index(descriptor, settings)
    }

    /// The active segment of a hybrid named + numeric Setting (named choice or numeric mode).
    fn displayed_hybrid_segment(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> HybridSegment {
        match self.displayed_choice_index(descriptor, settings) {
            Some(idx) => HybridSegment::Named(idx),
            None => HybridSegment::Numeric,
        }
    }

    /// Editable integer text currently in force for a numeric Setting (optimistic pending edit, else authoritative
    /// snapshot).
    fn displayed_numeric_text(
        &self,
        descriptor: &SettingDescriptor,
        numeric: NumericSettingChoice,
        settings: &EffectiveSettings,
    ) -> String {
        match self.pending.get(descriptor.key).map(|p| &p.intent) {
            Some(PendingIntent::PinNumeric { value, .. }) => value.to_string(),
            Some(PendingIntent::Reset) => numeric.seed(&EffectiveSettings::default()),
            Some(
                PendingIntent::Pin(_)
                | PendingIntent::PinTextList { .. }
                | PendingIntent::PinText { .. }
                | PendingIntent::PinAgentSelection { .. },
            )
            | None => numeric.seed(settings),
        }
    }

    /// Spelled value currently in force for a numeric Setting (optimistic pending edit, else authoritative snapshot).
    fn displayed_numeric_spelled(
        &self,
        descriptor: &SettingDescriptor,
        numeric: NumericSettingChoice,
        settings: &EffectiveSettings,
    ) -> String {
        let text = self.displayed_numeric_text(descriptor, numeric, settings);
        numeric
            .parse(&text)
            .map(|value| numeric.spell(value))
            .unwrap_or(text)
    }

    /// Accessible value string for a Setting row across Fixed and Open control families (`#1015 §8.4`).
    fn row_accessible_value(
        &self,
        descriptor: &SettingDescriptor,
        control: RowControl,
        settings: &EffectiveSettings,
        offers_machines: bool,
        model_picker: &ModelPicker,
    ) -> String {
        let current_index = self.displayed_choice_index(descriptor, settings);
        match control {
            RowControl::Switch { on_index, .. } => {
                if current_index == Some(on_index) {
                    "On".to_owned()
                } else {
                    "Off".to_owned()
                }
            }
            RowControl::Segments { choices } => format_offered_value(
                choices,
                &offered_choices(descriptor, settings, offers_machines),
                current_index,
            ),
            RowControl::PureNumeric { numeric } => {
                self.displayed_numeric_spelled(descriptor, numeric, settings)
            }
            RowControl::HybridNumeric { named, numeric } => {
                match self.displayed_hybrid_segment(descriptor, settings) {
                    HybridSegment::Named(idx) => {
                        named.get(idx).map(choice_words).unwrap_or_else(|| {
                            self.displayed_numeric_spelled(descriptor, numeric, settings)
                        })
                    }
                    HybridSegment::Numeric => {
                        self.displayed_numeric_spelled(descriptor, numeric, settings)
                    }
                }
            }
            RowControl::TextList { choice } => {
                let entries = self.displayed_entries(descriptor, choice, settings);
                text_list_accessible_value(choice, entries.len())
            }
            RowControl::Text { choice } => text_setting::text_accessible_value(
                choice,
                &self.displayed_text(descriptor, choice, settings),
            ),
            RowControl::AgentSelection { named, choice } => {
                if let Some(selection) =
                    self.displayed_agent_selection(descriptor, choice, settings)
                {
                    format_pinned_agent_selection(model_picker, &selection).0
                } else {
                    current_index
                        .and_then(|idx| named.get(idx))
                        .map(choice_words)
                        .unwrap_or_default()
                }
            }
            RowControl::OpenNamed { named, spell } => match current_index {
                Some(_) => format_segment_value(named, current_index),
                None => format!("{}, from config", spell(settings)),
            },
        }
    }

    /// Returns `Some(numeric)` when `descriptor` currently displays an active inline numeric input (always for pure
    /// numeric rows, and whenever the numeric segment is selected for hybrid rows).
    fn row_has_active_numeric_input(
        &self,
        descriptor: &SettingDescriptor,
        settings: &EffectiveSettings,
    ) -> Option<NumericSettingChoice> {
        match row_control(descriptor)? {
            RowControl::PureNumeric { numeric } => Some(numeric),
            RowControl::HybridNumeric { numeric, .. } => {
                (self.displayed_hybrid_segment(descriptor, settings) == HybridSegment::Numeric)
                    .then_some(numeric)
            }
            RowControl::Switch { .. }
            | RowControl::Segments { .. }
            | RowControl::TextList { .. }
            | RowControl::Text { .. }
            | RowControl::AgentSelection { .. }
            | RowControl::OpenNamed { .. } => None,
        }
    }

    /// Whether `key` is currently pinned in a Config Document, reconciled with any optimistic in-flight edit
    /// (including when pinned to its own built-in default).
    pub(crate) fn row_is_pinned(&self, key: &str, model: &ClientModel) -> bool {
        match self.pending.get(key) {
            Some(pending) => pending.intent.is_pin(),
            None => model.is_pinned(key),
        }
    }

    /// Every Setting key currently pinned in `model`, reconciled with any optimistic in-flight edits (including
    /// Provider enablement and ACP permissions edits).
    fn effective_pinned_keys<'a>(&'a self, model: &'a ClientModel) -> Vec<Cow<'a, str>> {
        let mut keys: Vec<Cow<'a, str>> = model
            .pinned_settings()
            .iter()
            .map(String::as_str)
            .filter(|key| {
                self.row_is_pinned(key, model)
                    && self.providers.pending_pin_override(key).unwrap_or(true)
            })
            .map(Cow::Borrowed)
            .collect();
        for (&key, pending) in &self.pending {
            if pending.intent.is_pin() {
                keys.push(Cow::Borrowed(key));
            }
        }
        for key in self.providers.pending_pinned_keys() {
            keys.push(Cow::Owned(key));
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

/// The places in the schema of the choices `descriptor`'s segments stand for: those a settings panel offers as things
/// stand (`SettingDescriptor::offers`).
fn offered_choices(
    descriptor: &SettingDescriptor,
    settings: &EffectiveSettings,
    offers_machines: bool,
) -> Vec<usize> {
    descriptor
        .values
        .named()
        .iter()
        .enumerate()
        .filter(|(_, choice)| descriptor.offers(choice, settings, offers_machines))
        .map(|(index, _)| index)
        .collect()
}

/// Formats an active segmented choice's accessible value as `"<Words>, <pos> of <len>"`.
fn format_segment_value(choices: &[SettingChoice], current_index: Option<usize>) -> String {
    let offered = (0..choices.len()).collect::<Vec<_>>();
    format_offered_value(choices, &offered, current_index)
}

/// The same, counting among the choices `offered` alone.
fn format_offered_value(
    choices: &[SettingChoice],
    offered: &[usize],
    current_index: Option<usize>,
) -> String {
    let current = current_index.and_then(|index| {
        Some((
            offered.iter().position(|&at| at == index)?,
            choices.get(index)?,
        ))
    });
    match current {
        Some((at, choice)) => {
            format!("{}, {} of {}", choice_words(choice), at + 1, offered.len())
        }
        None => String::new(),
    }
}

/// Accessible value string for a `TextList` row: `"None"`, `"1 folder"`/`"<n> folders"` for directory lists, or
/// `"1 entry"`/`"<n> entries"` otherwise.
pub(crate) fn text_list_accessible_value(choice: TextListSettingChoice, count: usize) -> String {
    match (count, choice.names_directories()) {
        (0, _) => "None".to_owned(),
        (1, true) => "1 folder".to_owned(),
        (n, true) => format!("{n} folders"),
        (1, false) => "1 entry".to_owned(),
        (n, false) => format!("{n} entries"),
    }
}

/// Steps `current` by signed `delta` within `0..len`, clamping at both ends and returning `None` when unchanged.
fn step_clamped(current: usize, len: usize, delta: i32) -> Option<usize> {
    if len == 0 || delta == 0 {
        return None;
    }
    let step = delta.unsigned_abs() as usize;
    let next = if delta < 0 {
        current.saturating_sub(step)
    } else {
        (current + step).min(len - 1)
    };
    (next != current).then_some(next)
}

/// Joins an optional base description with `", pinned"`, `", details expanded"`, and active per-key diagnostics
/// for screen-reader focus announcements across Setting rows and Provider controls.
pub(crate) fn join_accessible_description(
    base: Option<&str>,
    pinned: bool,
    diagnostics: &[&str],
    info_expanded: bool,
) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(3 + diagnostics.len());
    if let Some(base) = base
        && !base.is_empty()
    {
        parts.push(base);
    }
    if pinned {
        parts.push("pinned");
    }
    if info_expanded {
        parts.push("details expanded");
    }
    parts.extend_from_slice(diagnostics);
    parts.join(", ")
}

/// Accessible description for a row: the Setting's own description, plus `", pinned"` where pinned,
/// `", details expanded"` when its inline metadata disclosure is open, and any active per-key diagnostics.
fn accessible_description(
    descriptor: &SettingDescriptor,
    pinned: bool,
    diagnostics: &[&str],
    info_expanded: bool,
) -> String {
    join_accessible_description(
        Some(descriptor.description),
        pinned,
        diagnostics,
        info_expanded,
    )
}

/// Human-formatted built-in default value for a Setting's metadata disclosure.
pub(crate) fn default_value_words(descriptor: &SettingDescriptor) -> String {
    if let Some(choices) = fixed_choices(descriptor)
        && let ControlKind::Switch { on_index, .. } = control_kind(choices)
    {
        return if default_choice_index(descriptor) == on_index {
            "On".to_owned()
        } else {
            "Off".to_owned()
        };
    }
    if let Some(choice) = text_list_choice(descriptor) {
        let defaults = choice.seed(&EffectiveSettings::default());
        return if defaults.is_empty() {
            "None".to_owned()
        } else {
            defaults.join(", ")
        };
    }
    if let Some(choice) = descriptor.default_choice() {
        return choice_words(choice);
    }
    descriptor
        .default_spelling()
        .map(|spelling| spelling.into_owned())
        .unwrap_or_else(|| "None".to_owned())
}

/// Path facts for this machine's Server (which always owns Settings, regardless of Landing's Origin).
pub(crate) fn local_workspace_paths(window: &Window) -> WorkspacePaths {
    window
        .model
        .checkouts_and_paths()
        .paths_for(&Origin::Local)
        .unwrap_or_default()
}

/// Heading shared by the whole-file Config Document error banner and its live-region announcements.
const FILE_ERROR_HEADING: &str = "Config file could not be loaded";

/// Formats whole-file Config Document errors in `diagnostics` using `paths`.
fn format_whole_file_errors(
    diagnostics: &[SettingsDiagnostic],
    paths: &WorkspacePaths,
) -> Vec<String> {
    whole_file_errors(diagnostics)
        .into_iter()
        .map(|diagnostic| format_diagnostic(diagnostic, paths))
        .collect()
}

/// Structured whole-file Config Document errors currently reported by the local Server.
fn owned_whole_file_errors(window: &Window) -> Vec<SettingsDiagnostic> {
    whole_file_errors(window.model.settings_diagnostics())
        .into_iter()
        .cloned()
        .collect()
}

/// Entries in `current` not matched one-for-one by `baseline`, preserving `current`'s order.
fn multiset_diff<'a>(
    current: &[&'a SettingsDiagnostic],
    baseline: &[SettingsDiagnostic],
) -> Vec<&'a SettingsDiagnostic> {
    let mut remaining: Vec<&SettingsDiagnostic> = baseline.iter().collect();
    current
        .iter()
        .copied()
        .filter(|entry| {
            if let Some(pos) = remaining.iter().position(|old| *old == *entry) {
                remaining.swap_remove(pos);
                false
            } else {
                true
            }
        })
        .collect()
}

/// Spoken announcement for one or more formatted whole-file Config Document errors.
fn file_error_announcement<S: AsRef<str>>(errors: &[S]) -> String {
    let joined = errors
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join("; ");
    format!("{FILE_ERROR_HEADING}. {joined}")
}

impl Window {
    /// Opens the settings view when attached and not already covered by another modal overlay.
    pub(crate) fn open_settings(&mut self, tx: &mut Tx) {
        if !matches!(self.server, ServerStanding::Attached) || self.overlay_open() {
            return;
        }
        self.leave_machine_choice();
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
        self.settings.last_file_errors = owned_whole_file_errors(self);
        if !self.settings.last_file_errors.is_empty() {
            let paths = local_workspace_paths(self);
            let formatted = format_whole_file_errors(&self.settings.last_file_errors, &paths);
            tx.announce(file_error_announcement(&formatted), LiveRegion::Polite);
        }
        self.settings.errors.clear();
        self.settings.providers.shut();
        self.synced_surface = None;
        let focus_target = group_rows(self.settings.schema, SettingGroup::General)
            .first()
            .map(|descriptor| row_key(descriptor.key))
            .unwrap_or_else(|| SETTINGS_CLOSE_KEY.to_owned());
        tx.focus_when_shown(focus_target, false);
    }

    pub(crate) fn dismiss_settings(&mut self) {
        if self
            .interactive
            .as_ref()
            .is_some_and(|a| a.serial.is_some())
        {
            self.end_interactive();
        }
        self.offer_setup = false;
        self.model.cancel_invite_ways();
        self.model.identity_step = Default::default();
        self.settings.close();
    }

    /// Shuts the settings view, resets per-group row memory, and returns keyboard focus to the main view's foot.
    pub(crate) fn close_settings(&mut self, tx: &mut Tx) {
        self.model.remote_editor().close();
        self.settings.remote_icon_query = TextEdit::new("");
        self.settings.remote_name = TextEdit::new("");
        self.model.hide_relay_login();
        self.model.cancel_relay_review();
        self.model.cancel_relay_serving();
        if !self.settings.open {
            return;
        }
        let opener = self.settings.access_opener.take();
        let resume = self.offer_setup && self.model.verification_open();
        self.dismiss_settings();
        if resume {
            tx.focus_when_shown("invite-connect.review.back-0", true);
            return;
        }
        match opener {
            Some(AccessOpener::Sidebar)
                if self.panes.sidebar.is_open() || self.panes.sidebar.is_peeking() =>
            {
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown("sidebar-scope", true);
            }
            Some(AccessOpener::Session)
                if self
                    .model
                    .open()
                    .route()
                    .is_some_and(|r| r.origin.remote_name().is_some()) =>
            {
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown("band-remote", true);
            }
            Some(AccessOpener::Surface(surface)) => self.restore_focus_to(surface, tx),
            _ => self.focus_main_foot(tx),
        }
    }

    /// Opens the settings that manage remote access from the machines to begin on, wherever that list stands, or from
    /// the Sidebar's scopes.
    pub(crate) fn manage_remote_access(&mut self, tx: &mut Tx) {
        let opener = self
            .leave_machine_choice()
            .map_or(AccessOpener::Sidebar, AccessOpener::Surface);
        self.open_remote_access(
            shaman_client_model::access::AccessTarget::Machines,
            opener,
            tx,
        );
    }

    pub(crate) fn open_remote_access(
        &mut self,
        target: shaman_client_model::access::AccessTarget<'_>,
        opener: AccessOpener,
        tx: &mut Tx,
    ) -> bool {
        use shaman_client_model::access::AccessTarget;
        if self.settings.is_open() {
            return false;
        }
        self.open_settings(tx);
        if !self.settings.is_open() {
            return false;
        }
        self.settings.access_opener = Some(opener);
        self.show_settings_group(SettingGroup::RemoteAccess, true, tx);
        let machine = self.model.access_target(target);
        let pin = machine.as_ref().map(|m| m.fingerprint.to_owned());
        let inbound = machine
            .and_then(|m| m.peer)
            .map(|peer| peers::part_key(&peer.id, "details"));
        if matches!(target, AccessTarget::Inbound)
            && let (Some(key), Some(pin)) = (inbound, pin.as_ref())
        {
            self.settings.peers.manage(pin.clone());
            tx.focus_when_shown(key.clone(), true);
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, key);
        } else {
            self.focus_machine(pin, matches!(target, AccessTarget::Session(_)), tx);
        }
        true
    }

    /// Opens Settings on the Remote access group and scrolls directly to the
    /// "Network sharing" fleet review section without editing any permissions
    /// (#1274, #1293).
    pub(crate) fn open_network_sharing_settings(&mut self, tx: &mut Tx) {
        if !self.settings.is_open() {
            self.open_settings(tx);
        }
        if self.settings.is_open() {
            self.show_settings_group(SettingGroup::RemoteAccess, false, tx);
            tx.scroll_into_view_in(SETTINGS_LIST_KEY, fleet_sharing::SECTION_KEY);
        }
    }

    /// Whether a subview of Providers (`Registry` or `ManualForm`) or of Integrations (a token, a host to add, an
    /// account, SSH aliases) is open, hiding the category rail and suppressing group cycling.
    fn in_settings_subview(&self) -> bool {
        (self.settings.group == SettingGroup::Providers
            && self.settings.providers.subview != providers::ProvidersSubview::Detail)
            || self.in_integrations_subview()
    }

    /// Whether group cycling (`Ctrl+Tab` / `Ctrl+Shift+Tab`) is suppressed by a subview or a modal dialog.
    fn group_cycling_suppressed(&self) -> bool {
        self.settings.switch.is_some()
            || self.in_settings_subview()
            || (self.settings.group == SettingGroup::Providers
                && self.settings.providers.removal.is_some())
            || self.settings.peers.removal.is_some()
            || self.model.identity_step.is_open()
            || self.settings.identity.has_confirm()
    }

    /// Switches the displayed group from a rail/pill focus change without moving focus out of the rail.
    fn select_settings_group_from_rail(&mut self, group: SettingGroup, tx: &mut Tx) -> bool {
        if !self.settings.open
            || self.group_cycling_suppressed()
            || (group != self.settings.group
                && self.guard_access_switch(switch::Destination::Group(group), tx))
        {
            return false;
        }
        let was = self.settings.group;
        if was != group {
            self.model.cancel_invite_ways();
            self.model.remote_editor().close();
            self.model.hide_relay_login();
            self.model.cancel_relay_review();
            self.model.cancel_relay_serving();
        }
        self.settings.group = group;
        self.settings.providers.leave_subview();
        if was != SettingGroup::Providers && group == SettingGroup::Providers {
            self.read_providers();
        }
        if was != SettingGroup::RemoteAccess && group == SettingGroup::RemoteAccess {
            self.read_passive_serving_diagnostics();
        }
        true
    }

    /// Moves keyboard focus to `group` inside the category rail/pill strip (selection-follows-focus).
    fn focus_rail_group(&mut self, group: SettingGroup, tx: &mut Tx) {
        if !self.select_settings_group_from_rail(group, tx) {
            return;
        }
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
        if self.settings.group == SettingGroup::Integrations {
            self.focus_integrations_list(tx);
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
        if !self.select_settings_group_from_rail(group, tx) {
            return;
        }
        tx.scroll_into_view_in(SETTINGS_RAIL_KEY, nav_key(group));
        self.focus_active_group_content(show_ring, tx);
    }

    /// Answers the settings view's semantic commands of its own: cycling groups (`SettingsTabNext` /
    /// `SettingsTabPrevious`, wrapping across all 9 `PANEL_GROUPS` and suppressed inside a subview or a Provider's removal
    /// confirmation), toggling a row's inline metadata disclosure (`SettingsRowDetailsToggle`), copying a row's Config
    /// Document key (`SettingsRowKeyCopy`), and the Providers group's commands. Answers whether `command` did anything.
    pub(crate) fn run_settings_command(&mut self, command: SemanticCommandId, tx: &mut Tx) -> bool {
        match command {
            SemanticCommandId::SettingsTabPrevious | SemanticCommandId::SettingsTabNext => {
                if !self.settings.open || self.group_cycling_suppressed() {
                    return false;
                }
                let step = match command {
                    SemanticCommandId::SettingsTabPrevious => PANEL_GROUPS.len() - 1,
                    SemanticCommandId::SettingsTabNext => 1,
                    _ => unreachable!(),
                };
                let current = panel_group_index(self.settings.group);
                let next = PANEL_GROUPS[(current + step) % PANEL_GROUPS.len()];
                self.show_settings_group(next, true, tx);
                true
            }
            SemanticCommandId::SettingsRowDetailsToggle | SemanticCommandId::SettingsRowKeyCopy => {
                let Some(descriptor) = self.selected_setting_descriptor() else {
                    return false;
                };
                self.run_settings_row_command(command, descriptor.key, tx)
            }
            _ => self.run_providers_command(command, tx),
        }
    }

    /// Runs a row-scoped settings semantic command (`SettingsRowDetailsToggle` / `SettingsRowKeyCopy`) against an
    /// explicit `key` without altering the remembered listbox selection. Works on both non-Providers groups and the
    /// Providers detail pane (suppressed inside subviews).
    pub(crate) fn run_settings_row_command(
        &mut self,
        command: SemanticCommandId,
        key: &str,
        tx: &mut Tx,
    ) -> bool {
        if !self.settings.open || self.in_settings_subview() {
            return false;
        }
        match command {
            SemanticCommandId::SettingsRowDetailsToggle => {
                self.toggle_setting_info(key);
                true
            }
            SemanticCommandId::SettingsRowKeyCopy => {
                self.copy_setting_key(key, tx);
                true
            }
            _ => false,
        }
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

    /// Records an optimistic in-flight Setting `intent` on `key`, clears any stale row error, and sends `mutation` to
    /// the Server.
    fn send_setting_mutation(
        &mut self,
        key: &'static str,
        mutation: SettingMutation,
        intent: PendingIntent,
    ) {
        let request_id = self.settings.take_request_id();
        self.settings.errors.remove(key);
        self.settings
            .pending
            .insert(key, PendingEdit { request_id, intent });
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(mutation),
        })]);
    }

    /// Optimistically applies an arbitrary `mutation` (Fixed choice or named Open value) for `descriptor` and sends it
    /// to the Server.
    pub(crate) fn apply_descriptor_mutation(
        &mut self,
        descriptor: &'static SettingDescriptor,
        mutation: SettingMutation,
    ) {
        if self.defer_for_identity(&mutation) {
            return;
        }
        self.send_setting_mutation(
            descriptor.key,
            mutation.clone(),
            PendingIntent::Pin(mutation),
        );
    }

    /// Optimistically applies a numeric `mutation` and parsed `value` for `descriptor` and sends it to the Server.
    fn apply_descriptor_numeric_mutation(
        &mut self,
        descriptor: &'static SettingDescriptor,
        mutation: SettingMutation,
        value: u64,
    ) {
        self.send_setting_mutation(
            descriptor.key,
            mutation.clone(),
            PendingIntent::PinNumeric { mutation, value },
        );
    }

    fn offered_choices(&self, descriptor: &SettingDescriptor) -> Vec<usize> {
        offered_choices(
            descriptor,
            self.model.settings(),
            self.model.remotes().offers_machines(),
        )
    }

    /// Picks named `choice_index` for `descriptor`, updating optimistically and asking the Server to pin it.
    pub(crate) fn apply_descriptor_choice(
        &mut self,
        descriptor: &'static SettingDescriptor,
        choice_index: usize,
    ) {
        let named = descriptor.values.named();
        let Some(choice) = named.get(choice_index) else {
            return;
        };
        self.settings.numeric_drafts.remove(descriptor.key);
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

    /// Focuses `descriptor`'s inline numeric `TextEdit` with its current text selected so the user can overwrite it,
    /// mutating any existing draft in place to preserve its `focused` state when already focused.
    fn focus_numeric_input_selected(
        &mut self,
        descriptor: &'static SettingDescriptor,
        numeric: NumericSettingChoice,
        tx: &mut Tx,
    ) {
        let fallback =
            self.settings
                .displayed_numeric_text(descriptor, numeric, self.model.settings());
        let draft = self.settings.numeric_draft_mut(descriptor.key, &fallback);
        draft.anchor = 0;
        draft.focus = draft.text.len();
        tx.focus_when_shown(row_numeric_input_key(descriptor.key), true);
    }

    /// Switches a hybrid named + numeric Setting onto its numeric segment: if leaving a named choice, immediately
    /// commits `numeric.seed(settings)`, then focuses the inline numeric input with its text selected.
    fn activate_hybrid_numeric(
        &mut self,
        context: RowContext,
        descriptor: &'static SettingDescriptor,
        numeric: NumericSettingChoice,
        tx: &mut Tx,
    ) {
        self.settings.select_row_for_context(context);
        if self
            .settings
            .displayed_hybrid_segment(descriptor, self.model.settings())
            != HybridSegment::Numeric
        {
            let seed = numeric.seed(self.model.settings());
            let value = numeric
                .parse(&seed)
                .expect("schema numeric seed parses as a valid value");
            let mutation = numeric
                .accept(&seed)
                .expect("schema numeric seed builds a valid mutation");
            self.apply_descriptor_numeric_mutation(descriptor, mutation, value);
            self.settings.numeric_drafts.remove(descriptor.key);
        }
        self.focus_numeric_input_selected(descriptor, numeric, tx);
    }

    /// Validates and commits the active inline numeric draft for `descriptor` (on `Enter` or blur). Valid changed
    /// values commit immediately; invalid drafts remain visible with the schema's validation error announced
    /// assertively until fixed or reverted.
    fn commit_numeric_draft(
        &mut self,
        descriptor: &'static SettingDescriptor,
        numeric: NumericSettingChoice,
        announce_repeat_error: bool,
        tx: &mut Tx,
    ) {
        let Some((raw, still_focused)) = self
            .settings
            .numeric_drafts
            .get(descriptor.key)
            .map(|edit| (edit.text.clone(), edit.focused))
        else {
            return;
        };
        let trimmed = raw.trim();
        match numeric.parse(trimmed) {
            Ok(value) => {
                let mutation = numeric
                    .accept(trimmed)
                    .expect("parsed numeric value accepts");
                let displayed = self
                    .settings
                    .displayed_mutation(descriptor, self.model.settings());
                self.settings.errors.remove(descriptor.key);
                let canonical = value.to_string();
                if still_focused {
                    if let Some(edit) = self.settings.numeric_drafts.get_mut(descriptor.key) {
                        crate::pickers::sync_edit(edit, &canonical);
                    }
                } else {
                    self.settings.numeric_drafts.remove(descriptor.key);
                }
                if mutation != displayed {
                    self.apply_descriptor_numeric_mutation(descriptor, mutation, value);
                }
            }
            Err(err) => {
                let prev = self.settings.errors.insert(descriptor.key, err.to_owned());
                if announce_repeat_error || prev.as_deref() != Some(err) {
                    tx.announce(err, LiveRegion::Assertive);
                }
            }
        }
    }

    /// Reverts any uncommitted or invalid inline numeric draft for `setting_key`, clears its error, and returns focus
    /// to its parent Setting row (first step of 2-step `Escape`).
    fn revert_numeric_draft(&mut self, setting_key: &str, tx: &mut Tx) {
        self.settings.numeric_drafts.remove(setting_key);
        self.settings.errors.remove(setting_key);
        tx.focus(row_key(setting_key), true);
    }

    /// Steps the value of `descriptor` by `delta` (`←` / `→` or screen-reader Decrement / Increment), stopping at
    /// either end without wrapping. For `AgentSelection` rows, operates only on named choices (`←` from a pinned Model
    /// steps to the last named choice; `→` never opens a modal).
    pub(crate) fn step_descriptor_value(
        &mut self,
        descriptor: &'static SettingDescriptor,
        context: RowContext,
        delta: i32,
        tx: &mut Tx,
    ) {
        if delta == 0 {
            return;
        }
        let Some(control) = row_control(descriptor) else {
            return;
        };
        match control {
            RowControl::Switch {
                off_index,
                on_index,
                ..
            } => {
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings())
                    .unwrap_or_else(|| default_choice_index(descriptor));
                let target = if delta < 0 {
                    if current == off_index {
                        return;
                    }
                    off_index
                } else {
                    if current == on_index {
                        return;
                    }
                    on_index
                };
                self.apply_descriptor_choice(descriptor, target);
            }
            RowControl::Segments { .. } => {
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings())
                    .unwrap_or_else(|| default_choice_index(descriptor));
                let offered = self.offered_choices(descriptor);
                let at = offered.iter().position(|&index| index == current);
                if let Some(next) = step_clamped(at.unwrap_or(0), offered.len(), delta) {
                    self.apply_descriptor_choice(descriptor, offered[next]);
                }
            }
            RowControl::PureNumeric { .. }
            | RowControl::TextList { .. }
            | RowControl::Text { .. } => {}
            RowControl::HybridNumeric { named, numeric } => {
                let current = self
                    .settings
                    .displayed_hybrid_segment(descriptor, self.model.settings())
                    .index(named.len());
                let Some(next) = step_clamped(current, named.len() + 1, delta) else {
                    return;
                };
                match HybridSegment::from_index(next, named.len()) {
                    HybridSegment::Named(choice_idx) => {
                        self.apply_descriptor_choice(descriptor, choice_idx);
                    }
                    HybridSegment::Numeric => {
                        self.activate_hybrid_numeric(context, descriptor, numeric, tx);
                    }
                }
            }
            RowControl::AgentSelection { named, .. } => {
                if named.is_empty() {
                    return;
                }
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings());
                let next = if delta < 0 {
                    match current {
                        Some(idx) => step_clamped(idx, named.len(), delta),
                        None => {
                            let step = delta.unsigned_abs() as usize;
                            Some((named.len() - 1).saturating_sub(step - 1))
                        }
                    }
                } else {
                    current.and_then(|idx| step_clamped(idx, named.len(), delta))
                };
                if let Some(next) = next {
                    self.apply_descriptor_choice(descriptor, next);
                }
            }
            RowControl::OpenNamed { named, .. } => {
                let next = match self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings())
                {
                    Some(idx) => step_clamped(idx, named.len(), delta),
                    None => Some(if delta < 0 { named.len() - 1 } else { 0 }),
                };
                if let Some(next) = next {
                    self.apply_descriptor_choice(descriptor, next);
                }
            }
        }
    }

    /// Steps the value of the Setting at `row_index` in the active group by `delta` (`←` / `→` or screen-reader
    /// Decrement / Increment), stopping at either end without wrapping.
    pub(crate) fn step_setting_value(&mut self, row_index: usize, delta: i32, tx: &mut Tx) {
        let group = self.settings.group;
        let rows = group_rows(self.settings.schema, group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        let context = RowContext::Group {
            group,
            index: row_index,
            total: rows.len(),
            selected: true,
        };
        self.step_descriptor_value(descriptor, context, delta, tx);
    }

    /// Advances `descriptor` to its next value round (wrapping past the last), as `Space` and clicking a switch do.
    pub(crate) fn cycle_descriptor_value(
        &mut self,
        descriptor: &'static SettingDescriptor,
        context: RowContext,
        tx: &mut Tx,
    ) {
        let Some(control) = row_control(descriptor) else {
            return;
        };
        match control {
            RowControl::Switch {
                off_index,
                on_index,
                ..
            } => {
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings())
                    .unwrap_or_else(|| default_choice_index(descriptor));
                let target = if current == on_index {
                    off_index
                } else {
                    on_index
                };
                self.apply_descriptor_choice(descriptor, target);
            }
            RowControl::Segments { .. } => {
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings())
                    .unwrap_or_else(|| default_choice_index(descriptor));
                let offered = self.offered_choices(descriptor);
                let at = offered.iter().position(|&index| index == current);
                let next = at.map_or(0, |at| (at + 1) % offered.len());
                self.apply_descriptor_choice(descriptor, offered[next]);
            }
            RowControl::PureNumeric { .. }
            | RowControl::TextList { .. }
            | RowControl::Text { .. } => {}
            RowControl::HybridNumeric { named, numeric } => {
                let total = named.len() + 1;
                let current = self
                    .settings
                    .displayed_hybrid_segment(descriptor, self.model.settings())
                    .index(named.len());
                let next = (current + 1) % total;
                match HybridSegment::from_index(next, named.len()) {
                    HybridSegment::Named(choice_idx) => {
                        self.apply_descriptor_choice(descriptor, choice_idx);
                    }
                    HybridSegment::Numeric => {
                        self.activate_hybrid_numeric(context, descriptor, numeric, tx);
                    }
                }
            }
            RowControl::AgentSelection { named, .. } => {
                if named.is_empty() {
                    return;
                }
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings());
                let next = current.map_or(0, |idx| (idx + 1) % named.len());
                self.apply_descriptor_choice(descriptor, next);
            }
            RowControl::OpenNamed { named, .. } => {
                let current = self
                    .settings
                    .displayed_choice_index(descriptor, self.model.settings());
                let next = current.map_or(0, |idx| (idx + 1) % named.len());
                self.apply_descriptor_choice(descriptor, next);
            }
        }
    }

    /// Advances the Setting at `row_index` in the active group to its next value round (wrapping past the last), as
    /// `Space` and clicking a switch do. For `AgentSelection` rows, cycles only among named choices and never opens a
    /// modal.
    fn cycle_setting_value(&mut self, row_index: usize, tx: &mut Tx) {
        let group = self.settings.group;
        let rows = group_rows(self.settings.schema, group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        let context = RowContext::Group {
            group,
            index: row_index,
            total: rows.len(),
            selected: true,
        };
        self.cycle_descriptor_value(descriptor, context, tx);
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

    /// Removes the pin on `descriptor`, clearing any local drafts/errors and sending its reset to the Server so its
    /// built-in default resumes.
    pub(crate) fn reset_descriptor(&mut self, descriptor: &'static SettingDescriptor) {
        self.settings.list_inputs.remove(descriptor.key);
        self.settings.numeric_drafts.remove(descriptor.key);
        self.settings.text_drafts.remove(descriptor.key);
        self.send_setting_mutation(
            descriptor.key,
            descriptor.reset.clone(),
            PendingIntent::Reset,
        );
    }

    /// Optimistically applies a `TextList` mutation for `descriptor` and sends it to the Server.
    fn apply_text_list_mutation(
        &mut self,
        descriptor: &'static SettingDescriptor,
        entries: Vec<String>,
        mutation: SettingMutation,
    ) {
        self.send_setting_mutation(
            descriptor.key,
            mutation.clone(),
            PendingIntent::PinTextList { mutation, entries },
        );
    }

    /// Optimistically applies an `AgentSelection` mutation for `descriptor` and sends it to the Server.
    fn apply_agent_selection_mutation(
        &mut self,
        descriptor: &'static SettingDescriptor,
        selection: AgentSelection,
        mutation: SettingMutation,
    ) {
        self.send_setting_mutation(
            descriptor.key,
            mutation.clone(),
            PendingIntent::PinAgentSelection {
                mutation,
                selection,
            },
        );
    }

    /// Activates the focused Setting row (`Enter`): focuses the inline add `TextEdit` for `TextList` rows, focuses
    /// an active inline numeric `TextEdit` with its text selected, or opens desktop's shared `ModelPicker` in Setting
    /// mode for `AgentSelection` rows.
    fn activate_setting_row(&mut self, row_index: usize, tx: &mut Tx) {
        let group = self.settings.group;
        let rows = group_rows(self.settings.schema, group);
        let Some(&descriptor) = rows.get(row_index) else {
            return;
        };
        if text_list_choice(descriptor).is_some() {
            self.focus_text_list_input(row_index, descriptor.key, true, tx);
        } else if let Some(choice) = text_setting::text_choice(descriptor) {
            self.focus_text_input(
                row_index,
                text_setting::TextTarget { descriptor, choice },
                true,
                tx,
            );
        } else if let Some(numeric) = self
            .settings
            .row_has_active_numeric_input(descriptor, self.model.settings())
        {
            self.focus_numeric_input_selected(descriptor, numeric, tx);
        } else if let Some(choice) = agent_selection_choice(descriptor) {
            self.open_agent_selection_picker(AgentSelectionTarget {
                descriptor,
                choice,
                context: RowContext::Group {
                    group,
                    index: row_index,
                    total: rows.len(),
                    selected: true,
                },
            });
        }
    }

    /// Opens desktop's shared `ModelPicker` stacked over Settings in Setting mode for `target`, pre-focused on its
    /// currently pinned `AgentSelection` (if any).
    fn open_agent_selection_picker(&mut self, target: AgentSelectionTarget) {
        let current = self.settings.displayed_agent_selection(
            target.descriptor,
            target.choice,
            self.model.settings(),
        );
        self.settings.select_row_for_context(target.context);
        self.settings.agent_picker_target = Some(target);
        self.open_setting_model_picker(current.as_ref());
    }

    /// Receives an `AgentSelection` confirmed in Setting-mode `ModelPicker` (`Use`), commits `pin(selection)` unless
    /// unchanged and already cleanly pinned, and restores keyboard focus to the originating Setting row (scrolled into
    /// view) while leaving Settings open.
    pub(crate) fn settings_apply_agent_selection(
        &mut self,
        selection: Option<AgentSelection>,
        tx: &mut Tx,
    ) {
        let Some(target) = self.settings.agent_picker_target.take() else {
            return;
        };
        if let Some(selection) = selection {
            let mutation = (target.choice.pin)(selection.clone());
            let unchanged = self
                .settings
                .displayed_mutation(target.descriptor, self.model.settings())
                == mutation
                && self
                    .settings
                    .row_is_pinned(target.descriptor.key, &self.model)
                && !self.settings.errors.contains_key(target.descriptor.key);
            if !unchanged {
                self.apply_agent_selection_mutation(target.descriptor, selection, mutation);
            }
        }
        let key = row_key(target.descriptor.key);
        tx.focus_when_shown(key.clone(), true);
        tx.scroll_into_view_in(target.context.scroll_container_key(), key);
    }

    /// Restores keyboard focus to the originating `AgentSelection` Setting row (scrolled into view) when Setting-mode
    /// `ModelPicker` is cancelled with `Escape` or `Cancel`, leaving Settings open with zero mutation.
    pub(crate) fn settings_cancel_agent_selection(&mut self, tx: &mut Tx) {
        let Some(target) = self.settings.agent_picker_target.take() else {
            return;
        };
        let key = row_key(target.descriptor.key);
        tx.focus_when_shown(key.clone(), true);
        tx.scroll_into_view_in(target.context.scroll_container_key(), key);
    }

    /// Selects a `TextList` row and focuses its inline add `TextEdit`, scrolling it into view.
    fn focus_text_list_input(
        &mut self,
        row_index: usize,
        key: &'static str,
        show_ring: bool,
        tx: &mut Tx,
    ) {
        self.settings
            .set_selected_row(self.settings.group, row_index);
        self.settings.list_input_mut(key).focused = true;
        let input_key = row_list_input_key(key);
        tx.focus_when_shown(input_key.clone(), show_ring);
        tx.scroll_into_view_in(SETTINGS_LIST_KEY, input_key);
    }

    /// Validates `candidate` against `target.choice` and immediately commits it to `target.descriptor`, announcing
    /// additions politely and inline validation or duplicate refusals assertively.
    fn commit_text_list_addition(
        &mut self,
        target: TextListTarget,
        candidate: &str,
        after: AfterListAdd,
        tx: &mut Tx,
    ) -> bool {
        self.settings.select_row_for_context(target.context);
        let existing = self.settings.displayed_entries(
            target.descriptor,
            target.choice,
            self.model.settings(),
        );
        let entry = match validate_text_list_entry(target.choice, &existing, candidate) {
            Ok(entry) => entry,
            Err(error) => {
                self.settings
                    .errors
                    .insert(target.descriptor.key, error.clone());
                tx.announce(error, LiveRegion::Assertive);
                return false;
            }
        };
        let mut next_entries = existing;
        next_entries.push(entry.clone());
        match target.choice.accept(next_entries.clone()) {
            Ok(mutation) => {
                self.apply_text_list_mutation(target.descriptor, next_entries, mutation);
                match after {
                    AfterListAdd::KeepDraft => {}
                    AfterListAdd::ClearInput => {
                        self.settings.list_inputs.remove(target.descriptor.key);
                    }
                    AfterListAdd::ClearInputKeepFocus => {
                        let edit = self.settings.list_input_mut(target.descriptor.key);
                        edit.focused = true;
                        sync_edit(edit, "");
                    }
                }
                tx.announce(format!("Added {entry}"), LiveRegion::Polite);
                true
            }
            Err(refused) => {
                self.settings
                    .errors
                    .insert(target.descriptor.key, refused.reason.clone());
                tx.announce(refused.reason, LiveRegion::Assertive);
                false
            }
        }
    }

    /// Adds the current add-bar input to a `TextList` Setting row.
    fn add_text_list_entry_from_input(
        &mut self,
        target: TextListTarget,
        after: AfterListAdd,
        tx: &mut Tx,
    ) {
        let candidate = self.settings.list_input(target.descriptor.key).text.clone();
        self.commit_text_list_addition(target, &candidate, after, tx);
    }

    /// Removes the entry at `index` from a `TextList` Setting row, immediately committing the updated list, announcing
    /// the removal politely, and moving focus to the next `×`, else previous `×`, else the add input when empty.
    fn remove_text_list_entry(&mut self, target: TextListTarget, index: usize, tx: &mut Tx) {
        let key = target.descriptor.key;
        let keyboard = tx
            .focused()
            .is_some_and(|focused| focused == row_list_remove_key(key, index));
        self.settings.select_row_for_context(target.context);
        let mut entries = self.settings.displayed_entries(
            target.descriptor,
            target.choice,
            self.model.settings(),
        );
        if index >= entries.len() {
            return;
        }
        let removed = entries.remove(index);
        match target.choice.accept(entries.clone()) {
            Ok(mutation) => {
                let remaining = entries.len();
                self.apply_text_list_mutation(target.descriptor, entries, mutation);
                tx.announce(format!("Removed {removed}"), LiveRegion::Polite);
                let next_focus = if remaining == 0 {
                    self.settings.list_input_mut(key).focused = true;
                    row_list_input_key(key)
                } else if index < remaining {
                    row_list_remove_key(key, index)
                } else {
                    row_list_remove_key(key, remaining - 1)
                };
                tx.focus_when_shown(next_focus.clone(), keyboard);
                tx.scroll_into_view_in(target.context.scroll_container_key(), next_focus);
            }
            Err(refused) => {
                self.settings.errors.insert(key, refused.reason.clone());
                tx.announce(refused.reason, LiveRegion::Assertive);
            }
        }
    }

    /// Opens the Directory Browser (`FromListEditor`) stacked above Settings for a directory-naming `TextList` Setting.
    fn open_text_list_browser(&mut self, target: TextListTarget) {
        if !target.choice.names_directories() {
            return;
        }
        self.settings.select_row_for_context(target.context);
        self.settings.list_browser_target = Some(target);
        self.open_directory_browser(DirectoryBrowserProvenance::FromListEditor);
    }

    /// Receives a directory chosen in the Directory Browser (`FromListEditor`), validates and commits it (or refuses
    /// duplicates inline), and restores focus to the row's `Browse…` button without closing Settings.
    pub(crate) fn settings_choose_list_directory(&mut self, path: PathBuf, tx: &mut Tx) {
        let Some(target) = self.settings.list_browser_target.take() else {
            return;
        };
        let spelled = path.to_string_lossy().into_owned();
        self.commit_text_list_addition(target, &spelled, AfterListAdd::KeepDraft, tx);
        let browse_key = row_list_browse_key(target.descriptor.key);
        tx.focus_when_shown(browse_key.clone(), true);
        tx.scroll_into_view_in(target.context.scroll_container_key(), browse_key);
    }

    /// Restores focus to the `Browse…` button (scrolled into view) when the Directory Browser (`FromListEditor`) is
    /// cancelled with `Escape` or `Cancel`, leaving Settings open and making no mutation.
    pub(crate) fn settings_cancel_list_directory(&mut self, tx: &mut Tx) {
        let Some(target) = self.settings.list_browser_target.take() else {
            return;
        };
        let browse_key = row_list_browse_key(target.descriptor.key);
        tx.focus_when_shown(browse_key.clone(), true);
        tx.scroll_into_view_in(target.context.scroll_container_key(), browse_key);
    }

    /// First step of 2-step `Escape` inside a `TextList` add `TextEdit`: clears any uncommitted draft and inline error
    /// and returns keyboard focus to the parent Setting row without closing Settings.
    fn escape_text_list_input(&mut self, setting_key: &str, tx: &mut Tx) {
        self.settings.list_inputs.remove(setting_key);
        self.settings.errors.remove(setting_key);
        let parent_key = row_key(setting_key);
        tx.focus(parent_key.clone(), true);
        tx.scroll_into_view_in(self.settings.active_scroll_container_key(), parent_key);
    }

    /// Handles a failed Setting save from the Server: springs the control back and announces the error.
    pub(crate) fn handle_setting_mutation_failed(&mut self, tx: &mut Tx, request_id: u64) {
        if self.settings.fail_request(request_id) {
            tx.announce(SAVE_FAILED_MESSAGE, LiveRegion::Assertive);
        }
    }

    /// Reconciles live whole-file Config Document errors when a fresh Settings snapshot lands while the sheet is open,
    /// comparing borrowed diagnostics before cloning and announcing only newly arrived structured errors assertively.
    pub(crate) fn sync_live_file_errors(&mut self, tx: &mut Tx) {
        if !self.settings.open {
            return;
        }
        let current = whole_file_errors(self.model.settings_diagnostics());
        if current.len() == self.settings.last_file_errors.len()
            && current
                .iter()
                .zip(&self.settings.last_file_errors)
                .all(|(a, b)| *a == b)
        {
            return;
        }
        let newly_arrived = multiset_diff(&current, &self.settings.last_file_errors);
        if !newly_arrived.is_empty() {
            let paths = local_workspace_paths(self);
            let formatted: Vec<String> = newly_arrived
                .into_iter()
                .map(|diagnostic| format_diagnostic(diagnostic, &paths))
                .collect();
            tx.announce(file_error_announcement(&formatted), LiveRegion::Assertive);
        }
        self.settings.last_file_errors = current.into_iter().cloned().collect();
        if self.settings.last_file_errors.is_empty() {
            self.settings.file_error_viewport_h = 0.0;
            self.settings.file_error_content_h = 0.0;
        }
    }

    /// Toggles the inline `i` metadata disclosure for `key` independently of other rows.
    pub(crate) fn toggle_setting_info(&mut self, key: impl Into<String>) {
        let key = key.into();
        if !self.settings.expanded_info.remove(&key) {
            self.settings.expanded_info.insert(key);
        }
    }

    /// Steps back from whatever the active group stands a level in: a removal asked and not confirmed, then a subview.
    /// Answers whether there was anything to step back from.
    fn step_back_in_settings(&mut self, tx: &mut Tx) -> bool {
        self.step_back_in_integrations(tx)
            || self.run_settings_command(SemanticCommandId::SettingsProviderLeave, tx)
    }

    /// Returns the currently selected Setting descriptor in the active non-Providers group, if any.
    fn selected_setting_descriptor(&self) -> Option<&'static SettingDescriptor> {
        let rows = group_rows(self.settings.schema, self.settings.group);
        let selected = self.settings.selected_row(self.settings.group);
        rows.get(selected).copied()
    }

    /// Copies a Setting's Config Document key via the desktop clipboard service and announces `"Copied <key>"` politely.
    pub(crate) fn copy_setting_key(&mut self, key: impl Into<String>, tx: &mut Tx) {
        let key = key.into();
        self.services.clipboard.copy(tx, key.clone());
        tx.announce(format!("Copied {key}"), LiveRegion::Polite);
    }
}

/// Sheet-level key preview: `Esc` runs 2-step escape out of an active `Numeric` or `TextList` input (reverting /
/// clearing its draft and returning focus to its parent row) or steps back a level / shuts the sheet; `⌘,` /
/// `Ctrl+,` shuts the sheet; `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle groups across `PANEL_GROUPS` (suppressed in
/// subviews and a Provider's removal confirmation); `Return` enters content from the category rail, activates inner controls /
/// Open rows with an active input, and otherwise does nothing; bare `Tab` / `Shift+Tab` pass through to Rune's modal
/// focus trap.
fn sheet_key_preview(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == RuneKey::Escape && bare(ev.mods) {
        if !tx.key_repeat() {
            if let Some(setting_key) = tx
                .focused()
                .and_then(|key| key.strip_prefix(ROW_LIST_INPUT_KEY_PREFIX))
                .map(str::to_owned)
            {
                window.escape_text_list_input(&setting_key, tx);
            } else if let Some(setting_key) = tx
                .focused()
                .and_then(|key| key.strip_prefix(ROW_NUMERIC_INPUT_PREFIX))
                .map(str::to_owned)
            {
                window.revert_numeric_draft(&setting_key, tx);
            } else if let Some(setting_key) = tx
                .focused()
                .and_then(|key| key.strip_prefix(text_setting::ROW_TEXT_INPUT_KEY_PREFIX))
                .map(str::to_owned)
            {
                window.revert_text_draft(&setting_key, tx);
            } else if let Some(review) =
                window.model.access_reading().entries.serving_review.clone()
            {
                window.relay_serving_command(
                    SemanticCommandId::RelayClose,
                    &review.address,
                    review.on,
                    tx,
                );
            } else if window.model.hide_relay_login() {
                tx.focus_when_shown("relay-entry-address", true);
            } else if !window.end_visible_attempt(true, tx)
                && !window.back_in_access(tx)
                && !window.step_back_in_settings(tx)
            {
                window.close_settings(tx);
            }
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
        let focused = tx.focused();
        if tx.focus_within("remote-edit-name") {
            if !tx.key_repeat() {
                window.save_remote_edit(tx);
            }
            return true;
        }
        let allow_return = tx.focus_within(SETTINGS_RAIL_KEY)
            || (is_master_detail(window.settings.group) && focused != Some(SETTINGS_CLOSE_KEY))
            || focused.is_some_and(|key| {
                key.starts_with(ROW_COPY_KEY_PREFIX)
                    || key.starts_with("remote-edit-")
                    || key.starts_with(peers::KEY_PREFIX)
                    || key.starts_with(identity::KEY_PREFIX)
                    || key.starts_with("invite-")
                    || key.starts_with("interactive-")
                    || key == serving::STOP_KEY
                    || key == serving::RETRY_KEY
                    || key.starts_with(ROW_NUMERIC_INPUT_PREFIX)
                    || key.starts_with(ROW_LIST_INPUT_KEY_PREFIX)
                    || key.starts_with(text_setting::ROW_TEXT_INPUT_KEY_PREFIX)
                    || key.starts_with(text_setting::ROW_TEXT_SAVE_KEY_PREFIX)
                    || key.starts_with(ROW_LIST_REMOVE_KEY_PREFIX)
                    || key.starts_with(ROW_LIST_ADD_KEY_PREFIX)
                    || key.starts_with(ROW_LIST_BROWSE_KEY_PREFIX)
                    || key.starts_with(ROW_AGENT_CHANGE_KEY_PREFIX)
                    || (key.starts_with(ROW_KEY_PREFIX)
                        && window.selected_setting_descriptor().is_some_and(|d| {
                            text_list_choice(d).is_some()
                                || text_setting::text_choice(d).is_some()
                                || agent_selection_choice(d).is_some()
                                || window
                                    .settings
                                    .row_has_active_numeric_input(d, window.model.settings())
                                    .is_some()
                        }))
            });
        if allow_return {
            return false;
        }
        // Return does nothing on the close button, non-Providers Fixed rows, or Open rows without an active input
        // (spec E12).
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

/// List-level key handler, active only while a Setting row inside the list holds focus (not while the close button,
/// category rail, an inner numeric `TextEdit`, or an expanded disclosure `Copy` button holds focus).
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !tx
        .focused()
        .is_some_and(|key| key.starts_with(ROW_KEY_PREFIX))
    {
        return false;
    }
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
    if matches_chord(window.platform, ev, DETAILS_TOGGLE_CHORD) {
        if !tx.key_repeat() {
            let _ = window.run_settings_command(SemanticCommandId::SettingsRowDetailsToggle, tx);
        }
        return true;
    }
    if !bare(ev.mods) {
        return false;
    }
    match &ev.key {
        RuneKey::Left => {
            window.step_setting_value(selected, -1, tx);
            true
        }
        RuneKey::Right => {
            window.step_setting_value(selected, 1, tx);
            true
        }
        RuneKey::Text(text) if text == " " => {
            if !tx.key_repeat() {
                window.cycle_setting_value(selected, tx);
            }
            true
        }
        RuneKey::Enter => {
            if !tx.key_repeat() {
                window.activate_setting_row(selected, tx);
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

/// Key handler for a `TextList` add-bar `TextEdit`: bare `Enter` validates and commits the candidate entry; all
/// typing, arrows, `Home`/`End`, `Space`, bare `i`, and `⌘D`/`Ctrl+D` stay inside the field (2-step `Escape` is
/// handled in [`sheet_key_preview`]).
fn text_list_input_key(
    window: &mut Window,
    target: TextListTarget,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ev.key == RuneKey::Enter && bare(ev.mods) {
        if !tx.key_repeat() {
            window.add_text_list_entry_from_input(target, AfterListAdd::ClearInputKeepFocus, tx);
        }
        return true;
    }
    false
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
    let mut close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .build(kit)
        .key(SETTINGS_CLOSE_KEY)
        .size(22.0, 22.0)
        .help(tooltip_with_chord("Close", &esc_hint))
        .shortcut_hint(esc_hint)
        .on_press(Window::close_settings)
        // Keep the sheet's Close button in Tab order even when macOS Keyboard Navigation is off.
        .on_key(|_: &mut Window, _, _| false);
    if !is_master_detail(window.settings.group) {
        close_button = close_button.tab_index(MAIN_TAB_INDEX);
    }

    let in_subview = window.in_settings_subview();
    let integrations_sheet = window
        .model
        .integrations()
        .sheet()
        .filter(|_| window.in_integrations_subview());
    let header = match integrations_sheet {
        Some(sheet) => integrations::sheets::breadcrumb(sheet, kit, close_button),
        None if in_subview => providers::breadcrumb(window, kit, close_button),
        None => header(kit, close_button),
    };

    let wide = sheet_width >= RAIL_BREAKPOINT;
    let stacked = sheet_width < STACK_THRESHOLD;
    let inner_height = (sheet_height - HEADER_HEIGHT - 2.0).max(0.0);
    let content_height = if in_subview || wide {
        inner_height
    } else {
        (inner_height - PILL_STRIP_HEIGHT).max(0.0)
    };

    let local_paths = local_workspace_paths(window);
    let file_errors = format_whole_file_errors(window.model.settings_diagnostics(), &local_paths);

    let content = if is_master_detail(window.settings.group) {
        // Only Providers has a footer of its own: what Integrations checks, it checks a host at a time.
        let on_providers = window.settings.group == SettingGroup::Providers;
        let footer_height = if on_providers { FOOTER_HEIGHT } else { 0.0 };
        let banner_reserve = if !file_errors.is_empty() {
            let estimated = PROVIDERS_FILE_ERROR_BANNER_BASE
                + file_errors.len() as f32 * PROVIDERS_FILE_ERROR_LINE_HEIGHT;
            let desired = window.settings.file_error_content_h.max(estimated);
            let max_banner = (content_height * 0.35).min(PROVIDERS_FILE_ERROR_BANNER_MAX);
            // Prefer keeping `PROVIDERS_BODY_MIN_HEIGHT` above the footer (drawn by `providers::footer` in Detail
            // and by `manual::body` inside the ManualForm subview), falling back to the 44 pt banner floor in very
            // short viewports so active config errors never disappear.
            let target_cap = (content_height - footer_height - PROVIDERS_BODY_MIN_HEIGHT)
                .max(PROVIDERS_FILE_ERROR_BANNER_MIN)
                .min(max_banner);
            desired.min(target_cap)
        } else {
            0.0
        };
        let pane_height = (content_height - banner_reserve).max(0.0);
        let geometry = split::Geometry {
            body_height: (pane_height - footer_height).max(0.0),
            narrow: sheet_width < split::TWO_COLUMN_FLOOR,
        };
        let mut pane = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(content_height)
            .min_h(0.0);
        if !file_errors.is_empty() {
            pane = pane.child(whole_file_error_banner_pane(
                window,
                &file_errors,
                BannerPaneSizing::Fixed(banner_reserve),
                false,
                kit,
            ));
        }
        if on_providers {
            pane = pane.child(providers::body(window, kit, geometry));
            if !in_subview {
                pane = pane.child(providers::footer(window, kit));
            }
            pane
        } else {
            pane.child(integrations::body(window, kit, geometry))
        }
    } else {
        group_content(
            window,
            content_height,
            stacked,
            &file_errors,
            &local_paths,
            kit,
        )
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
    peers::removal::view(window, kit, layer);
    identity::confirmation_view(window, kit, layer);
    switch::view(window, kit, layer);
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

/// The header a group's subview stands under: what steps back to the group, named `back`, then where the subview
/// stands in it, `within` one thing there where it is of one, and its title.
fn breadcrumb_header(
    (back, leave): (&str, impl Fn(&mut Window, &mut Tx) + 'static),
    within: Option<String>,
    title: &str,
    close: El,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);
    let slash = || text("/").font(kit.ty.small).color(c.text_faint);
    let mut crumbs = row()
        .key(SETTINGS_HEADER_KEY)
        .w_full()
        .h(HEADER_HEIGHT)
        .px(16.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            Button::new(format!("← {back}"))
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(leave)
                .build(kit)
                .key(SETTINGS_BACK_KEY),
        )
        .child(slash());
    if let Some(within) = within {
        crumbs = crumbs
            .child(
                text(within)
                    .key(SETTINGS_WITHIN_KEY)
                    .font(title_font)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0),
            )
            .child(slash());
    }
    crumbs
        .child(
            text(title.to_owned())
                .key(SETTINGS_TITLE_KEY)
                .font(title_font)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .child(el().grow(1.0))
        .child(close)
}

/// Summary of pinned Settings and per-key diagnostics in `group` for desktop, reconciled with optimistic in-flight
/// edits.
fn rail_group_summary(
    window: &Window,
    group: SettingGroup,
) -> shaman_client_model::settings::GroupBadgeSummary {
    let pinned_keys = window.settings.effective_pinned_keys(&window.model);
    let mut summary = group_badge_summary(
        window.settings.schema,
        group,
        ClientKind::Desktop,
        pinned_keys.iter().map(Cow::as_ref),
        window.model.settings_diagnostics(),
    );
    if window.settings.notification_permission.warns_group(group)
        && summary.diagnostic != Some(SettingsDiagnosticSeverity::Error)
    {
        summary.diagnostic = Some(SettingsDiagnosticSeverity::Warning);
    }
    summary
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
    let summary = rail_group_summary(window, group);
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

    let mut desc_parts = Vec::new();
    if summary.pinned_count > 0 {
        desc_parts.push(format!("{} pinned", summary.pinned_count));
    }
    if let Some(severity) = summary.diagnostic {
        desc_parts.push(
            match severity {
                SettingsDiagnosticSeverity::Error => "has config error",
                SettingsDiagnosticSeverity::Warning => "has warning",
                SettingsDiagnosticSeverity::AtNextStart => "takes effect at next start",
            }
            .to_owned(),
        );
    }

    let mut item = row()
        .key(nav_key(group))
        .role("tab")
        .label(group.label())
        .position_in_set(idx + 1, PANEL_GROUPS.len())
        .focusable(true)
        .focus_selected(selected)
        .on_focus_change(move |window: &mut Window, focused: bool, tx: &mut Tx| {
            if focused {
                window.select_settings_group_from_rail(group, tx);
            }
        })
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.show_settings_group(group, false, tx);
        })
        // Keep the roving category rail/pill tab stop in Tab order even when macOS Keyboard Navigation is off.
        .on_key(|_: &mut Window, _, _| false)
        .center_y()
        .cursor(Cursor::Pointer)
        .hover_fill(c.hover)
        .child(label);
    if !is_master_detail(window.settings.group) {
        item = item.tab_index(MAIN_TAB_INDEX);
    }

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
    if !desc_parts.is_empty() {
        item = item.description(desc_parts.join(", "));
    }

    if summary.diagnostic.is_some() || summary.pinned_count > 0 {
        let mut badges = row().center_y().gap(5.0).a11y_hidden();
        if let Some(severity) = summary.diagnostic {
            let tone = crate::theme::diagnostic_tone(kit, severity);
            badges = badges.child(
                el().key(nav_dot_key(group))
                    .size(6.0, 6.0)
                    .radius(3.0)
                    .fill(tone.icon),
            );
        }
        if summary.pinned_count > 0 {
            badges = badges.child(
                text(summary.pinned_count.to_string())
                    .key(nav_count_key(group))
                    .font(kit.ty.small)
                    .color(c.text_faint),
            );
        }
        item = item.child(badges);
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

/// Vertical sizing rule for the scrollable whole-file Config Document error banner pane above the active group body.
enum BannerPaneSizing {
    /// Fixed reserved height above the Providers split pane.
    Fixed(f32),
    /// Bounded max height above a scrollable non-Providers group pane.
    Max(f32),
}

/// Bounded scrollable wrapper holding the whole-file Config Document error alert banner above the active group's
/// scroll body (`#1015 §4.1`). Measures actual laid-out viewport and wrapped content heights via `on_layout_tx` so
/// it joins keyboard Tab order only when its content actually overflows — preserving `#1015 §8.2` Tab order when it
/// fits while guaranteeing keyboard scrolling for both many errors and single long wrapped messages.
fn whole_file_error_banner_pane(
    window: &Window,
    errors: &[String],
    sizing: BannerPaneSizing,
    in_main_tab_order: bool,
    kit: &Kit,
) -> El {
    let overflowing = window.settings.file_error_banner_overflowing();
    let mut pane = col()
        .key(SETTINGS_FILE_ERRORS_SCROLL_KEY)
        .role("region")
        .label(FILE_ERROR_HEADING)
        .w_full()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_layout_tx(|window: &mut Window, [_, _, _, h], tx: &mut Tx| {
            let was = window.settings.file_error_banner_overflowing();
            window.settings.file_error_viewport_h = h;
            if window.settings.file_error_banner_overflowing() == was {
                tx.live_only();
            }
        });
    pane = match sizing {
        BannerPaneSizing::Fixed(height) => pane.h(height),
        BannerPaneSizing::Max(max_height) => pane.shrink().max_h(max_height),
    };
    if overflowing {
        pane = pane
            .focusable(true)
            // Owning its keyboard keeps an overflowing banner scroll pane reachable via Tab (and scrollable via
            // Up/Down/PageUp/PageDown/Home/End/Space) even when macOS Keyboard Navigation is off.
            .on_key(|_: &mut Window, _, _| false);
        if in_main_tab_order {
            pane = pane.tab_index(MAIN_TAB_INDEX);
        }
    }
    let inner = col()
        .w_full()
        .px(12.0)
        .pt(10.0)
        .pb(4.0)
        .on_layout_tx(|window: &mut Window, [_, _, _, h], tx: &mut Tx| {
            let was = window.settings.file_error_banner_overflowing();
            let prev = window.settings.file_error_content_h;
            window.settings.file_error_content_h = h;
            let resized_split = is_master_detail(window.settings.group) && (prev - h).abs() > 0.5;
            if !resized_split && window.settings.file_error_banner_overflowing() == was {
                tx.live_only();
            }
        })
        .child(whole_file_error_banner(errors, kit));
    pane.child(inner)
}

/// Error-toned alert banner listing every whole-file Config Document parse/load error while it persists.
///
/// Live announcements are driven exclusively through `tx.announce` (`LiveRegion::Polite` on open,
/// `LiveRegion::Assertive` on newly arrived structured errors), so the visible `role("alert")` banner explicitly sets
/// `LiveRegion::Off` to prevent duplicate announcements or re-announcements on partial repair / path re-abbreviation.
fn whole_file_error_banner(errors: &[String], kit: &Kit) -> El {
    let c = &kit.c;
    let mut lines = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(FILE_ERROR_HEADING)
            .font(kit.ty.small_medium)
            .color(c.danger.fg),
    );
    for (index, line) in errors.iter().enumerate() {
        lines = lines.child(
            text(line.clone())
                .key(file_error_key(index))
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap_anywhere(),
        );
    }
    row()
        .key(SETTINGS_FILE_ERRORS_KEY)
        .role("alert")
        .label(FILE_ERROR_HEADING)
        .description(errors.join("; "))
        .live_region(LiveRegion::Off)
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(10.0)
        .radius(8.0)
        .fill(c.danger.bg)
        .border(1.0, c.danger.border)
        .child(lines)
}

/// Renders the scrollable content pane for any non-Providers group, headed by the whole-file error banner when active.
fn group_content(
    window: &Window,
    content_height: f32,
    stacked: bool,
    file_errors: &[String],
    paths: &WorkspacePaths,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let group = window.settings.group;
    let rows = group_rows(window.settings.schema, group);
    let has_update_card =
        group == SettingGroup::General && software_update_mode_in(window.settings.schema).is_some();

    #[cfg(any(debug_assertions, test))]
    let stick_bottom = window.settings.preview_scroll_bottom;
    #[cfg(not(any(debug_assertions, test)))]
    let stick_bottom = false;

    let heading = text(if group == SettingGroup::RemoteAccess {
        format!(
            "{} · {}",
            group.label(),
            shaman_client_model::settings::local_machine_label(window.model.settings())
        )
    } else {
        group.label().to_owned()
    })
    .key(group_key(group))
    .role("heading")
    .level(2)
    .font(TextStyle {
        size: 16.0,
        line_height: 22.0,
        ..kit.ty.ui_medium
    })
    .color(c.text_base);
    let heading = if group == SettingGroup::RemoteAccess
        && window.platform == crate::platform::Platform::Windows
    {
        row()
            .key("settings-wsl-header")
            .w_full()
            .center_y()
            .wrap()
            .gap(8.0)
            .child(heading.grow(1.0).min_w(0.0).wrap())
            .child(
                Button::new(window.model.wsl().entry_label())
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|window: &mut Window, tx: &mut Tx| {
                        window.run_command(SemanticCommandId::WslOpen, tx);
                    })
                    .build(kit)
                    .key(WSL_KEY)
                    .label("Set up or manage WSL distributions"),
            )
    } else {
        heading
    };

    let mut scroll = col()
        .key(SETTINGS_LIST_KEY)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom })
        .child(heading.px(20.0).pt(14.0).pb(4.0));

    if has_update_card {
        scroll = scroll.child(
            col()
                .w_full()
                .px(12.0)
                .pt(4.0)
                .child(crate::update::card::summary_view(window, kit)),
        );
    }

    // A single-frame scene cannot wait for a post-layout scroll.
    #[cfg(any(debug_assertions, test))]
    let preview_editor =
        group == SettingGroup::RemoteAccess && window.settings.peers.preview_editor;
    #[cfg(not(any(debug_assertions, test)))]
    let preview_editor = false;
    #[cfg(any(debug_assertions, test))]
    let preview_serving = group == SettingGroup::RemoteAccess && window.settings.preview_serving;
    #[cfg(not(any(debug_assertions, test)))]
    let preview_serving = false;
    if preview_serving {
        scroll = scroll.child(serving::summary_section(window, stacked, kit));
    }
    if preview_editor {
        scroll = scroll.child(peers::section(window, stacked, kit));
    } else {
        scroll = scroll.child(group_rows_view(
            window,
            group,
            &rows,
            has_update_card,
            stacked,
            paths,
            kit,
        ));
        if group == SettingGroup::RemoteAccess {
            if !preview_serving {
                scroll = scroll.child(serving::summary_section(window, stacked, kit));
            }
            scroll = scroll
                .child(identity::section(window, stacked, kit))
                .child(relays::section(window, kit))
                .child(peers::section(window, stacked, kit))
                .child(fleet_sharing::section(window, stacked, kit));
        }
    }
    let mut pane = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(content_height)
        .min_h(0.0);
    if !file_errors.is_empty() {
        let banner_max_h = (content_height * 0.35).clamp(
            PROVIDERS_FILE_ERROR_BANNER_MIN,
            PROVIDERS_FILE_ERROR_BANNER_MAX,
        );
        pane = pane.child(whole_file_error_banner_pane(
            window,
            file_errors,
            BannerPaneSizing::Max(banner_max_h),
            true,
            kit,
        ));
    }
    pane.child(scroll)
}

/// Renders the active non-Providers group's rows inside a single roving `listbox` `focus_group`.
fn group_rows_view(
    window: &Window,
    group: SettingGroup,
    rows: &[&'static SettingDescriptor],
    has_update_card: bool,
    stacked: bool,
    paths: &WorkspacePaths,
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
            context: RowContext::Group {
                group,
                index: row_idx,
                total: total_rows,
                selected: row_idx == selected,
            },
            stacked,
        };
        let row_el = setting_row(window, descriptor, placement, paths, kit);
        if has_update_card && row_idx == 0 {
            rows_col = rows_col.child(crate::update::card::mode_slot(row_el, kit));
        } else {
            rows_col = rows_col.child(row_el);
        }
    }
    rows_col
}

/// Where a shared [`setting_row`] stands: inside a non-Providers group's roving `listbox` or inside a Provider's
/// detail pane (`providers::other_settings`).
#[derive(Clone, Copy)]
pub(crate) enum RowContext {
    Group {
        group: SettingGroup,
        index: usize,
        total: usize,
        selected: bool,
    },
    ProviderDetail {
        index: usize,
        total: usize,
    },
}

impl RowContext {
    fn scroll_container_key(self) -> &'static str {
        match self {
            Self::Group { .. } => SETTINGS_LIST_KEY,
            Self::ProviderDetail { .. } => providers::DETAIL_KEY,
        }
    }
}

/// Position and layout context for a Setting row.
#[derive(Clone, Copy)]
pub(crate) struct RowPlacement {
    pub(crate) context: RowContext,
    pub(crate) stacked: bool,
}

impl RowPlacement {
    fn index(self) -> usize {
        match self.context {
            RowContext::Group { index, .. } | RowContext::ProviderDetail { index, .. } => index,
        }
    }

    fn total(self) -> usize {
        match self.context {
            RowContext::Group { total, .. } | RowContext::ProviderDetail { total, .. } => total,
        }
    }

    fn is_group_selected(self) -> bool {
        matches!(self.context, RowContext::Group { selected: true, .. })
    }

    fn inner_controls_active(self) -> bool {
        matches!(
            self.context,
            RowContext::Group { selected: true, .. } | RowContext::ProviderDetail { .. }
        )
    }
}

fn focus_row_for_context(
    window: &mut Window,
    context: RowContext,
    descriptor: &'static SettingDescriptor,
    tx: &mut Tx,
) {
    match context {
        RowContext::Group { index, .. } => window.focus_setting_row(index, false, tx),
        RowContext::ProviderDetail { .. } => {
            let key = row_key(descriptor.key);
            tx.focus(key.clone(), false);
            tx.scroll_into_view_in(providers::DETAIL_KEY, key);
        }
    }
}

/// Row-local keyboard handler for Setting rows rendered inside the Providers detail pane (`other_settings`).
fn provider_detail_row_key(
    descriptor: &'static SettingDescriptor,
    context: RowContext,
    window: &mut Window,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if tx
        .focused()
        .is_some_and(|key| key != row_key(descriptor.key))
    {
        return false;
    }
    if matches_chord(window.platform, ev, Chord::primary('d')) {
        if !tx.key_repeat() {
            window.reset_descriptor(descriptor);
        }
        return true;
    }
    if matches_chord(window.platform, ev, DETAILS_TOGGLE_CHORD) {
        if !tx.key_repeat() {
            let _ = window.run_settings_row_command(
                SemanticCommandId::SettingsRowDetailsToggle,
                descriptor.key,
                tx,
            );
        }
        return true;
    }
    if !bare(ev.mods) {
        return false;
    }
    match &ev.key {
        RuneKey::Enter => {
            if !tx.key_repeat() {
                if text_list_choice(descriptor).is_some() {
                    window.settings.list_input_mut(descriptor.key).focused = true;
                    let input_key = row_list_input_key(descriptor.key);
                    tx.focus_when_shown(input_key.clone(), true);
                    tx.scroll_into_view_in(providers::DETAIL_KEY, input_key);
                    return true;
                }
                if let Some(numeric) = window
                    .settings
                    .row_has_active_numeric_input(descriptor, window.model.settings())
                {
                    window.focus_numeric_input_selected(descriptor, numeric, tx);
                    return true;
                }
                if let Some(choice) = agent_selection_choice(descriptor) {
                    window.open_agent_selection_picker(AgentSelectionTarget {
                        descriptor,
                        choice,
                        context,
                    });
                    return true;
                }
            }
            false
        }
        RuneKey::Left => {
            window.step_descriptor_value(descriptor, context, -1, tx);
            true
        }
        RuneKey::Right => {
            window.step_descriptor_value(descriptor, context, 1, tx);
            true
        }
        RuneKey::Text(text) if text == " " => {
            if !tx.key_repeat() {
                window.cycle_descriptor_value(descriptor, context, tx);
            }
            true
        }
        _ => false,
    }
}

/// Inert pointer target rendering a pinned Setting row's `Reset` ghost button (keyboard reset uses `⌘D` / `Ctrl+D` on
/// the focused row). Preserves focus on press and resets before focusing the row so clicking `Reset` while focused in
/// an invalid numeric draft clears the draft/error before blur fires.
fn reset_button(descriptor: &'static SettingDescriptor, context: RowContext, kit: &Kit) -> El {
    el().key(row_reset_key(descriptor.key))
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .a11y_hidden()
        .on_background_press(move |window: &mut Window, tx: &mut Tx| {
            window.reset_descriptor(descriptor);
            focus_row_for_context(window, context, descriptor, tx);
        })
        .child(
            Button::new("Reset")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .build(kit)
                .inert(),
        )
}

/// Gates an inner button of an Open Setting row (`×`, `Add`, `Browse…`) so it participates in Tab order (even when
/// macOS Keyboard Navigation is off) and activates on `Return` only while its parent row is active, staying out of
/// the Tab cycle otherwise while remaining pointer-clickable.
fn row_inner_button(button: El, context: RowContext) -> El {
    match context {
        RowContext::Group { selected: true, .. } => button
            .tab_index(ROW_INNER_TAB_INDEX)
            .press_on_return()
            .on_key(|_: &mut Window, _, _| false),
        RowContext::Group {
            selected: false, ..
        } => button.focusable(false),
        RowContext::ProviderDetail { .. } => button
            .press_on_return()
            .on_key(|_: &mut Window, _, _| false),
    }
}

/// Draws the inline entry rows and add bar for a `TextList` Open Setting directly under its row header, matching
/// desktop Onboarding's Workspace roots visual grammar.
///
/// Inner controls (`×`, add input, `Add`, `Browse…`) are focusable Tab stops only when their row is active
/// (`ROW_INNER_TAB_INDEX` inside a selected group row); unselected group rows keep them out of the Tab cycle and
/// hidden from the accessibility tree while still allowing pointer clicks to select the row and act directly.
fn text_list_controls(
    window: &Window,
    target: TextListTarget,
    placement: RowPlacement,
    entries: &[String],
    has_error: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let key = target.descriptor.key;
    let inner_active = placement.inner_controls_active();
    let names_directories = target.choice.names_directories();
    let mut wrap = col().key(row_control_key(key)).w_full().gap(6.0);

    for (entry_idx, entry) in entries.iter().enumerate() {
        let remove_btn = row_inner_button(
            IconButton::new(kit.glyph.close)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label(format!("Remove {entry}"))
                .on_press(move |window: &mut Window, tx: &mut Tx| {
                    window.remove_text_list_entry(target, entry_idx, tx);
                })
                .build(kit)
                .key(row_list_remove_key(key, entry_idx)),
            placement.context,
        );

        let mut entry_row = row()
            .key(row_list_entry_key(key, entry_idx))
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(8.0)
            .fill(c.bg_base)
            .border(1.0, c.border_base);
        if names_directories {
            entry_row = entry_row
                .child(icons::glyph(shaman_icons::FOLDER, 14.0, c.icon_muted).a11y_hidden());
        }
        entry_row = entry_row
            .child(
                text(entry.clone())
                    .font(kit.ty.mono)
                    .color(c.text_base)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(remove_btn);
        wrap = wrap.child(entry_row);
    }

    let placeholder = sentence_case(target.choice.placeholder());
    let mut input_field = text_input(window.settings.list_input(key), kit.ty.mono)
        .key(row_list_input_key(key))
        .label(target.choice.label())
        .placeholder(placeholder, c.text_faint)
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .on_edit(move |w: &mut Window| w.settings.list_input_mut(key))
        .on_input_change(move |w: &mut Window, _| {
            w.settings.errors.remove(key);
        })
        .on_input_key(move |w: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            text_list_input_key(w, target, ev, tx)
        });
    input_field = match placement.context {
        RowContext::Group {
            group,
            index,
            selected: true,
            ..
        } => input_field.tab_index(ROW_INNER_TAB_INDEX).on_focus_change(
            move |w: &mut Window, focused: bool, _| {
                if focused {
                    w.settings.set_selected_row(group, index);
                }
            },
        ),
        RowContext::Group {
            selected: false, ..
        } => input_field.inert(),
        RowContext::ProviderDetail { .. } => input_field,
    };

    let input_border = if has_error {
        c.danger.border
    } else {
        c.border_base
    };
    let mut input_box = row()
        .grow(1.0)
        .min_w(0.0)
        .px(10.0)
        .py(6.0)
        .radius(8.0)
        .fill(c.bg_base)
        .border(1.0, input_border)
        .child(input_field);
    if !inner_active {
        let row_idx = placement.index();
        input_box = input_box.cursor(Cursor::Text).on_background_press(
            move |w: &mut Window, tx: &mut Tx| {
                w.focus_text_list_input(row_idx, key, false, tx);
            },
        );
    }

    let add_btn = row_inner_button(
        Button::new("Add")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window, tx: &mut Tx| {
                w.add_text_list_entry_from_input(target, AfterListAdd::ClearInput, tx);
            })
            .build(kit)
            .key(row_list_add_key(key)),
        placement.context,
    );

    let browse_btn = names_directories.then(|| {
        row_inner_button(
            Button::new("Browse…")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |w: &mut Window| {
                    w.open_text_list_browser(target);
                })
                .build(kit)
                .key(row_list_browse_key(key)),
            placement.context,
        )
    });

    let add_bar = if placement.stacked {
        let mut actions = row().gap(6.0).center_y().child(add_btn);
        if let Some(browse) = browse_btn {
            actions = actions.child(browse);
        }
        col()
            .w_full()
            .gap(6.0)
            .child(input_box.w_full())
            .child(actions)
    } else {
        let mut bar = row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(input_box)
            .child(add_btn);
        if let Some(browse) = browse_btn {
            bar = bar.child(browse);
        }
        bar
    };

    wrap = wrap.child(add_bar);
    if !inner_active {
        wrap = wrap.a11y_hidden();
    }
    wrap
}

/// Builds a pointer-only segmented control track using `SegmentedMetrics` (avoiding inner `focus_group` Tab stops so
/// the settings listbox stays one roving Tab stop per spec E12).
///
/// Workaround over Rune at rev `07bf8c5`: `rune_kit::SegmentedControl` hard-codes `.focus_group()` and
/// `.focusable(true)` segments with `.on_press(...)` and fixed `"segment{i}"` keys. This goes away once
/// `SegmentedControl` supports non-focusable pointer-only segments with caller-scoped keys.
fn segmented_track(
    setting_key: &'static str,
    labels: Vec<String>,
    selected: Option<usize>,
    preserve_focus: bool,
    on_pick: impl Fn(&mut Window, usize, &mut Tx) + Copy + 'static,
    kit: &Kit,
) -> El {
    let c = &kit.c;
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
        .equal_columns(labels.len().max(1))
        .h(m.height)
        .center_y()
        .radius(m.radius)
        .fill(c.layer_01)
        .padding(m.inset)
        .gap(m.gap)
        .a11y_hidden()
        .box_shadow(rune::Shadow {
            spread: 0.5,
            color: c.border_base,
            ..Default::default()
        });
    if let Some(sel) = selected {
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
    for (seg_idx, label_text) in labels.into_iter().enumerate() {
        let on = selected == Some(seg_idx);
        let ink = if on { c.text_base } else { c.text_muted };
        let label = text(label_text).font(font).color(ink).truncate();
        let mut seg = row()
            .key(row_segment_key(setting_key, seg_idx))
            .grid_cell(seg_idx)
            .grow(1.0)
            .shrink()
            .h(inner_h)
            .px(m.padding_x)
            .center()
            .radius(inner_r)
            .cursor(Cursor::Pointer)
            .preserve_focus_on_press(preserve_focus)
            .on_background_press(move |window: &mut Window, tx: &mut Tx| {
                on_pick(window, seg_idx, tx);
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

/// Renders an inline monospace numeric `TextEdit` beside its muted live formatted preview (when `preview()` returns
/// `Some`). Focusable in the Tab cycle only when its parent row is active (`ROW_INNER_TAB_INDEX` inside a selected
/// group row); unselected group rows use `tab_index(-1)` so they stay out of Tab order while still accepting pointer
/// clicks.
fn numeric_field(
    window: &Window,
    descriptor: &'static SettingDescriptor,
    numeric: NumericSettingChoice,
    placement: RowPlacement,
    kit: &Kit,
) -> El {
    let inner_active = placement.inner_controls_active();
    let context = placement.context;
    let c = &kit.c;
    let key = descriptor.key;
    let error = window.settings.errors.get(key).map(String::as_str);
    let displayed_text =
        window
            .settings
            .displayed_numeric_text(descriptor, numeric, window.model.settings());
    let fallback_edit;
    let edit = match window.settings.numeric_drafts.get(key) {
        Some(draft) => draft,
        None => {
            fallback_edit = TextEdit::new(&displayed_text);
            &fallback_edit
        }
    };
    let preview = numeric.preview(edit.text.trim());
    let has_error = error.is_some();
    let field_border = if has_error {
        c.danger.fg
    } else if edit.focused {
        c.border_focus
    } else {
        c.border_base
    };

    let mut input = text_input(edit, kit.ty.mono)
        .single_line()
        .key(row_numeric_input_key(key))
        .label(numeric.label())
        .placeholder(numeric.label(), c.text_faint)
        .help(numeric.label())
        .color(c.text_base)
        .caret(c.text_base, kit.selection())
        .input_mode(InputMode::Numeric)
        .invalid(has_error)
        .w_full()
        .min_w(0.0)
        .on_edit(move |window: &mut Window| {
            let fallback = window.settings.displayed_numeric_text(
                descriptor,
                numeric,
                window.model.settings(),
            );
            window.settings.numeric_draft_mut(key, &fallback)
        })
        .on_input_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == RuneKey::Enter && bare(ev.mods) {
                if !tx.key_repeat() {
                    window.commit_numeric_draft(descriptor, numeric, true, tx);
                }
                return true;
            }
            false
        })
        .on_input_change(move |window: &mut Window, _| {
            if let Some(draft) = window.settings.numeric_drafts.get(key)
                && numeric.parse(draft.text.trim()).is_ok()
            {
                window.settings.errors.remove(key);
            }
        })
        .on_focus_change(move |window: &mut Window, focused: bool, tx: &mut Tx| {
            if focused {
                if let RowContext::Group { group, index, .. } = context {
                    window.settings.set_selected_row(group, index);
                }
                let fallback = window.settings.displayed_numeric_text(
                    descriptor,
                    numeric,
                    window.model.settings(),
                );
                let draft = window.settings.numeric_draft_mut(key, &fallback);
                if tx.focus_visible() {
                    draft.anchor = 0;
                    draft.focus = draft.text.len();
                }
            } else {
                window.commit_numeric_draft(descriptor, numeric, false, tx);
            }
        })
        .on_focus_lost(move |window: &mut Window, tx: &mut Tx| {
            window.commit_numeric_draft(descriptor, numeric, false, tx);
        });
    input = match context {
        RowContext::Group { selected: true, .. } => input.tab_index(ROW_INNER_TAB_INDEX),
        RowContext::Group {
            selected: false, ..
        } => input.tab_index(-1),
        RowContext::ProviderDetail { .. } => input,
    };
    if let Some(err) = error {
        input = input.description(err);
    }

    let box_wrap = row()
        .w(NUMERIC_INPUT_WIDTH)
        .px(8.0)
        .py(5.0)
        .radius(6.0)
        .fill(c.bg_base)
        .border(1.0, field_border)
        .child(input);

    let mut cluster = row().center_y().gap(8.0).child(box_wrap);
    if let Some(preview_text) = preview {
        cluster = cluster.child(
            text(preview_text)
                .key(row_numeric_preview_key(key))
                .font(kit.ty.small)
                .color(c.text_muted)
                .a11y_hidden(),
        );
    }
    if !inner_active {
        cluster = cluster.a11y_hidden();
    }
    cluster
}

/// Formats a pinned `AgentSelection` against `Origin::Local`'s catalog readings (resolved Model display name plus
/// any explicit non-default non-user-only Model Option overrides), falling back to `provider · model` when absent
/// from the local catalog. Returns `(summary, resolved_in_catalog)`.
fn format_pinned_agent_selection(
    picker: &ModelPicker,
    selection: &AgentSelection,
) -> (String, bool) {
    if let Some(readings) = picker.setting_selection_readings(selection) {
        let summary = readings
            .into_iter()
            .filter(|r| r.part != SelectionPart::Provider)
            .map(|r| r.text)
            .collect::<Vec<_>>()
            .join(" · ");
        return (summary, true);
    }
    (
        format!("{} · {}", selection.provider, selection.model),
        false,
    )
}

/// Draws the compact pinned-model strip beneath an `AgentSelection` row's header when a Model is pinned, showing the
/// resolved Model name + non-default options summary beside a `Change…` button (focusable in Tab order only while the
/// row is active).
fn agent_selection_strip(
    window: &Window,
    target: AgentSelectionTarget,
    selection: &AgentSelection,
    summary: &str,
    resolved: bool,
    placement: RowPlacement,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let key = target.descriptor.key;
    let change_btn = row_inner_button(
        Button::new("Change…")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(move |w: &mut Window| {
                w.open_agent_selection_picker(target);
            })
            .build(kit)
            .key(row_agent_change_key(key)),
        placement.context,
    );

    let mut strip = row()
        .key(row_agent_strip_key(key))
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(c.bg_base)
        .border(1.0, c.border_base);
    if let Some(glyph) = window
        .model
        .model_picker()
        .glyph_on(&Origin::Local, &selection.provider)
    {
        strip = strip.child(icons::glyph(glyph, 13.0, c.icon_muted).a11y_hidden());
    }
    strip = strip
        .child(
            text(summary.to_owned())
                .font(if resolved { kit.ty.ui } else { kit.ty.mono })
                .color(c.text_base)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(change_btn);
    if !placement.inner_controls_active() {
        strip = strip.a11y_hidden();
    }
    strip
}

/// Draws one Setting row across Fixed and Open control families (for both non-Providers group lists and Provider
/// detail `other_settings`). Fixed rows and `Open` rows without an inline choice surface keep inner controls inert
/// and hidden from the accessibility tree; Open rows with inline editable controls (`Numeric`, `TextList`, or
/// `AgentSelection`) expose those controls in Tab order and accessibility while their row is active. Inline per-key
/// diagnostics render always
/// visible beneath the control/error area, and the optional `i` inline metadata disclosure expands stacked inside the
/// row with a Tab-reachable `Copy` button.
pub(crate) fn setting_row(
    window: &Window,
    descriptor: &'static SettingDescriptor,
    placement: RowPlacement,
    paths: &WorkspacePaths,
    kit: &Kit,
) -> El {
    let RowPlacement { context, stacked } = placement;
    let row_idx = placement.index();
    let total_rows = placement.total();
    let is_selected = placement.is_group_selected();
    let inner_active = placement.inner_controls_active();
    let c = &kit.c;
    let settings = window.model.settings();
    let control_shape = row_control(descriptor);
    let current_index = window.settings.displayed_choice_index(descriptor, settings);
    let pinned = window.settings.row_is_pinned(descriptor.key, &window.model);
    let error = window
        .settings
        .errors
        .get(descriptor.key)
        .map(String::as_str);
    let info_open = window.settings.is_info_expanded(descriptor.key);
    let mut row_diagnostics: Vec<(SettingsDiagnosticSeverity, String)> =
        diagnostics_for_keys(window.model.settings_diagnostics(), &[descriptor.key])
            .into_iter()
            .map(|diagnostic| (diagnostic.severity, format_diagnostic(diagnostic, paths)))
            .collect();
    if let Some(message) = window
        .settings
        .notification_permission
        .warning_for(descriptor, window.platform)
    {
        row_diagnostics.push((SettingsDiagnosticSeverity::Warning, message.to_owned()));
    }
    let diag_texts: Vec<&str> = row_diagnostics
        .iter()
        .map(|(_, message)| message.as_str())
        .collect();
    let value_words = match control_shape {
        Some(shape) => window.settings.row_accessible_value(
            descriptor,
            shape,
            settings,
            window.model.remotes().offers_machines(),
            window.model.model_picker(),
        ),
        None => match descriptor.values {
            SettingValues::Open { spell, .. } => format!("{}, from config", spell(settings)),
            SettingValues::Fixed(_) => String::new(),
        },
    };
    let description_words = accessible_description(descriptor, pinned, &diag_texts, info_open);

    let mut label_line = row().center_y().gap(6.0);
    if pinned {
        label_line = label_line.child(
            el().key(row_dot_key(descriptor.key))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(c.bg_accent),
        );
    }
    let info_hint = format_chord(window.platform, DETAILS_TOGGLE_CHORD);
    let mut info_button = el()
        .key(row_info_key(descriptor.key))
        .role("button")
        .label(format!("Details for {}", descriptor.label))
        .px(3.0)
        .py(2.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .hover_fill(c.hover)
        .help(tooltip_with_chord("Show setting details", &info_hint))
        .on_background_press(move |window: &mut Window, tx: &mut Tx| {
            focus_row_for_context(window, context, descriptor, tx);
            let _ = window.run_settings_row_command(
                SemanticCommandId::SettingsRowDetailsToggle,
                descriptor.key,
                tx,
            );
        })
        .child(rune::icon(&INFO_ICON, 13.0).color(if info_open {
            c.text_base
        } else {
            c.text_faint
        }));
    if info_open {
        info_button = info_button.fill(c.layer_02);
    }
    label_line = label_line
        .child(
            text(descriptor.label)
                .key(row_label_key(descriptor.key))
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(info_button);

    let text_block = col()
        .gap(2.0)
        .min_w(0.0)
        .a11y_hidden()
        .child(label_line)
        .child(
            text(descriptor.description)
                .key(row_description_key(descriptor.key))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );

    let mut item = col()
        .key(row_key(descriptor.key))
        .label(descriptor.label)
        .a11y_value(value_words)
        .description(description_words)
        .shortcut_hint(info_hint)
        .expanded(info_open)
        .position_in_set(row_idx + 1, total_rows)
        .focusable(true)
        .focus_selected(is_selected)
        .w_full()
        .px(10.0)
        .py(10.0)
        .gap(6.0)
        .radius(8.0)
        .hover_fill(c.hover);

    match context {
        RowContext::Group { group, index, .. } => {
            item = item.tab_index(MAIN_TAB_INDEX).on_focus_change(
                move |window: &mut Window, focused: bool, _| {
                    if focused {
                        window.settings.set_selected_row(group, index);
                    }
                },
            );
        }
        RowContext::ProviderDetail { .. } => {
            item = item.on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                provider_detail_row_key(descriptor, context, window, ev, tx)
            });
        }
    }

    if let Some(RowControl::TextList { .. } | RowControl::Text { .. }) = control_shape {
        let header_row = if pinned {
            let reset = reset_button(descriptor, context, kit);
            if stacked {
                col()
                    .w_full()
                    .gap(6.0)
                    .a11y_hidden()
                    .child(text_block.w_full())
                    .child(row().child(reset))
            } else {
                row()
                    .w_full()
                    .center_y()
                    .gap(16.0)
                    .a11y_hidden()
                    .child(text_block.grow(1.0).shrink())
                    .child(reset)
            }
        } else {
            col().w_full().a11y_hidden().child(text_block.w_full())
        };
        let body = match control_shape {
            Some(RowControl::TextList { choice }) => text_list_controls(
                window,
                TextListTarget {
                    descriptor,
                    choice,
                    context,
                },
                placement,
                &window
                    .settings
                    .displayed_entries(descriptor, choice, settings),
                error.is_some(),
                kit,
            ),
            Some(RowControl::Text { choice }) => text_setting::controls(
                window,
                text_setting::TextTarget { descriptor, choice },
                placement,
                error.is_some(),
                kit,
            ),
            _ => el(),
        };
        item = item.role("option").child(header_row).child(body);
    } else {
        let has_active_input = window
            .settings
            .row_has_active_numeric_input(descriptor, settings)
            .is_some();
        let mut agent_strip: Option<El> = None;

        let control = match control_shape {
            Some(RowControl::Switch { on_index, .. }) => {
                let is_on = current_index == Some(on_index);
                el().key(row_switch_key(descriptor.key))
                    .cursor(Cursor::Pointer)
                    .a11y_hidden()
                    .on_background_press(move |window: &mut Window, tx: &mut Tx| {
                        focus_row_for_context(window, context, descriptor, tx);
                        window.cycle_descriptor_value(descriptor, context, tx);
                    })
                    .child(Switch::new(is_on).build(kit).inert())
            }
            Some(RowControl::Segments { choices }) => {
                let offered = window.offered_choices(descriptor);
                let labels = offered
                    .iter()
                    .map(|&index| choice_words(&choices[index]))
                    .collect();
                segmented_track(
                    descriptor.key,
                    labels,
                    offered
                        .iter()
                        .position(|&index| Some(index) == current_index),
                    false,
                    move |window, segment, tx| {
                        focus_row_for_context(window, context, descriptor, tx);
                        if let Some(&choice) = window.offered_choices(descriptor).get(segment) {
                            window.apply_descriptor_choice(descriptor, choice);
                        }
                    },
                    kit,
                )
            }
            Some(RowControl::AgentSelection { named, choice }) => {
                let target = AgentSelectionTarget {
                    descriptor,
                    choice,
                    context,
                };
                let pinned_selection = window
                    .settings
                    .displayed_agent_selection(descriptor, choice, settings);
                let active_segment = if pinned_selection.is_some() {
                    Some(named.len())
                } else {
                    current_index
                };
                let mut labels: Vec<String> = named.iter().map(choice_words).collect();
                labels.push("Model".to_owned());
                let named_len = named.len();
                if let Some(selection) = &pinned_selection {
                    let (summary, resolved) =
                        format_pinned_agent_selection(window.model.model_picker(), selection);
                    agent_strip = Some(agent_selection_strip(
                        window, target, selection, &summary, resolved, placement, kit,
                    ));
                }
                segmented_track(
                    descriptor.key,
                    labels,
                    active_segment,
                    false,
                    move |window, seg_idx, tx| {
                        if seg_idx < named_len {
                            focus_row_for_context(window, context, descriptor, tx);
                            window.apply_descriptor_choice(descriptor, seg_idx);
                        } else {
                            window.open_agent_selection_picker(target);
                        }
                    },
                    kit,
                )
            }
            Some(RowControl::PureNumeric { numeric }) => {
                numeric_field(window, descriptor, numeric, placement, kit)
            }
            Some(RowControl::HybridNumeric { named, numeric }) => {
                let active_segment = window
                    .settings
                    .displayed_hybrid_segment(descriptor, settings);
                let mut labels: Vec<String> = named.iter().map(choice_words).collect();
                labels.push("Custom".to_owned());
                let named_len = named.len();
                let track = segmented_track(
                    descriptor.key,
                    labels,
                    Some(active_segment.index(named_len)),
                    true,
                    move |window, seg_idx, tx| match HybridSegment::from_index(seg_idx, named_len) {
                        HybridSegment::Named(choice_idx) => {
                            window.apply_descriptor_choice(descriptor, choice_idx);
                            focus_row_for_context(window, context, descriptor, tx);
                        }
                        HybridSegment::Numeric => {
                            window.activate_hybrid_numeric(context, descriptor, numeric, tx);
                        }
                    },
                    kit,
                );
                if active_segment == HybridSegment::Numeric {
                    let mut cluster = col()
                        .gap(6.0)
                        .child(track)
                        .child(numeric_field(window, descriptor, numeric, placement, kit));
                    cluster = if stacked {
                        cluster.items_start()
                    } else {
                        cluster.items_end()
                    };
                    cluster
                } else {
                    track
                }
            }
            Some(RowControl::OpenNamed { named, spell }) => {
                let labels = named.iter().map(choice_words).collect();
                let track = segmented_track(
                    descriptor.key,
                    labels,
                    current_index,
                    false,
                    move |window, choice_idx, tx| {
                        focus_row_for_context(window, context, descriptor, tx);
                        window.apply_descriptor_choice(descriptor, choice_idx);
                    },
                    kit,
                );
                if current_index.is_none() {
                    let badge = row()
                        .key(row_custom_badge_key(descriptor.key))
                        .px(8.0)
                        .py(3.0)
                        .radius(6.0)
                        .fill(c.bg_base)
                        .border(1.0, c.border_base)
                        .a11y_hidden()
                        .child(
                            text(format!("{} · from config", spell(settings)))
                                .font(kit.ty.mono)
                                .color(c.text_muted),
                        );
                    let mut cluster = col().gap(6.0).a11y_hidden().child(badge).child(track);
                    cluster = if stacked {
                        cluster.items_start()
                    } else {
                        cluster.items_end()
                    };
                    cluster
                } else {
                    track
                }
            }
            Some(RowControl::TextList { .. } | RowControl::Text { .. }) => {
                unreachable!("handled above")
            }
            None => match descriptor.values {
                SettingValues::Open { spell, .. } => row()
                    .key(row_custom_badge_key(descriptor.key))
                    .px(8.0)
                    .py(3.0)
                    .radius(6.0)
                    .fill(c.bg_base)
                    .border(1.0, c.border_base)
                    .a11y_hidden()
                    .child(
                        text(format!("{} · from config", spell(settings)))
                            .font(kit.ty.mono)
                            .color(c.text_muted),
                    ),
                SettingValues::Fixed(_) => el(),
            },
        };

        let mut controls = row()
            .key(row_control_key(descriptor.key))
            .center_y()
            .gap(8.0)
            .instant_changes();
        if pinned {
            let reset = reset_button(descriptor, context, kit);
            if stacked {
                controls = controls.child(control).child(reset);
            } else {
                controls = controls.child(reset).child(control);
            }
        } else {
            controls = controls.child(control);
        }

        let mut content = if stacked {
            col()
                .w_full()
                .gap(8.0)
                .child(text_block.w_full())
                .child(controls)
        } else {
            row()
                .w_full()
                .center_y()
                .gap(16.0)
                .child(text_block.grow(1.0).shrink())
                .child(controls)
        };
        if !has_active_input || !inner_active {
            content = content.a11y_hidden();
        }

        if matches!(control_shape, Some(RowControl::AgentSelection { .. })) {
            item = item.instant_changes();
        }
        item = item.child(content);
        if let Some(strip) = agent_strip {
            item = item.child(strip);
        }
        if matches!(
            control_shape,
            Some(
                RowControl::Switch { .. }
                    | RowControl::Segments { .. }
                    | RowControl::HybridNumeric { .. }
                    | RowControl::AgentSelection { .. }
                    | RowControl::OpenNamed { .. }
            )
        ) {
            item = item.on_step(move |window: &mut Window, delta: i32, tx: &mut Tx| {
                window.step_descriptor_value(descriptor, context, delta, tx);
            });
        }
        item = match control_shape {
            Some(RowControl::Switch { on_index, .. }) => {
                item.role("switch").checked(current_index == Some(on_index))
            }
            _ => item.role("option"),
        };
    }

    if is_selected {
        item = item.fill(c.layer_02);
    }
    if let Some(error_text) = error {
        item = item.child(
            text(error_text.to_owned())
                .key(row_error_key(descriptor.key))
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap()
                .a11y_hidden(),
        );
    }
    for (diag_idx, (severity, message)) in row_diagnostics.into_iter().enumerate() {
        item = item.child(diagnostic_strip(
            descriptor.key,
            diag_idx,
            severity,
            message,
            true,
            kit,
        ));
    }
    if info_open {
        item = item.child(metadata_disclosure(window, descriptor, pinned, paths, kit));
    }
    item
}

/// Inline per-key Config Document diagnostic strip inside a Setting row or Provider section, with distinct visual tones
/// for ignored-pin warnings (`Warning`) versus outside edits waiting for the next Server start (`AtNextStart`).
///
/// `hidden_from_a11y` is `true` inside [`setting_row`] (where the row's own `description` speaks active diagnostics
/// on focus) and `false` for standalone Provider diagnostic strips so screen readers can also read diagnostics on
/// keys without a dedicated focusable row (`provider.<id>.displayName`, `provider.<id>.acp`).
pub(crate) fn diagnostic_strip(
    setting_key: &str,
    index: usize,
    severity: SettingsDiagnosticSeverity,
    message: String,
    hidden_from_a11y: bool,
    kit: &Kit,
) -> El {
    let tone = crate::theme::diagnostic_tone(kit, severity);
    let strip = row()
        .key(row_diagnostic_key(setting_key, index))
        .w_full()
        .px(10.0)
        .py(6.0)
        .radius(6.0)
        .fill(tone.bg)
        .border(1.0, tone.border)
        .child(
            text(message)
                .font(kit.ty.small)
                .color(tone.fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere(),
        );
    if hidden_from_a11y {
        strip.a11y_hidden()
    } else {
        strip
    }
}

/// Five-line reference metadata presented inside an expanded `i` inline disclosure, shared between schema
/// `SettingDescriptor` rows and dynamic `AcpProviderSettingDescriptor` sections.
pub(crate) struct MetadataDisclosure<'a> {
    pub(crate) key: &'a str,
    pub(crate) pinned: bool,
    pub(crate) default_value: String,
    pub(crate) applies: &'static str,
    pub(crate) sidekicks: Cow<'static, str>,
}

/// Expanded inline stacked metadata disclosure for a schema [`SettingDescriptor`].
pub(crate) fn metadata_disclosure(
    window: &Window,
    descriptor: &'static SettingDescriptor,
    pinned: bool,
    paths: &WorkspacePaths,
    kit: &Kit,
) -> El {
    metadata_disclosure_block(
        window,
        MetadataDisclosure {
            key: descriptor.key,
            pinned,
            default_value: default_value_words(descriptor),
            applies: descriptor.scope.applies_words(),
            sidekicks: descriptor.sidekick.words(),
        },
        paths,
        kit,
    )
}

/// Expanded inline stacked metadata disclosure: monospace Config Document key + Tab-reachable `Copy` button,
/// pinned-document / built-in default status, built-in default value, Applies phrasing, and Sidekicks phrasing.
pub(crate) fn metadata_disclosure_block(
    window: &Window,
    meta: MetadataDisclosure<'_>,
    paths: &WorkspacePaths,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let key = meta.key;
    let owned_key = key.to_owned();
    let pin_status = if !meta.pinned {
        "Built-in default".to_owned()
    } else {
        match window.model.pinned_document(key) {
            Some(path) => format!("Pinned in {}", paths.label(path)),
            None => "Saving pin…".to_owned(),
        }
    };
    let applies = format!("Applies: {}", meta.applies);
    let sidekicks = format!("Sidekicks: {}", meta.sidekicks);

    let copy_button = Button::new("Copy")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Mini)
        .label_with(move |font, ink| {
            row()
                .gap(4.0)
                .center_y()
                .child(rune::icon(&COPY_ICON, 11.0).color(ink))
                .child(text("Copy").font(font).color(ink))
        })
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            let _ = window.run_settings_row_command(
                SemanticCommandId::SettingsRowKeyCopy,
                &owned_key,
                tx,
            );
        })
        .build(kit)
        .key(row_copy_key(key))
        .label(format!("Copy {key}"))
        .help(format!("Copy {key}"))
        .press_on_return()
        // Owning its keyboard keeps expanded `Copy` buttons in Tab order even when macOS Keyboard Navigation
        // (Full Keyboard Access) is turned off.
        .on_key(|_: &mut Window, _, _| false);

    col()
        .key(row_disclosure_key(key))
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(4.0)
        .radius(6.0)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .gap(8.0)
                .child(
                    text(key.to_owned())
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .selectable(true),
                )
                .child(copy_button),
        )
        .child(
            text(pin_status)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            text(format!("Default: {}", meta.default_value))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(text(applies).font(kit.ty.small).color(c.text_muted).wrap())
        .child(
            text(sidekicks)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
}

/// Builds the Sidebar foot's settings gear button, carrying its platform-formatted chord in its tooltip and shortcut
/// hint.
pub(crate) fn gear_button(window: &Window, kit: &Kit) -> El {
    let mut button = IconButton::new(&GEAR_ICON)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Settings")
        .on_press(Window::open_settings)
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
