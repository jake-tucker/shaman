//! The settings panel: the tabs it splits its Settings across, and editing a
//! Setting from any of them.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::time::Duration;

use crossterm::event::{
    Event as InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier},
};

use crate::tui_rendering::support::{
    MutatesSetting, application_looking_at_studio, connected_application, left_click_at,
    model_descriptor, point_at, rendered_application_buffer, rendered_application_rows,
    rendered_application_rows_at, rendered_row, selected_session_snapshot, studio_stops_answering,
    text_position, type_terminal_text, workspace_dir,
};
use shaman::{
    managed_client::ManagedEvent,
    protocol::{
        AfterWorktreeCreation, AgentSelection, AppearanceMode, AppearanceSettings, AsideSettings,
        AsideVisibility, AutoReclaim, AutoSettle, BrokerForgeWrites, BrokerSettings,
        ChildDirectory, CodexSettings, DerivationErrand, DerivationSettings, DirectoryListing,
        DirectorySourceControl, EffectiveSettings, FoldPosture, ModelAvailability, ModelCatalog,
        ModelId, ModelOptionChoice, ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId,
        ModelOptionKind, ModelOptionRole, ModelOptionSelection, ModelOptionValue, Origin,
        ProviderCatalogStatus, ProviderId, ProviderModelCatalog, ProviderSettings,
        ProviderUnavailability, ReasoningSummaryDetail, ReasoningVisibility, SessionContentWidth,
        SessionId, SessionSettings, SettingMutation, SettingScope, SettingsSnapshot, SidebarScope,
        SidebarSettings, SidebarVisibility, ToolCallVisibility, TranscriptSettings,
        WorkspaceSettings,
    },
    settings::SettingGroup,
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, DirectoryListingId,
        ModelListRequest, NumericDigit, SemanticCommandId, SettingRequest,
    },
};

/// The Spinner's first frame, which is what a row being read shows.
const SPINNER: char = '⠋';

/// A connected client holding the effective settings the server pushed, which
/// is the only place the panel reads a value from.
fn client_showing(workspace: &Path, settings: EffectiveSettings, pinned: &[&str]) -> Application {
    let mut application = connected_application(workspace);
    crate::support::drawn::access_snapshot(&mut application);
    let sidebar_is_shown = settings.sidebar.initial_visibility == SidebarVisibility::Shown;
    deliver_snapshot(&mut application, settings, pinned);
    if sidebar_is_shown {
        // The Setting's reveal leaves the keys with the composer, so the first
        // toggle only reaches the Sidebar and the second hides it.
        for _ in 0..2 {
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    SemanticCommandId::SidebarToggle,
                )))
                .expect("hide the fixture sidebar without changing its effective settings");
        }
    }
    application
}

fn deliver_snapshot(application: &mut Application, settings: EffectiveSettings, pinned: &[&str]) {
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            snapshot(settings, pinned),
        )))
        .expect("receive the effective-settings snapshot");
}

/// Effective settings whose only departure from the built-in defaults is the
/// Fold posture a Session view opens at.
fn opening_at(posture: FoldPosture) -> EffectiveSettings {
    EffectiveSettings {
        transcript: TranscriptSettings {
            default_fold_posture: posture,
            ..TranscriptSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

/// Effective settings with all three built-in Native Providers enabled, for
/// Providers-tab tests that exercise live availability reads, fixes, and
/// toggling providers off.
fn with_all_providers_enabled() -> EffectiveSettings {
    let mut settings = EffectiveSettings::default();
    settings.provider.codex.enabled = true;
    settings.provider.copilot.enabled = true;
    settings.provider.claude.enabled = true;
    settings
}

/// Effective settings with Copilot off and the other built-in Providers on.
fn without_copilot() -> EffectiveSettings {
    let mut settings = with_all_providers_enabled();
    settings.provider.copilot.enabled = false;
    settings
}

/// Effective settings in which the reader turned Codex off, leaving the
/// Provider that carries further Settings the one that is disabled.
fn without_codex() -> EffectiveSettings {
    let mut settings = with_all_providers_enabled();
    settings.provider.codex.enabled = false;
    settings
}

fn with_content_width(content_width: SessionContentWidth) -> EffectiveSettings {
    EffectiveSettings {
        session: SessionSettings { content_width },
        ..EffectiveSettings::default()
    }
}

fn with_sidebar_width(initial_width: u64) -> EffectiveSettings {
    EffectiveSettings {
        sidebar: SidebarSettings {
            initial_width,
            ..SidebarSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

fn with_aside_width(initial_width: u64) -> EffectiveSettings {
    EffectiveSettings {
        aside: AsideSettings {
            initial_width,
            ..AsideSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

fn with_sidebar_scope(initial_scope: SidebarScope) -> EffectiveSettings {
    EffectiveSettings {
        sidebar: SidebarSettings {
            initial_scope,
            ..SidebarSettings::default()
        },
        ..EffectiveSettings::default()
    }
}

fn snapshot(settings: EffectiveSettings, pinned: &[&str]) -> SettingsSnapshot {
    SettingsSnapshot {
        settings,
        pinned: pinned
            .iter()
            .map(|key| ((*key).to_owned(), std::path::PathBuf::new()))
            .collect(),
        diagnostics: Vec::new(),
    }
}

fn press(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("handle a settings panel key")
}

/// A left click on one cell of the panel, sent as a press and release.
fn click(application: &mut Application, column: u16, row: u16) -> ApplicationTransition {
    super::support::click_mouse(
        application,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("handle a settings panel click")
}

/// Clicks the label the tab bar draws for `title`, which is where a reader
/// points to switch tabs.
fn click_tab(application: &mut Application, title: &str) -> ApplicationTransition {
    // Wide enough for the bar to draw every tab, as a narrow one cannot.
    let buffer = rendered_application_buffer(application, WIDE.0, WIDE.1);
    let (column, row) = text_position(&buffer, title);
    click(application, column, row)
}

/// Clicks the row the panel draws for `label`, on the label itself.
fn click_row(application: &mut Application, label: &str) -> ApplicationTransition {
    let rows = rendered_application_rows(application);
    let row = row_index(&rows, label) as u16;
    let column = label_column(application, label) as u16;
    click(application, column, row)
}

fn open_panel(application: &mut Application) {
    press(application, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(application, KeyCode::Char(','), KeyModifiers::NONE);
}

/// The panel as it opens, on the Providers tab.
fn open_providers_tab(application: &mut Application) {
    open_panel(application);
    press(application, KeyCode::Right, KeyModifiers::NONE);
}

/// The panel as it opens, on the Experimental tab. Reached by wrapping
/// backwards off the first tab rather than by walking forwards onto it, so
/// arriving here never passes through the Providers and the read they begin.
fn open_experimental_tab(application: &mut Application) {
    open_panel(application);
    press(application, KeyCode::Left, KeyModifiers::NONE);
}

fn open_orchestration_tab(application: &mut Application) {
    open_remote_access_tab(application);
    press(application, KeyCode::Left, KeyModifiers::NONE);
}

fn open_remote_access_tab(application: &mut Application) {
    open_experimental_tab(application);
    press(application, KeyCode::Left, KeyModifiers::NONE);
}

/// The panel as it opens, on the Transcript tab. Reached by its label rather
/// than by walking the bar, so arriving here never passes through the
/// Providers and the read they begin.
fn open_transcript_tab(application: &mut Application) {
    open_panel(application);
    click_tab(application, "Transcript");
}

/// The Providers tab, plus the catalog listing entering it asks for — which is
/// how a test answers the read the panel has just begun.
fn read_providers_tab(application: &mut Application) -> ModelListRequest {
    open_panel(application);
    let ApplicationTransition::ListModels(request) =
        press(application, KeyCode::Right, KeyModifiers::NONE)
    else {
        panic!("entering the providers tab reads every enabled provider's availability");
    };
    request
}

/// What a listing answers with: one entry per Provider named, carrying the
/// status alone, because the status is all a Provider row reads.
fn catalog(providers: &[(&str, ProviderCatalogStatus)]) -> ModelCatalog {
    ModelCatalog {
        providers: providers
            .iter()
            .map(|(provider, status)| ProviderModelCatalog {
                provider: ProviderId::new(*provider),
                display_name: (*provider).to_owned(),
                models: Vec::new(),
                status: status.clone(),
                approval_posture: None,
                kind: None,
                capabilities: None,
            })
            .collect(),
    }
}

/// Answers a read with what it found, which is the only way anything about
/// Availability reaches a row.
fn deliver_catalog(
    application: &mut Application,
    request: ModelListRequest,
    providers: &[(&str, ProviderCatalogStatus)],
) {
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: catalog(providers),
        })
        .expect("receive what the availability read found");
}

/// Walks the focus down to the Setting spelling `key`, which the panel names
/// in the focused row's headline. Navigating by the key rather than by a count
/// of presses keeps these tests off the row order of the tab, which is free to
/// grow.
fn focus_setting(application: &mut Application, key: &str) {
    for _ in 0..shaman::settings::SCHEMA.len() {
        if rendered_application_rows(application)
            .join("\n")
            .contains(key)
        {
            return;
        }
        press(application, KeyCode::Down, KeyModifiers::NONE);
    }
    panic!("the settings panel never focused {key:?}");
}

/// Moves focus down to the Setting the wide panel's pane leads with `label`,
/// for a tab where something besides the headline also names the key — a
/// diagnostic, say — so [`focus_setting`] would stop wherever focus stood.
fn focus_setting_labelled(application: &mut Application, label: &str) {
    for _ in 0..shaman::settings::SCHEMA.len() {
        if pane(application)[0] == label {
            return;
        }
        press(application, KeyCode::Down, KeyModifiers::NONE);
    }
    panic!("the settings panel never focused the setting labelled {label:?}");
}

/// The Setting the panel says it would edit: the focused row is the only one
/// whose key the panel spells, in its headline.
fn focused_key(application: &Application) -> String {
    focused_key_if_any(application)
        .unwrap_or_else(|| panic!("the settings panel named no focused setting"))
}

/// [`focused_key`], or none where the focused row is no Setting, as the row
/// heading General with the software update is not.
fn focused_key_if_any(application: &Application) -> Option<String> {
    let panel = rendered_application_rows(application).join("\n");
    let named = shaman::settings::SCHEMA
        .iter()
        .map(|descriptor| descriptor.key)
        .filter(|key| {
            // Named whole: one key may begin another.
            panel.match_indices(key).any(|(at, _)| {
                !panel[at + key.len()..].starts_with(|next: char| next.is_ascii_alphanumeric())
            })
        })
        .collect::<Vec<_>>();
    match named.as_slice() {
        [] => None,
        [key] => Some((*key).to_owned()),
        _ => panic!("the settings panel named {named:?} rather than one focused setting"),
    }
}

/// The panel row for one Setting or Provider, as the reader sees it inside the
/// box: from its focus marker to the value column and pin mark it ends on.
fn row(application: &Application, label: &str) -> String {
    let rows = rendered_application_rows(application);
    inside(&rows[row_index(&rows, label)], panel_left(&rows))
        .trim_end()
        .to_owned()
}

/// What a row says its Setting is worth: the value column at its end, then
/// ` ●` where the row marks that value as the reader's own pin. A value is
/// spelled with single spaces at most, so it is whatever follows the widest
/// run of them.
fn shown(application: &Application, label: &str) -> String {
    shown_in(&row(application, label))
}

/// The same, read off a row already in hand.
fn shown_in(row: &str) -> String {
    let row = row.trim_end();
    let (row, pinned) = match row.strip_suffix('●') {
        Some(rest) => (rest.trim_end(), true),
        None => (row, false),
    };
    let value = row.rsplit("  ").next().unwrap_or_default().trim();
    if pinned {
        format!("{value} ●")
    } else {
        value.to_owned()
    }
}

/// The column the panel's left border stands at in a frame, read off the
/// corner its title hangs from, so a row is read from inside the box whatever
/// the screen draws beside it.
fn panel_left(rows: &[String]) -> usize {
    rows.iter()
        .find_map(|row| {
            row.find("┌ Settings")
                .map(|byte| row[..byte].chars().count())
        })
        .unwrap_or_else(|| panic!("the frame draws no settings panel: {rows:?}"))
}

/// What one screen row draws inside the panel's left border at `left`, up to
/// its right border or, on a wide panel, the pane beside its rows.
fn inside(row: &str, left: usize) -> &str {
    let start = row
        .char_indices()
        .nth(left + 1)
        .map_or(row.len(), |(byte, _)| byte);
    row[start..].split('│').next().unwrap_or_default()
}

/// Where that row sits on screen, so a test can say which row comes first.
fn row_index(rows: &[String], label: &str) -> usize {
    let left = panel_left(rows);
    rows.iter()
        .position(|row| is_row_for(row, left, label))
        .unwrap_or_else(|| panic!("the settings panel showed no row for {label:?}: {rows:?}"))
}

/// Whether the panel is showing a row for `label` at all, which is how a test
/// says a Provider's further Settings are revealed or hidden. Read off the
/// focus marker's column every row leads with, so the headline naming the same
/// Setting in prose is never mistaken for a row of its own.
fn has_row(application: &Application, label: &str) -> bool {
    let rows = rendered_application_rows(application);
    let left = panel_left(&rows);
    rows.iter().any(|row| is_row_for(row, left, label))
}

fn is_row_for(row: &str, left: usize, label: &str) -> bool {
    let inside = inside(row, left);
    (inside.starts_with("› ") || inside.starts_with("  ")) && inside.contains(label)
}

/// Which column a row's name starts at, which is what says a revealed Setting
/// is drawn indented beneath the Provider it configures.
fn label_column(application: &Application, label: &str) -> usize {
    label_column_in(&rendered_application_rows(application), label)
}

/// The same column, read off a frame already in hand, so a test that rendered
/// at a size of its own points at what that frame drew.
fn label_column_in(rows: &[String], label: &str) -> usize {
    let row = &rows[row_index(rows, label)];
    let start = row
        .find(label)
        .expect("the row found by its label contains it");
    // Counted in cells rather than bytes: the markers a row leads with are
    // multi-byte, so a byte offset would read as an indent the reader never
    // sees.
    row[..start].chars().count()
}

/// How the panel drew a word, which is how a tab says it is the active one and
/// how a Provider row says it is disabled.
fn styling(buffer: &Buffer, needle: &str) -> (Color, Color, Modifier) {
    let cell = buffer
        .cell(text_position(buffer, needle))
        .expect("rendered text position is inside the buffer");
    (cell.fg, cell.bg, cell.modifier)
}

#[test]
fn the_leader_key_and_the_slash_command_both_open_the_panel_and_escape_closes_it() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);

    open_panel(&mut application);
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        panel.contains("Settings"),
        "leader+, opens the settings panel"
    );
    // General is headed by the software update, which opens `/update`.
    assert!(
        panel.contains("Enter open · c check"),
        "the row heading General teaches its own keys: {panel}"
    );
    focus_setting(&mut application, "session.contentWidth");
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        panel.contains("Enter choose · Left/Right tabs · Space change · Ctrl+D reset · Esc close"),
        "the footer teaches the keys the panel answers to, tab switching included: {panel}"
    );
    assert!(
        !panel.contains("Enter expand"),
        "and only the keys this tab answers to: nothing on General expands: {panel}"
    );

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let closed = rendered_application_rows(&application).join("\n");
    assert!(
        !closed.contains("Session content width"),
        "Esc closes the panel: {closed}"
    );

    type_terminal_text(&mut application, "/settings");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Session content width"),
        "the /settings slash entry opens the same panel"
    );
}

/// The tab bar is the panel's map: the active tab is always named and drawn as
/// such — a narrow bar naming the run of tabs around it, as this one does —
/// and Left and Right walk between them in a ring so neither end of the bar is
/// a dead end.
#[test]
fn the_tab_bar_names_the_active_tab_and_left_and_right_switch_between_them_with_wrap() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);

    let opened = rendered_application_buffer(&application, 80, 15);
    let active = styling(&opened, "General");
    let idle = styling(&opened, "Providers");
    assert_ne!(
        active, idle,
        "the panel opens on General, drawn as the active tab"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Session content width"),
        "and lists that tab's settings"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let switched = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        (
            styling(&switched, "Providers"),
            styling(&switched, "General")
        ),
        (active, idle),
        "Right moves the active tab on to providers"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Codex"),
        "and the panel lists the providers instead"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let integrations = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&integrations, "Integrations"),
        active,
        "Right moves on again, to Integrations"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let appearance = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&appearance, "Appearance"),
        active,
        "Appearance follows Integrations"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let transcript = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&transcript, "Transcript"),
        active,
        "Transcript follows Appearance"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let source_control = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&source_control, "Source control"),
        active,
        "Source control follows transcript"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let orchestration = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&orchestration, "Orchestration"),
        active,
        "Orchestration follows Source control"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(
        styling(
            &rendered_application_buffer(&application, 80, 15),
            "Remote access"
        ),
        active
    );
    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let last = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&last, "Experimental"),
        active,
        "Right moves on again, to the last tab"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let wrapped = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&wrapped, "General"),
        active,
        "Right past the last tab wraps to the first"
    );

    press(&mut application, KeyCode::Left, KeyModifiers::NONE);
    let backwards = rendered_application_buffer(&application, 80, 15);
    assert_eq!(
        styling(&backwards, "Experimental"),
        active,
        "Left before the first tab wraps to the last"
    );
}

/// A TUI lists and offers only the Settings that govern it: the desktop app's
/// own stands on no tab, though it is in a group the panel has a tab for, and
/// each that governs the TUI stands on its own.
#[test]
fn the_panel_lists_no_desktop_setting_and_every_setting_governing_the_tui() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);

    let mut listed = std::collections::BTreeSet::new();
    let mut drawn = String::new();
    for tab in [
        "General",
        "Appearance",
        "Transcript",
        "Source control",
        "Orchestration",
        "Remote access",
        "Experimental",
    ] {
        click_tab(&mut application, tab);
        for _ in 0..shaman::settings::SCHEMA.len() {
            drawn.push_str(&rendered_application_rows(&application).join("\n"));
            listed.extend(focused_key_if_any(&application));
            press(&mut application, KeyCode::Down, KeyModifiers::NONE);
        }
    }

    for key in [
        "appearance.theme",
        "appearance.showIcons",
        "appearance.landingPage",
        "textSelection.copy",
        "session.contentWidth",
        "sidebar.initialWidth",
        "sidebar.rowDensity",
        "aside.initialWidth",
        "transcript.imagePreviews",
    ] {
        assert!(listed.contains(key), "the panel lists {key}: {listed:?}");
    }
    let (key, label) = ("notifications.events", "Notifications");
    let descriptor = shaman::settings::SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == key)
        .expect("the desktop setting is in the schema");
    assert_eq!(descriptor.group, SettingGroup::General, "{key}");
    assert!(
        !listed.contains(key) && !drawn.contains(key) && !drawn.contains(label),
        "the panel offers no desktop setting: {key}"
    );
}

/// Everything that governs how a Transcript is drawn keeps company on one tab,
/// image previews among it: on by default, since whether the terminal can
/// draw one is probed rather than guessed, and nowhere else in the panel.
#[test]
fn the_transcript_tab_presents_image_previews_on_by_default_beside_the_other_transcript_settings() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    assert!(
        EffectiveSettings::default().transcript.image_previews,
        "previews are drawn wherever the terminal can draw them unless the reader says otherwise"
    );
    open_transcript_tab(&mut application);

    let transcript = rendered_application_buffer(&application, 80, 15);
    assert_ne!(
        styling(&transcript, "Transcript"),
        styling(&transcript, "Providers"),
        "the transcript tab is drawn as the active one"
    );
    let previews = shown(&application, "Image previews");
    assert_eq!(
        previews, "true",
        "image previews ride their built-in default: {previews:?}"
    );
    for label in [
        "Default fold posture",
        "Reasoning visibility",
        "Tool call visibility",
        "Command auto-expansion",
    ] {
        assert!(
            has_row(&application, label),
            "the transcript tab presents {label}"
        );
    }
    focus_setting(&mut application, "transcript.imagePreviews");
    assert_eq!(focused_key(&application), "transcript.imagePreviews");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptImagePreviews { value: Some(false) }),
        "Space turns previews off"
    );
    for key in [
        "transcript.defaultFoldPosture",
        "transcript.reasoningVisibility",
        "transcript.toolCallVisibility",
        "transcript.commandAutoExpand",
        "transcript.imagePreviews",
    ] {
        let descriptor = shaman::settings::SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == key)
            .expect("the transcript setting is in the schema");
        assert_eq!(descriptor.group, SettingGroup::Transcript, "{key}");
        assert!(
            matches!(descriptor.scope, SettingScope::Client { .. }),
            "{key}"
        );
    }

    click_tab(&mut application, "General");
    for label in [
        "Default fold posture",
        "Reasoning visibility",
        "Tool call visibility",
        "Command auto-expansion",
        "Image previews",
    ] {
        assert!(
            !has_row(&application, label),
            "a transcript setting is not also a General one: {label}"
        );
    }
}

/// Tool Calls are drawn by default, and the Transcript tab is where a reader
/// hides them: the row sits right beneath Reasoning's own visibility, rides its
/// shown default until pinned, and Space steps it between its two values.
#[test]
fn the_transcript_tab_presents_tool_call_visibility_shown_by_default_beneath_reasoning_visibility()
{
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    let tool_calls = shown(&application, "Tool call visibility");
    assert_eq!(
        tool_calls, "shown",
        "Tool calls ride their shown default: {tool_calls:?}"
    );
    let rows = rendered_application_rows(&application);
    assert_eq!(
        row_index(&rows, "Tool call visibility"),
        row_index(&rows, "Reasoning visibility") + 1,
        "the two kinds a reader may hide keep company: {rows:?}"
    );
    focus_setting(&mut application, "transcript.toolCallVisibility");
    assert_eq!(focused_key(&application), "transcript.toolCallVisibility");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptToolCallVisibility {
            value: Some(ToolCallVisibility::Hidden),
        }),
        "Space hides them"
    );

    let mut application = client_showing(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                tool_call_visibility: ToolCallVisibility::Hidden,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.toolCallVisibility"],
    );
    open_transcript_tab(&mut application);
    let tool_calls = shown(&application, "Tool call visibility");
    assert_eq!(
        tool_calls, "hidden ●",
        "a config document that hides them shows its pinned value: {tool_calls:?}"
    );
    focus_setting(&mut application, "transcript.toolCallVisibility");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptToolCallVisibility {
            value: Some(ToolCallVisibility::Shown),
        }),
        "stepping on from hidden wraps back to shown"
    );
}

#[test]
fn source_control_tab_presents_the_server_reclaim_setting_between_providers_and_experimental() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Source control");

    let reclaim_row = shown(&application, "Reclaim managed worktrees");
    assert_eq!(
        reclaim_row, "14 days",
        "default threshold is visible: {reclaim_row}"
    );
    assert_eq!(focused_key(&application), "worktree.autoReclaim");
    let descriptor = shaman::settings::SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == "worktree.autoReclaim")
        .expect("schema declares reclaim");
    assert_eq!(descriptor.group, SettingGroup::SourceControl);
    assert_eq!(descriptor.scope, SettingScope::Server);

    deliver_snapshot(
        &mut application,
        EffectiveSettings {
            worktree: shaman::protocol::WorktreeSettings {
                auto_reclaim: AutoReclaim::Off,
                ..Default::default()
            },
            ..EffectiveSettings::default()
        },
        &["worktree.autoReclaim"],
    );
    assert_eq!(shown(&application, "Reclaim managed worktrees"), "off ●");
}

#[test]
fn source_control_tab_offers_whether_the_landing_returns_from_a_worktree_it_created() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Source control");

    let rows = rendered_application_rows(&application);
    assert!(
        row_index(&rows, "Reclaim managed worktrees")
            < row_index(&rows, "After creating a worktree")
            && row_index(&rows, "After creating a worktree") < row_index(&rows, "Workspace roots"),
        "it keeps the other worktree setting company: {rows:?}"
    );
    let after = row(&application, "After creating a worktree");
    assert_eq!(shown_in(&after), "return", "{after}");
    let descriptor = shaman::settings::SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == "worktree.afterCreation")
        .expect("the schema declares it");
    assert_eq!(descriptor.group, SettingGroup::SourceControl);
    assert_eq!(descriptor.scope, SettingScope::EVERY_CLIENT);

    focus_setting(&mut application, "worktree.afterCreation");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorktreeAfterCreation {
            value: Some(AfterWorktreeCreation::Stay),
        }),
    );
}

/// Workspace Roots rooted the way the platform under test roots an absolute
/// path: a POSIX path is relative to Windows, which is given drive-rooted
/// ones instead.
#[cfg(windows)]
const WORK_ROOT: &str = r"D:\work";
#[cfg(not(windows))]
const WORK_ROOT: &str = "/srv/work";
#[cfg(windows)]
const ARCHIVE_ROOT: &str = r"E:\archive";
#[cfg(not(windows))]
const ARCHIVE_ROOT: &str = "/mnt/archive";

/// The heading the Workspace Roots' list editor opens under, which is how a
/// test tells it is open.
const ROOTS_EDITOR: &str = "Directories your work lives in";

/// Effective settings naming `roots` as the Workspace Roots.
fn with_workspace_roots(roots: &[&str]) -> EffectiveSettings {
    EffectiveSettings {
        workspace: WorkspaceSettings {
            roots: roots.iter().map(|root| (*root).to_owned()).collect(),
        },
        ..EffectiveSettings::default()
    }
}

/// The panel open on the Source Control tab with the Workspace Roots focused,
/// and Enter pressed to open their list editor.
fn open_workspace_roots_editor(application: &mut Application) {
    open_panel(application);
    click_tab(application, "Source control");
    focus_setting(application, "workspace.roots");
    assert_eq!(
        press(application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "opening the list editor is local presentation state"
    );
}

fn screen(application: &Application) -> String {
    rendered_application_rows(application).join("\n")
}

fn invoke(application: &mut Application, command: CommandId) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::Command(command))
        .expect("invoke a list editor command")
}

#[test]
fn the_source_control_tab_presents_the_workspace_roots_beneath_reclaim_naming_none_by_default() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Source control");

    let rows = rendered_application_rows(&application);
    assert!(
        row_index(&rows, "Reclaim managed worktrees") < row_index(&rows, "Workspace roots"),
        "the roots keep the worktree settings' company: {rows:?}"
    );
    let roots = shown(&application, "Workspace roots");
    assert_eq!(
        roots, "none",
        "no root is named until the user names one: {roots}"
    );
    let descriptor = shaman::settings::SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == "workspace.roots")
        .expect("the schema declares the workspace roots");
    assert_eq!(descriptor.group, SettingGroup::SourceControl);
    assert_eq!(descriptor.scope, SettingScope::Server);
    focus_setting(&mut application, "workspace.roots");
    assert!(
        screen(&application).contains("Enter choose"),
        "the row teaches that Enter opens where its roots are chosen"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a list has no values for Space to step through"
    );

    deliver_snapshot(
        &mut application,
        with_workspace_roots(&["~/src", WORK_ROOT]),
        &["workspace.roots"],
    );
    let roots = row(&application, "Workspace roots");
    assert_eq!(
        shown_in(&roots),
        format!("~/src, {WORK_ROOT} ●"),
        "the row names every root as the user named it: {roots}"
    );
}

/// The list editor is the panel's surface for a Setting holding a list: its
/// rows are the entries, with one more to add an entry at, and every edit of
/// them — a row added, a row edited, a row removed — stays a draft until Enter
/// saves the whole list as one mutation.
#[test]
fn the_workspace_roots_list_editor_adds_edits_and_removes_rows_and_saves_them_as_one_mutation() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_workspace_roots(&["~/src", WORK_ROOT]),
        &["workspace.roots"],
    );
    open_workspace_roots_editor(&mut application);
    let opened = screen(&application);
    assert!(
        opened.contains(ROOTS_EDITOR)
            && opened.contains("› ~/src")
            && opened.contains(WORK_ROOT)
            && opened.contains("add a root"),
        "the editor opens on the roots in force, focused on the first: {opened}"
    );

    // Edit the focused row in place.
    for _ in 0.."src".len() {
        press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    }
    type_terminal_text(&mut application, "code");
    assert!(
        screen(&application).contains("› ~/code"),
        "{}",
        screen(&application)
    );

    // Remove the next one.
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(screen(&application).contains(&format!("› {WORK_ROOT}")));
    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        ApplicationTransition::Continue,
        "removing a row is a draft until it is saved"
    );
    assert!(
        !screen(&application).contains(WORK_ROOT),
        "{}",
        screen(&application)
    );

    // Add one at the row standing for a new entry, which focus is now on.
    type_terminal_text(&mut application, ARCHIVE_ROOT);
    let added = screen(&application);
    assert!(
        added.contains(&format!("› {ARCHIVE_ROOT}")) && added.contains("add a root"),
        "typing on the add row makes it an entry, with a new add row beneath: {added}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/code".to_owned(), ARCHIVE_ROOT.to_owned()]),
        }),
        "Enter saves the whole list as one mutation"
    );
    assert!(
        !screen(&application).contains(ROOTS_EDITOR),
        "saving closes the editor"
    );
    assert_eq!(
        shown(&application, "Workspace roots"),
        format!("~/src, {WORK_ROOT} ●"),
        "and the row waits for the refreshed snapshot"
    );
    deliver_snapshot(
        &mut application,
        with_workspace_roots(&["~/code", ARCHIVE_ROOT]),
        &["workspace.roots"],
    );
    assert!(shown(&application, "Workspace roots") == format!("~/code, {ARCHIVE_ROOT} ●"));
}

/// The Relays a Config Document pins are presented and edited with the other
/// Serving Settings, each entry held to what a Relay's address is, and the list
/// saved holds each address once, the one way a Relay's is written.
#[test]
fn the_remote_access_tab_presents_and_edits_the_relays_pinned() {
    const COMPANY: &str = "https://relay.example.com";
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        EffectiveSettings {
            serving: shaman::protocol::ServingSettings {
                relays: vec![COMPANY.to_owned()],
                ..Default::default()
            },
            ..EffectiveSettings::default()
        },
        &["serving.relays"],
    );
    open_remote_access_tab(&mut application);
    focus_setting(&mut application, "serving.relays");
    assert_eq!(shown(&application, "Relays"), format!("{COMPANY} ●"));

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let opened = screen(&application);
    assert!(
        opened.contains(&format!("› {COMPANY}")) && opened.contains("add a relay's address"),
        "{opened}"
    );
    assert!(
        !opened.contains("browse"),
        "a relay is no directory: {opened}"
    );

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    type_terminal_text(&mut application, "ftp://nope.example.com");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "an address no relay is reached at pins nothing"
    );
    assert!(
        screen(&application).contains("\"ftp://nope.example.com\" is not"),
        "{}",
        screen(&application)
    );

    for _ in 0.."ftp://nope.example.com".len() {
        press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    }
    type_terminal_text(&mut application, "RELAY.example.com/");
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    type_terminal_text(&mut application, "home.example.net");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ServingRelays {
            value: Some(vec![
                COMPANY.to_owned(),
                "https://home.example.net".to_owned(),
            ]),
        }),
        "an address written two ways is saved as one"
    );
}

/// An entry the Setting refuses keeps the editor open, focused on that entry
/// and naming it, so nothing is pinned until every Root is one; a row the
/// reader emptied is no entry at all, and Esc leaves the Setting as it was.
#[test]
fn a_root_neither_absolute_nor_beginning_with_a_tilde_keeps_the_list_editor_open_naming_it() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_workspace_roots_editor(&mut application);
    assert!(
        screen(&application).contains("› add a root"),
        "a list with no entries opens on the row to add one at: {}",
        screen(&application)
    );

    type_terminal_text(&mut application, "~/src");
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    type_terminal_text(&mut application, "projects");
    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a relative root pins nothing"
    );
    let refused = screen(&application);
    assert!(
        refused.contains("\"projects\" is not an absolute path or a path beginning with ~")
            && refused.contains("› projects"),
        "the editor stays open, focused on the entry it names: {refused}"
    );

    press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL);
    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    type_terminal_text(&mut application, WORK_ROOT);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    type_terminal_text(&mut application, "x");
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/src".to_owned(), WORK_ROOT.to_owned()]),
        }),
        "an absolute root and a home-relative one are saved; an emptied row is no entry"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    type_terminal_text(&mut application, "~/notes");
    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "cancelling pins nothing"
    );
    assert!(
        !screen(&application).contains(ROOTS_EDITOR),
        "Esc closes the editor"
    );
    assert_eq!(shown(&application, "Workspace roots"), "none");
}

#[test]
fn list_editor_commands_can_be_invoked_semantically_and_take_pasted_text() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_workspace_roots(&["~/src", WORK_ROOT]),
        &["workspace.roots"],
    );
    open_workspace_roots_editor(&mut application);

    for command in [
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListNext),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListRemove),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListPrevious),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListDeleteBackward),
        CommandId::InvokeSemanticText(SemanticCommandId::SettingsListInsert, "c".to_owned()),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListNext),
    ] {
        assert_eq!(
            invoke(&mut application, command),
            ApplicationTransition::Continue
        );
    }
    application
        .handle_terminal_event(InputEvent::Paste(format!("{ARCHIVE_ROOT}\n")))
        .expect("paste a root");
    assert!(
        screen(&application).contains(&format!("› {ARCHIVE_ROOT}")),
        "a paste lands on the focused row, its line break dropped: {}",
        screen(&application)
    );
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsListSave)
        ),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/src".to_owned(), ARCHIVE_ROOT.to_owned()]),
        }),
        "plugins and future pointer behaviour reach the same mutation as the keyboard"
    );

    open_workspace_roots_editor(&mut application);
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsListCancel)
        ),
        ApplicationTransition::Continue
    );
    assert!(!screen(&application).contains(ROOTS_EDITOR));
}

#[test]
fn a_list_editor_closes_with_its_panel_and_takes_no_input_while_another_overlay_hides_it() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_workspace_roots_editor(&mut application);

    assert!(
        matches!(
            invoke(
                &mut application,
                CommandId::InvokeSemantic(SemanticCommandId::ModelList)
            ),
            ApplicationTransition::ListModels(_)
        ),
        "the newer overlay opens"
    );
    invoke(
        &mut application,
        CommandId::InvokeSemanticText(SemanticCommandId::SettingsListInsert, "~/hidden".to_owned()),
    );
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsListSave)
        ),
        ApplicationTransition::Continue,
        "a hidden editor saves nothing"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::CloseModelPicker))
        .expect("close the newer overlay");
    type_terminal_text(&mut application, "~/src");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/src".to_owned()]),
        }),
        "the editor took no input while another overlay hid it"
    );

    // Any overlay standing over the editor holds the keys, not only a picker
    // the panel itself opens: the Serving overlay comes up over it too.
    open_workspace_roots_editor(&mut application);
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::ServeOpen)
        ),
        ApplicationTransition::Continue,
        "the serving overlay opens over the editor"
    );
    for command in [
        CommandId::InvokeSemanticText(SemanticCommandId::SettingsListInsert, "~/hidden".to_owned()),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListNext),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListRemove),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListCancel),
    ] {
        invoke(&mut application, command);
    }
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsListSave)
        ),
        ApplicationTransition::Continue,
        "an editor beneath the serving overlay saves nothing"
    );
    invoke(
        &mut application,
        CommandId::InvokeSemantic(SemanticCommandId::ServeClose),
    );
    type_terminal_text(&mut application, "~/src");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/src".to_owned()]),
        }),
        "neither an edit nor a cancel reached the editor while the serving overlay hid it"
    );

    open_workspace_roots_editor(&mut application);
    invoke(
        &mut application,
        CommandId::InvokeSemantic(SemanticCommandId::SettingsClose),
    );
    let closed = screen(&application);
    assert!(
        !closed.contains(ROOTS_EDITOR) && !closed.contains(" Settings "),
        "closing the owner leaves no invisible list editor behind: {closed}"
    );
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsListSave)
        ),
        ApplicationTransition::Continue,
        "input aimed at the closed editor changes nothing"
    );
}

/// The listing a Directory Browser asked the Landing's Server for, out of the
/// transition its opening or a step through it answered with.
fn expect_listing(transition: ApplicationTransition) -> (DirectoryListingId, PathBuf) {
    let ApplicationTransition::ListDirectory {
        origin,
        listing_id,
        request,
    } = transition
    else {
        panic!("the browser asks the server for a directory's children, not {transition:?}");
    };
    assert_eq!(
        origin,
        Origin::Local,
        "the server whose settings are edited is the one browsed"
    );
    (listing_id, request.path)
}

/// The Server's listing of `root` with plain child directories named
/// `children`.
fn answer_listing(
    application: &mut Application,
    listing_id: DirectoryListingId,
    root: &Path,
    children: &[&str],
) -> ApplicationTransition {
    application
        .handle_event(ApplicationEvent::DirectoryListed {
            listing_id,
            result: Ok(DirectoryListing {
                root: root.to_owned(),
                parent: root.parent().map(Path::to_owned),
                source_control: DirectorySourceControl::Plain,
                children: children
                    .iter()
                    .map(|name| ChildDirectory {
                        name: (*name).to_owned(),
                        path: root.join(name),
                        source_control: DirectorySourceControl::Plain,
                        hidden: false,
                    })
                    .collect(),
            }),
        })
        .expect("deliver the server's listing")
}

/// Whether the list editor's focused row is an entry ending in the directory
/// `name`, which a long path shows the end of.
fn focuses_entry_ending(screen: &str, name: &str) -> bool {
    // A path too long for the list is cut to fit it and a short one is
    // padded, so the entry is read up to the border either way.
    let ending = format!("{MAIN_SEPARATOR}{name}");
    screen
        .lines()
        .flat_map(|line| line.split('│'))
        .any(|cell| cell.starts_with("› ") && cell.trim_end().ends_with(&ending))
}

/// Tab in the Workspace Roots' editor browses the Server's directories, the
/// way `/browse` does, rooted where the Landing works; the browser stands
/// over the panel and holds the keys until a choice or Esc hands them back.
#[test]
fn tab_in_the_workspace_roots_editor_opens_the_directory_browser_over_the_panel() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_workspace_roots(&[WORK_ROOT]),
        &["workspace.roots"],
    );
    open_workspace_roots_editor(&mut application);
    assert!(
        screen(&application).contains("Tab browse"),
        "the editor teaches that Tab browses for a directory: {}",
        screen(&application)
    );

    let (listing_id, root) =
        expect_listing(press(&mut application, KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(
        root,
        workspace.path(),
        "the browser is rooted where the landing works"
    );
    answer_listing(&mut application, listing_id, &root, &["projects"]);
    let browsing = screen(&application);
    assert!(
        browsing.contains("Path:") && browsing.contains("projects"),
        "the browser is drawn over the panel: {browsing}"
    );

    type_terminal_text(&mut application, "x");
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "backing out of the browser asks for nothing"
    );
    let back = screen(&application);
    assert!(
        !back.contains("Path:")
            && back.contains(ROOTS_EDITOR)
            && back.contains(&format!("› {WORK_ROOT}")),
        "Esc goes back to the editor as the reader left it: {back}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec![WORK_ROOT.to_owned()]),
        }),
        "nothing typed while the browser held the keys reached the draft"
    );
}

/// Choosing a directory in the browser the Roots' editor opened lands in no
/// Workspace: from the row a new entry is added at it adds the directory, by
/// the Server's own path, and from an entry it stands in that entry's place.
#[test]
fn a_directory_chosen_in_the_browser_adds_a_root_or_replaces_the_focused_one() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_workspace_roots(&["~/src", WORK_ROOT]),
        &["workspace.roots"],
    );
    open_workspace_roots_editor(&mut application);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(screen(&application).contains("› add a root"));

    let (listing_id, root) =
        expect_listing(press(&mut application, KeyCode::Tab, KeyModifiers::NONE));
    answer_listing(&mut application, listing_id, &root, &["projects", "notes"]);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a root chosen is a draft, and no workspace is resolved"
    );
    let added = screen(&application);
    assert!(
        !added.contains("Path:") && focuses_entry_ending(&added, "projects"),
        "the choice closes the browser and adds the directory as a root: {added}"
    );

    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    let (listing_id, root) =
        expect_listing(press(&mut application, KeyCode::Tab, KeyModifiers::NONE));
    answer_listing(&mut application, listing_id, &root, &["projects", "notes"]);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        focuses_entry_ending(&screen(&application), "notes"),
        "a choice made from an entry replaces it: {}",
        screen(&application)
    );
    let [notes, projects] = ["notes", "projects"].map(|name| root.join(name).display().to_string());

    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec!["~/src".to_owned(), notes, projects]),
        }),
        "the browsed roots are saved with the rest as one mutation"
    );
}

/// Browsing is offered to the Roots' editor through a semantic command, so a
/// plugin or the pointer reaches the browser as Tab does; with no list editor
/// open the command does nothing.
#[test]
fn the_list_editor_browses_through_a_semantic_command() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsListBrowse)
        ),
        ApplicationTransition::Continue,
        "nothing is browsed for without an editor to take the choice"
    );

    open_workspace_roots_editor(&mut application);
    let (listing_id, root) = expect_listing(invoke(
        &mut application,
        CommandId::InvokeSemantic(SemanticCommandId::SettingsListBrowse),
    ));
    answer_listing(&mut application, listing_id, &root, &[]);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec![root.display().to_string()]),
        }),
        "Enter on the root chooses the directory the tree stands on"
    );
}

/// The panel's Settings are the Client's own Server's, so browsing for a Root
/// lists that Server's directories wherever the Landing stands, even on a
/// Remote that has stopped answering, which neither the browsing nor the choice
/// waits on.
#[test]
fn browsing_for_a_root_lists_the_client_s_own_server_while_looking_at_a_remote() {
    let mut application = application_looking_at_studio();
    open_workspace_roots_editor(&mut application);
    studio_stops_answering(&mut application, 1, Duration::from_secs(5));

    let (listing_id, root) =
        expect_listing(press(&mut application, KeyCode::Tab, KeyModifiers::NONE));
    answer_listing(&mut application, listing_id, &root, &["projects"]);
    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let (listing_id, projects) =
        expect_listing(press(&mut application, KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(
        projects,
        root.join("projects"),
        "every listing the tree asks for is asked of the client's own server"
    );
    answer_listing(&mut application, listing_id, &projects, &[]);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    let chosen = screen(&application);
    assert!(
        !chosen.contains("Path:") && !chosen.contains("studio is unreachable"),
        "the choice is no work for the remote: {chosen}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::WorkspaceRoots {
            value: Some(vec![projects.display().to_string()]),
        })
    );
}

#[test]
fn appearance_offers_icons_disabled_by_default_and_explains_the_font_requirement() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Appearance");

    assert_eq!(shown(&application, "Show icons"), "false");
    focus_setting(&mut application, "appearance.showIcons");
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Requires a Nerd Font")
    );
}

#[test]
fn the_appearance_theme_row_opens_the_picker_and_cancel_returns_to_the_row() {
    let workspace = workspace_dir();
    let settings = EffectiveSettings {
        appearance: AppearanceSettings {
            theme: "catppuccin".to_owned(),
            ..AppearanceSettings::default()
        },
        ..EffectiveSettings::default()
    };
    let mut application = client_showing(workspace.path(), settings, &["appearance.theme"]);
    open_panel(&mut application);
    click_tab(&mut application, "Appearance");

    let theme = shown(&application, "Theme");
    assert_eq!(
        theme, "catppuccin ●",
        "the row shows the effective open setting value: {theme:?}"
    );
    assert_eq!(focused_key(&application), "appearance.theme");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "opening a theme picker is entirely client-local"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains(" Themes ")
    );

    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(has_row(&application, "Theme"));
    assert_eq!(focused_key(&application), "appearance.theme");

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    for character in ['s', 'y', 's'] {
        press(
            &mut application,
            KeyCode::Char(character),
            KeyModifiers::NONE,
        );
    }
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::AppearanceTheme {
            value: Some("system".to_owned()),
        }),
        "the picker returns through the theme row's typed pin"
    );
    assert!(has_row(&application, "Theme"));
    assert_eq!(focused_key(&application), "appearance.theme");
}

#[test]
fn space_cycles_appearance_mode_through_system_dark_and_light_then_wraps() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Appearance");
    focus_setting(&mut application, "appearance.mode");

    assert!(row(&application, "Mode").contains("system"));
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Dark),
        })
    );

    let dark = EffectiveSettings {
        appearance: AppearanceSettings {
            mode: AppearanceMode::Dark,
            ..AppearanceSettings::default()
        },
        ..EffectiveSettings::default()
    };
    deliver_snapshot(&mut application, dark, &["appearance.mode"]);
    assert_eq!(shown(&application, "Mode"), "dark ●");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::Light),
        })
    );

    let light = EffectiveSettings {
        appearance: AppearanceSettings {
            mode: AppearanceMode::Light,
            ..AppearanceSettings::default()
        },
        ..EffectiveSettings::default()
    };
    deliver_snapshot(&mut application, light, &["appearance.mode"]);
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::AppearanceMode {
            value: Some(AppearanceMode::System),
        }),
        "Space wraps past light to follow the terminal again"
    );
}

#[test]
fn remote_access_returns_to_studios_draft_and_edits_only_the_local_description() {
    use shaman::protocol::SessionReference;
    let workspace = workspace_dir();
    let mut app = application_looking_at_studio();
    let snapshot =
        super::support::navigable_session_snapshot(SessionId::new(), workspace.path(), 1);
    app.handle_event(ApplicationEvent::OriginSessionAttached {
        reference: SessionReference::new(Origin::Remote("studio".into()), snapshot.session.id),
        snapshot,
    })
    .unwrap();
    let mut settings = EffectiveSettings::default();
    settings.server.description = "Desk".into();
    deliver_snapshot(&mut app, settings, &["server.description"]);
    type_terminal_text(&mut app, "unsent draft");
    open_remote_access_tab(&mut app);
    assert!(screen(&app).contains("This machine · Desk"));
    focus_setting(&mut app, "server.description");
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    type_terminal_text(&mut app, "  upstairs");
    assert_eq!(
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ServerDescription {
            value: Some("Desk upstairs".into())
        })
    );
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    type_terminal_text(&mut app, " here");
    assert!(
        screen(&app).contains("unsent draft here"),
        "{}",
        screen(&app)
    );
}

#[test]
fn remote_access_reads_peers_passively_and_resumes_inviting_after_identity_setup() {
    use super::identity::{hear, standing};
    use shaman::protocol::{IdentityBacking, LocalIdentityRecordState};
    use shaman::tui::{FirstUseProbeResult, FirstUseTarget};
    use shaman_client_model::identity_step::{IdentityAnswer, IdentityResult};
    let mut app = Application::default();
    crate::support::drawn::access_snapshot(&mut app);
    let mut absent = standing(IdentityBacking::None);
    absent.record = Some(LocalIdentityRecordState::Absent);
    hear(&mut app, absent);
    open_remote_access_tab(&mut app);
    assert_eq!(
        press(&mut app, KeyCode::Char('p'), KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(!screen(&app).contains("This machine's identity"));
    assert!(matches!(
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE),
        ApplicationTransition::BeginFirstUseIdentity
    ));
    assert!(screen(&app).contains("This machine's identity"));
    let target = FirstUseTarget::HardwareMlDsa87;
    assert_eq!(
        app.handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: app.identity_attempt().unwrap(),
            result: IdentityResult::Probed(FirstUseProbeResult::HardwareReady {
                target,
                storage_label: "hardware".into(),
                folded_summary: "Checked hardware".into()
            })
        }))
        .unwrap(),
        ApplicationTransition::PrepareFirstUseIdentity(target)
    );
    assert!(matches!(
        app.handle_event(ApplicationEvent::IdentityAnswer(IdentityAnswer {
            id: app.identity_attempt().unwrap(),
            result: IdentityResult::Ready("In hardware".into())
        }))
        .unwrap(),
        ApplicationTransition::Continue
    ));
    assert!(screen(&app).contains("Turn on serving"));
    assert!(matches!(
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::BeginServing { .. }
    ));
}

#[test]
fn remote_access_offers_recovery_only_when_inviting_with_a_refused_key() {
    use super::identity::{hear, modal_prose, problem, standing};
    use shaman::protocol::{IdentityBacking, IdentityProblemDisposition};
    let mut app = Application::default();
    crate::support::drawn::access_snapshot(&mut app);
    let mut refused = standing(IdentityBacking::Hardware {
        backend: "TPM".into(),
        fingerprint: "sha256:hard".into(),
    });
    refused.runtime_permanent_failure =
        Some(problem(IdentityProblemDisposition::ConfirmedPermanentLoss));
    hear(&mut app, refused);
    open_remote_access_tab(&mut app);
    assert_eq!(
        press(&mut app, KeyCode::Char('p'), KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(modal_prose(&app).is_empty());
    assert_eq!(
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(modal_prose(&app).contains("This server's identity key is lost for good"));
}

#[test]
fn the_remote_access_tab_stands_before_the_experimental_one_and_presents_the_serving_settings() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_remote_access_tab(&mut application);
    assert_eq!(focused_key(&application), "serving.enabled");
    assert!(!has_row(&application, "Broker"));
    assert!(screen(&application).contains("This machine"));
    assert!(screen(&application).contains("p peers and identity"));
    assert_eq!(
        press(&mut application, KeyCode::Char('p'), KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(focused_key(&application), "serving.enabled");
    let serving = shown(&application, "Serving");
    assert_eq!(
        serving, "false",
        "Serving is off until the reader turns it on: {serving:?}"
    );
    assert!(
        !has_row(&application, "Session content width") && !has_row(&application, "Codex"),
        "the Remote access tab lists its own settings and nobody else's"
    );
    for (label, key) in [
        ("Serving", "serving.enabled"),
        ("Serving listener", "serving.listener"),
        ("Serving port", "serving.port"),
        ("Serving bind address", "serving.bindAddress"),
    ] {
        // The tab lists more than the panel shows at once.
        focus_setting(&mut application, key);
        assert!(
            has_row(&application, label),
            "the Remote access tab presents the {label} server setting"
        );
    }
    let listener = shown(&application, "Serving listener");
    assert_eq!(
        listener, "true",
        "the listener is on until the reader turns it off, so serving opens it as it always \
         has: {listener:?}"
    );
    for key in [
        "serving.enabled",
        "serving.listener",
        "serving.port",
        "serving.bindAddress",
        "serving.relays",
    ] {
        let descriptor = shaman::settings::SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == key)
            .unwrap_or_else(|| panic!("the schema does not declare {key}"));
        assert_eq!(descriptor.group, SettingGroup::RemoteAccess);
        assert_eq!(descriptor.scope, SettingScope::Server);
    }

    focus_setting(&mut application, "serving.enabled");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(screen(&application).contains("Turn on serving"));
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    assert!(
        !has_row(&application, "Serving") && has_row(&application, "Scheduled compaction"),
        "a remote access setting is not also an Experimental one"
    );
    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    assert!(!has_row(&application, "Serving"), "nor a General one");
    assert!(
        has_row(&application, "Session content width"),
        "and the General tab keeps every setting it had"
    );
}

/// The Setting that turns the Broker off is met under the Orchestration tab:
/// on until the reader says otherwise, and cycled off like any other Server
/// Setting.
#[test]
fn the_broker_setting_stands_under_the_orchestration_tab_and_is_on_by_default() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_orchestration_tab(&mut application);

    let broker = shown(&application, "Broker");
    assert_eq!(
        broker, "true",
        "the broker is offered until the reader turns it off: {broker:?}"
    );
    let descriptor = shaman::settings::SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == "broker.enabled")
        .expect("the schema declares broker.enabled");
    assert_eq!(descriptor.group, SettingGroup::Orchestration);
    assert_eq!(descriptor.scope, SettingScope::Server);

    focus_setting(&mut application, "broker.enabled");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::BrokerEnabled { value: Some(false) }),
        "Space cycles the broker off, as it cycles any other setting"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    assert!(
        !has_row(&application, "Broker"),
        "an orchestration setting is not also an Remote access one"
    );
}

/// Whether Agents other than a Sidekick may spawn Subagents in other
/// Workspaces and on paired Remotes stands beside the Broker under the
/// Orchestration tab: on until the reader turns it off, and cycled off like
/// any other Server Setting.
#[test]
fn cross_workspace_subagents_stand_under_the_orchestration_tab_and_are_on_by_default() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_orchestration_tab(&mut application);

    let shown_value = shown(&application, "Cross-workspace subagents");
    assert_eq!(
        shown_value, "true",
        "agents may reach other workspaces until the reader says otherwise: {shown_value:?}"
    );
    focus_setting(&mut application, "broker.crossWorkspaceSubagents");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::BrokerCrossWorkspaceSubagents { value: Some(false) }),
        "Space cycles it off, as it cycles any other setting"
    );
}

/// What Agents may change on a Forge stands beside the Broker under the
/// Orchestration tab: everything until the reader holds them to less.
#[test]
fn forge_writes_stand_under_the_orchestration_tab_and_are_full_by_default() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_orchestration_tab(&mut application);

    let shown_value = shown(&application, "Pull request and issue changes");
    assert_eq!(shown_value, "full", "{shown_value:?}");
    focus_setting(&mut application, "broker.forgeWrites");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::BrokerForgeWrites {
            value: Some(BrokerForgeWrites::NoMergeOrApprove)
        }),
        "Space cycles it on to the next value, as it cycles any other setting"
    );
}

/// A panel too narrow for the whole tab bar draws the run of tabs around the
/// one being shown, an ellipsis standing for those it leaves out, so the
/// reader always sees which tab they are on.
#[test]
fn a_narrow_panel_keeps_the_tab_being_shown_in_its_bar() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    let active = styling(
        &rendered_application_buffer(&application, 80, 15),
        "General",
    );

    open_remote_access_tab(&mut application);
    let buffer = rendered_application_buffer(&application, 80, 15);
    assert_eq!(styling(&buffer, "Remote access"), active);
    let bar = super::support::buffer_rows(&buffer)
        .into_iter()
        .find(|row| row.contains("Remote access"))
        .expect("the bar draws the tab being shown");
    assert!(
        bar.contains("Experimental") && bar.contains('…') && !bar.contains("General"),
        "the bar draws the tabs around it, and says it left the others out: {bar:?}"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    let buffer = rendered_application_buffer(&application, 80, 15);
    assert_eq!(styling(&buffer, "Experimental"), active);
    let (column, row) = text_position(&buffer, "Remote access");
    click(&mut application, column, row);
    assert!(
        has_row(&application, "Serving"),
        "a tab the narrow bar draws is clicked like any other"
    );
}

/// The limits on brokered Subagents stand beside the Broker under the
/// Orchestration tab, each at its built-in cap until the reader pins another.
/// A cap is typed rather than cycled, as a side column's width is: Space has
/// no list to step through, and Enter opens the numeric editor on the cap in
/// force, where the reader types the count Enter pins.
#[test]
fn the_broker_limits_stand_under_the_orchestration_tab_and_take_a_typed_cap() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_orchestration_tab(&mut application);

    for (label, key, default) in [
        ("Broker depth limit", "broker.maxDepth", "4"),
        (
            "Broker concurrency limit",
            "broker.maxConcurrentSubagents",
            "10",
        ),
    ] {
        let limit = shown(&application, label);
        assert!(
            limit == default,
            "{key} holds its built-in cap until the reader pins another: {limit:?}"
        );
        let descriptor = shaman::settings::SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == key)
            .unwrap_or_else(|| panic!("the schema declares {key}"));
        assert_eq!(descriptor.group, SettingGroup::Orchestration);
        assert_eq!(descriptor.scope, SettingScope::Server);
    }

    focus_setting(&mut application, "broker.maxDepth");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a typed cap has no list for Space to step through"
    );
    assert_eq!(
        shown(&application, "Broker depth limit"),
        "4",
        "so Space leaves the depth limit where it was"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "opening an editor is local presentation state"
    );
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Sessions deep") && rendered.contains("› 4"),
        "Enter opens the numeric editor on the depth cap in force: {rendered}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    type_terminal_text(&mut application, "10");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::BrokerMaxDepth { value: Some(10) }),
        "Enter pins the depth the reader typed"
    );

    focus_setting(&mut application, "broker.maxConcurrentSubagents");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Subagents at once") && rendered.contains("› 10"),
        "Enter opens the numeric editor on the concurrency cap in force: {rendered}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    type_terminal_text(&mut application, "20");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::BrokerMaxConcurrentSubagents { value: Some(20) }),
        "and the concurrency the reader typed"
    );

    deliver_snapshot(
        &mut application,
        EffectiveSettings {
            broker: BrokerSettings {
                max_depth: 10,
                max_concurrent_subagents: 20,
                ..BrokerSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["broker.maxDepth", "broker.maxConcurrentSubagents"],
    );
    assert!(
        shown(&application, "Broker depth limit") == "10 ●"
            && shown(&application, "Broker concurrency limit") == "20 ●",
        "each row reads the count the refreshed snapshot pinned"
    );

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    assert!(
        !has_row(&application, "Broker depth limit")
            && !has_row(&application, "Broker concurrency limit"),
        "an experimental setting is not also a General one"
    );
}

/// A typed cap is held to its Setting's bound before anything is pinned: none
/// at all, or more than the count the Broker keeps can hold, leaves the editor
/// open saying which end was passed, the largest count it can hold is pinned
/// like any other, and Esc leaves the cap where it was.
#[test]
fn a_broker_limit_outside_its_bound_stays_in_the_editor_and_escape_discards_the_edit() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_orchestration_tab(&mut application);
    focus_setting(&mut application, "broker.maxConcurrentSubagents");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    type_terminal_text(&mut application, "0");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a cap of none pins nothing"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("minimum: 1"),
        "and the editor stays open naming the least cap it takes"
    );

    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    type_terminal_text(&mut application, "4294967296");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a cap past what the count holds pins nothing"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("maximum: 4294967295"),
        "and the editor stays open naming the most it can hold"
    );

    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    type_terminal_text(&mut application, "5");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::BrokerMaxConcurrentSubagents {
            value: Some(u32::MAX),
        }),
        "the largest count the broker keeps is pinned like any other"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    type_terminal_text(&mut application, "9");
    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "cancelling pins nothing"
    );
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        !rendered.contains("Subagents at once"),
        "Esc closes the editor: {rendered}"
    );
    assert_eq!(
        shown(&application, "Broker concurrency limit"),
        "10",
        "and leaves the cap where it was"
    );
}

/// The tab bar is a surface the reader can point at, and pointing at a label
/// is the same arrival as walking onto it: the tab that presents the Providers
/// re-reads their Availability however the reader got there — the reader
/// already on it included, because clicking that label is the natural way to
/// ask Shaman to look again after signing in outside it.
#[test]
fn clicking_a_tab_label_switches_to_that_tab() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);

    assert!(
        matches!(
            click_tab(&mut application, "Providers"),
            ApplicationTransition::ListModels(_)
        ),
        "clicking the providers tab arrives on it and reads the providers"
    );
    assert!(
        has_row(&application, "Codex"),
        "and the panel lists that tab's rows"
    );
    let switched = rendered_application_buffer(&application, 80, 15);
    assert_ne!(
        styling(&switched, "Providers"),
        styling(&switched, "General"),
        "with the tab bar drawing the clicked tab as the active one"
    );

    assert!(
        matches!(
            click_tab(&mut application, "Providers"),
            ApplicationTransition::ListModels(_)
        ),
        "clicking the tab already showing asks the providers again"
    );

    assert_eq!(
        click_tab(&mut application, "General"),
        ApplicationTransition::Continue,
        "clicking back to General reads nothing"
    );
    assert!(
        has_row(&application, "Session content width"),
        "and lists the settings that configure no provider"
    );
}

/// A click moves the focus and does nothing else: the row the reader pointed
/// at becomes the one an edit would act on, and the value it carries is left
/// exactly where it was.
#[test]
fn clicking_a_row_selects_it_without_changing_a_value() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);
    assert_eq!(
        focused_key(&application),
        "transcript.defaultFoldPosture",
        "the tab opens focused on its top row"
    );

    assert_eq!(
        click_row(&mut application, "Reasoning visibility"),
        ApplicationTransition::Continue,
        "a click selects, so nothing goes out to the config document"
    );
    assert_eq!(
        focused_key(&application),
        "transcript.reasoningVisibility",
        "the row the reader pointed at is the one an edit would now act on"
    );
    assert_eq!(
        shown(&application, "Reasoning visibility"),
        "hidden",
        "and it is worth exactly what it was worth before the click"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptReasoningVisibility {
            value: Some(ReasoningVisibility::Shown),
        }),
        "and Space still edits the focused setting, wherever the focus came from"
    );
}

/// Every edit runs through the focused row, so a click on a Provider must not
/// be one: it may not turn the Provider off, and it may not stand in for the
/// Enter that steps in onto what the Provider carries.
#[test]
fn clicking_a_provider_row_neither_toggles_it_nor_steps_into_it() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    open_providers_tab(&mut application);

    assert_eq!(
        click_row(&mut application, "Copilot"),
        ApplicationTransition::Continue,
        "no click ever edits a setting"
    );
    assert_eq!(
        focused_key(&application),
        "provider.copilot.enabled",
        "the provider row takes the focus like any other"
    );
    let copilot = row(&application, "Copilot");
    assert!(
        !copilot.contains("disabled"),
        "and the provider is left exactly as it was: {copilot:?}"
    );

    assert_eq!(
        click_row(&mut application, "Codex"),
        ApplicationTransition::Continue,
        "clicking another provider edits nothing either"
    );
    assert_eq!(
        focused_key(&application),
        "provider.codex.enabled",
        "it takes the focus"
    );
    assert!(
        back_line(&application, "Codex").is_none() && has_row(&application, "Claude"),
        "and the keys stay on the providers, because stepping in is Enter's"
    );
}

/// Prose and chrome inside the panel keep clicks inert; outside releases
/// dismiss it, including a press that never became a selection.
#[test]
fn panel_clicks_keep_prose_and_chrome_inert_and_dismiss_outside() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    let buffer = rendered_application_buffer(&application, 80, 15);
    let (tabs_column, tabs_row) = text_position(&buffer, "Providers");
    let (headline_column, headline_row) = text_position(&buffer, "transcript.defaultFoldPosture");
    let (footer_column, footer_row) = text_position(&buffer, "Esc close");
    let listed_row = row_index(
        &rendered_application_rows(&application),
        "Reasoning visibility",
    );
    let before = rendered_application_rows(&application);
    let border = panel_left(&before) as u16;

    for (column, row) in [
        // The gap between two labels.
        (tabs_column + "Providers".len() as u16, tabs_row),
        (headline_column, headline_row),
        (footer_column, footer_row),
        // The box's own left border, beside the tab bar and beside a row.
        (border, tabs_row),
        (border, listed_row as u16),
    ] {
        assert_eq!(
            click(&mut application, column, row),
            ApplicationTransition::Continue,
            "a click at ({column}, {row}) asked something of Shaman"
        );
        assert_eq!(
            rendered_application_rows(&application),
            before,
            "a click at ({column}, {row}) changed the panel"
        );
    }
    assert_eq!(
        click(&mut application, 0, 0),
        ApplicationTransition::Continue
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Settings ─")
    );
}

#[test]
fn the_transcript_tab_marks_each_setting_pinned_or_riding_its_default() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        opening_at(FoldPosture::Expanded),
        &["transcript.defaultFoldPosture"],
    );
    open_transcript_tab(&mut application);

    let fold = shown(&application, "Default fold posture");
    assert_eq!(
        fold, "expanded ●",
        "a setting a config document pins shows its pinned value: {fold:?}"
    );
    let visibility = shown(&application, "Reasoning visibility");
    assert_eq!(
        visibility, "hidden",
        "a setting nothing pins rides its built-in default: {visibility:?}"
    );
    assert_eq!(
        focused_key(&application),
        "transcript.defaultFoldPosture",
        "the focused setting names the key a config document would spell"
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Codex"),
        "a provider is the providers tab's business, not the transcript's"
    );
}

/// The Providers tab is the one place a reader manages Providers, so every
/// built-in Provider holds its place there whatever the reader has done to it:
/// a Provider turned off must stay findable to be turned back on.
#[test]
fn the_providers_tab_lists_every_built_in_provider_by_display_name_whatever_its_enablement() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        without_copilot(),
        &["provider.copilot.enabled"],
    );
    open_providers_tab(&mut application);

    let rows = rendered_application_rows(&application);
    assert!(
        row_index(&rows, "Codex") < row_index(&rows, "Copilot")
            && row_index(&rows, "Copilot") < row_index(&rows, "Claude"),
        "the providers keep the built-in order, named as the reader knows them: {rows:?}"
    );

    let copilot = shown(&application, "Copilot");
    assert_eq!(
        copilot, "disabled ●",
        "the provider the reader turned off says so: {copilot:?}"
    );
    let claude = row(&application, "Claude");
    assert!(
        !claude.contains("disabled") && !claude.ends_with('●'),
        "a provider nothing pins is on, and an enabled provider claims nothing further: {claude:?}"
    );

    let buffer = rendered_application_buffer(&application, 80, 15);
    assert_ne!(
        styling(&buffer, "Copilot"),
        styling(&buffer, "Claude"),
        "the disabled provider's row is dimmed beside the providers still on"
    );
}

#[test]
fn the_providers_tab_prefixes_each_provider_with_its_icon_when_enabled() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        EffectiveSettings {
            appearance: AppearanceSettings {
                show_icons: true,
                ..AppearanceSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["appearance.showIcons"],
    );
    open_providers_tab(&mut application);

    for (provider, icon) in [
        ("Codex", '\u{ec81}'),
        ("Copilot", '\u{ec1e}'),
        ("Claude", '\u{ec82}'),
    ] {
        assert!(
            row(&application, provider).contains(&format!("{icon} {provider}")),
            "the {provider} row carries its provider icon: {:?}",
            row(&application, provider)
        );
    }

    deliver_snapshot(&mut application, EffectiveSettings::default(), &[]);
    for icon in ['\u{ec81}', '\u{ec1e}', '\u{ec82}'] {
        assert!(
            !rendered_application_rows(&application)
                .join("\n")
                .contains(icon),
            "turning Show icons off removes provider icons"
        );
    }
}

#[test]
fn space_on_a_provider_row_toggles_that_providers_enablement() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.codex.enabled");

    let headline = rendered_application_rows(&application).join("\n");
    assert!(
        headline.contains("Whether Shaman offers Codex"),
        "the headline says what the row's one key would do: {headline}"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexEnabled { value: Some(false) }),
        "Space on a provider row turns that provider off"
    );
    assert!(
        !row(&application, "Codex").contains("disabled"),
        "the row waits for the server rather than showing an edit the file has not taken"
    );

    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            snapshot(
                EffectiveSettings {
                    provider: ProviderSettings {
                        codex: CodexSettings {
                            enabled: false,
                            ..CodexSettings::default()
                        },
                        ..ProviderSettings::default()
                    },
                    ..with_all_providers_enabled()
                },
                &["provider.codex.enabled"],
            ),
        )))
        .expect("receive the settings the edit left in force");
    let codex = shown(&application, "Codex");
    assert_eq!(
        codex, "disabled ●",
        "the row follows the refreshed snapshot the edit produced: {codex:?}"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexEnabled { value: Some(true) }),
        "Space turns a provider back on"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::ProviderCodexEnabled { value: None }),
        "and undoing the choice is as easy as making it"
    );
}

/// Availability is a fact about the environment that Shaman re-reads when the
/// reader turns to a surface presenting the Providers themselves, so arriving
/// on the tab asks again — every time, however the reader got there — and
/// leaving asks nothing.
#[test]
fn entering_the_providers_tab_reads_availability_every_time() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);

    open_panel(&mut application);
    assert!(
        matches!(
            press(&mut application, KeyCode::Right, KeyModifiers::NONE),
            ApplicationTransition::ListModels(_)
        ),
        "arriving on the providers tab reads the providers"
    );
    assert_eq!(
        press(&mut application, KeyCode::Left, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "leaving it reads nothing"
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Right, KeyModifiers::NONE),
            ApplicationTransition::ListModels(_)
        ),
        "and coming back reads again rather than trusting what it heard before"
    );

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    open_panel(&mut application);
    assert_eq!(
        press(&mut application, KeyCode::Left, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "wrapping backwards off the first tab lands on one presenting no provider"
    );
    assert_eq!(
        press(&mut application, KeyCode::Left, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Left, KeyModifiers::NONE),
            ApplicationTransition::Continue
        ),
        "crossing Orchestration reads no provider"
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Left, KeyModifiers::NONE),
            ApplicationTransition::Continue
        ),
        "crossing Source Control reads no provider"
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Left, KeyModifiers::NONE),
            ApplicationTransition::Continue
        ),
        "crossing transcript reads no provider"
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Left, KeyModifiers::NONE),
            ApplicationTransition::Continue
        ),
        "crossing Appearance reads no provider"
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Left, KeyModifiers::NONE),
            ApplicationTransition::Continue
        ),
        "crossing Integrations reads no provider"
    );
    assert!(
        matches!(
            press(&mut application, KeyCode::Left, KeyModifiers::NONE),
            ApplicationTransition::ListModels(_)
        ),
        "and reaching the tab from that side is the same arrival"
    );
}

/// A Provider Shaman cannot use names the condition on its row, and spells it
/// out in full with what fixes it where the reader is looking, because every
/// way a Provider can be unavailable is something they fix outside Shaman.
#[test]
fn an_unavailable_provider_names_its_reason_and_the_headline_carries_it_and_its_fix() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);

    deliver_catalog(
        &mut application,
        request,
        &[(
            "codex",
            ProviderCatalogStatus::Unavailable {
                reason: ProviderUnavailability::NotSignedIn,
                message: "The codex CLI holds no credentials".to_owned(),
                fix: "run `codex login`".to_owned(),
            },
        )],
    );

    let codex = shown(&application, "Codex");
    assert_eq!(
        codex, "not signed in",
        "the row names the reason in its value column, and claims no pin: {codex:?}"
    );
    let rows = rendered_application_rows(&application);
    let panel = rows.join("\n");
    let headline = rows
        .iter()
        .position(|line| line.contains("│Not signed in"))
        .unwrap_or_else(|| {
            panic!("the headline names the condition while that row is selected: {panel}")
        });
    assert!(
        rows[headline + 1].contains("The codex CLI holds no credentials run codex login")
            && !is_row_for(&rows[headline + 1], panel_left(&rows), "Codex"),
        "and what it said and what fixes it on the line beneath, as plain text: {panel}"
    );
}

/// A row has room for a Provider's condition and none for what fixes it, so
/// the fix is given whole beneath the headline — wrapped between words, so an
/// install page's address stays unbroken.
#[test]
fn a_providers_fix_is_given_whole_beneath_the_headline_rather_than_on_its_row() {
    const INSTALL_PAGE: &str =
        "https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli";
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            (
                "copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotInstalled,
                    message: "could not launch Copilot CLI server `copilot`: No such file or \
                              directory (os error 2)"
                        .to_owned(),
                    fix: format!("install the Copilot CLI from {INSTALL_PAGE}"),
                },
            ),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);

    let copilot = row(&application, "Copilot");
    assert!(
        copilot.ends_with("not installed") && !copilot.contains("install the"),
        "the row names the condition alone: {copilot:?}"
    );
    let rows = rendered_application_rows(&application);
    let panel = rows.join("\n");
    assert!(
        rows.iter()
            .any(|line| line.contains("could not launch Copilot CLI server")),
        "the headline carries the message: {panel}"
    );
    assert!(
        rows.iter().any(|line| line.contains(INSTALL_PAGE)),
        "and beneath it the whole fix, the address drawn unbroken: {panel}"
    );
    for provider in ["Codex", "Copilot", "Claude"] {
        assert!(
            has_row(&application, provider),
            "the box grows to fit the fix rather than hiding a provider: {panel}"
        );
    }
}

/// The fix beneath the headline copies as it was written, not as the panel
/// wrapped it: an install page's address is copied unbroken, with nothing of
/// the row it began on.
#[test]
fn the_fix_beneath_the_headline_copies_as_one_unbroken_line() {
    const INSTALL_PAGE: &str =
        "https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli";
    let workspace = workspace_dir();
    let mut settings = with_all_providers_enabled();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    let mut application = client_showing(workspace.path(), settings, &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            (
                "copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotInstalled,
                    message: "could not launch `copilot`".to_owned(),
                    fix: format!("install the Copilot CLI from {INSTALL_PAGE}"),
                },
            ),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);

    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "install the Copilot CLI from");
    let address = text_position(&buffer, INSTALL_PAGE);
    assert_eq!(
        address.1,
        start.1 + 1,
        "the address wraps onto a row of its own"
    );
    let end = (address.0 + INSTALL_PAGE.len() as u16 - 1, address.1);
    assert_eq!(
        super::selection::drag(&mut application, start, end),
        ApplicationTransition::CopyToClipboard(
            format!("install the Copilot CLI from {INSTALL_PAGE}").into()
        )
    );
}

/// A panel too small for the whole fix beneath the headline gives up the
/// headline's message, then the start of the fix, before the end of it: every
/// fix ends with the page or command it sends the reader to, so that is what
/// stays on screen, and it copies whole.
#[test]
fn a_panel_too_small_for_the_whole_fix_keeps_its_end_in_view() {
    const INSTALL_PAGE: &str =
        "https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli";
    let workspace = workspace_dir();
    let mut settings = with_all_providers_enabled();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    let mut application = client_showing(workspace.path(), settings, &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            (
                "copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotInstalled,
                    message: "could not launch `copilot`".to_owned(),
                    fix: format!("install the Copilot CLI from {INSTALL_PAGE}"),
                },
            ),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);

    // Twenty-four columns and six rows inside the box.
    let rows = rendered_application_rows_at(&application, 30, 10);
    let screen = rows.join("\n");
    assert!(
        rows.iter().any(|row| row.contains("› Copilot")),
        "the focused row stays on screen: {screen}"
    );
    let buffer = rendered_application_buffer(&application, 30, 10);
    let start = text_position(&buffer, "https://docs.github.com/");
    let tail = text_position(&buffer, "install-copilot-cli");
    let end = (tail.0 + "install-copilot-cli".len() as u16 - 1, tail.1);
    assert_eq!(
        super::selection::drag(&mut application, start, end),
        ApplicationTransition::CopyToClipboard(INSTALL_PAGE.into()),
        "the install page is drawn to its last row and copies whole: {screen}"
    );
}

/// A compatibility warning is guidance rather than Availability: the Provider
/// remains enabled, while its row names the warning and the focused headline
/// explains the action that clears it.
#[test]
fn a_provider_compatibility_warning_is_shown_without_disabling_the_provider() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);
    let message = "Codex CLI 0.149.0 may have compatibility issues; update to \
                   Codex CLI 0.150.1 or newer";

    deliver_catalog(
        &mut application,
        request,
        &[
            (
                "codex",
                ProviderCatalogStatus::Warning {
                    message: message.to_owned(),
                },
            ),
            ("copilot", ProviderCatalogStatus::Fresh),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );

    let codex = row(&application, "Codex");
    assert!(
        codex.contains("warning"),
        "the row names the warning: {codex:?}"
    );
    assert!(
        !codex.contains("disabled") && !codex.contains("incompatible version"),
        "the warning does not claim the provider is unavailable: {codex:?}"
    );
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        panel.contains("compatibility issues") && panel.contains("update"),
        "the focused headline explains the compatibility warning: {panel}"
    );
}

/// The row says only what the reader can act on: a read that failed is worth a
/// word, and a catalog that answered — however long ago — is worth none.
#[test]
fn a_failed_read_says_error_while_a_serving_catalog_says_nothing() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);

    deliver_catalog(
        &mut application,
        request,
        &[
            (
                "codex",
                ProviderCatalogStatus::Failed {
                    message: "the codex CLI answered with no models at all".to_owned(),
                },
            ),
            ("copilot", ProviderCatalogStatus::Fresh),
            (
                "claude",
                ProviderCatalogStatus::Stale {
                    message: "the last refresh timed out".to_owned(),
                },
            ),
        ],
    );

    let codex = row(&application, "Codex");
    assert!(
        codex.contains("error"),
        "the provider whose read failed says so: {codex:?}"
    );
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        panel.contains("answered with no models"),
        "with the whole message in the headline: {panel}"
    );
    let copilot = row(&application, "Copilot");
    assert_eq!(
        copilot, "  Copilot",
        "a fresh catalog leaves nothing after the provider's name: {copilot:?}"
    );
    let claude = row(&application, "Claude");
    assert_eq!(
        claude, "  Claude",
        "and so does a stale one that is still serving what it last read: {claude:?}"
    );
}

/// Reading a Provider's Availability is live work, so it shows a Spinner while
/// it runs and nothing once the answer is in.
#[test]
fn a_provider_shows_a_spinner_while_its_availability_is_being_read() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);

    let reading = rendered_application_rows(&application);
    for provider in ["Codex", "Copilot", "Claude"] {
        assert!(
            reading[row_index(&reading, provider)].contains(SPINNER),
            "every enabled provider is being read: {reading:?}"
        );
    }

    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            ("copilot", ProviderCatalogStatus::Fresh),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains(SPINNER),
        "and the spinner goes the moment the read settles"
    );
}

/// A Provider the reader turned off is one Shaman leaves entirely alone, so its
/// row reports the choice and nothing Shaman would have had to look for.
#[test]
fn a_disabled_provider_is_never_read_and_makes_no_availability_claim() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        without_codex(),
        &["provider.codex.enabled"],
    );
    let request = read_providers_tab(&mut application);

    let codex = row(&application, "Codex");
    assert!(
        codex.contains("disabled") && !codex.contains(SPINNER),
        "no read runs on its behalf, so nothing on its row is live: {codex:?}"
    );

    deliver_catalog(
        &mut application,
        request,
        &[(
            "codex",
            ProviderCatalogStatus::Unavailable {
                reason: ProviderUnavailability::NotSignedIn,
                message: "the codex CLI is not signed in".to_owned(),
                fix: "fix the CLI".to_owned(),
            },
        )],
    );
    let codex = row(&application, "Codex");
    assert!(
        !codex.contains("not signed in") && !codex.contains("error"),
        "and its row claims nothing about a provider Shaman has not consulted: {codex:?}"
    );
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        !panel.contains("not signed in"),
        "the headline says nothing of it either: {panel}"
    );
}

/// The listing is the one thing asked of every Provider at once, so a listing
/// that never came back is every asked-about Provider's failed read.
#[test]
fn a_listing_that_never_came_back_leaves_every_asked_about_provider_in_error() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        without_codex(),
        &["provider.codex.enabled"],
    );
    let request = read_providers_tab(&mut application);

    application
        .handle_event(ApplicationEvent::ModelListingFailed {
            request,
            error: "the Shaman server closed the connection mid-listing".to_owned(),
        })
        .expect("hear that the read never came back");

    for provider in ["Copilot", "Claude"] {
        let row = row(&application, provider);
        assert!(
            row.contains("error") && !row.contains(SPINNER),
            "the provider asked about has its answer, such as it is: {row:?}"
        );
    }
    let codex = row(&application, "Codex");
    assert!(
        !codex.contains("error"),
        "and the one nothing was asked about is untouched by the failure: {codex:?}"
    );
    let disabled_headline = rendered_application_rows(&application).join("\n");
    assert!(
        !disabled_headline.contains("closed the connection"),
        "nor does the headline speak for it while its row is the focused one: {disabled_headline}"
    );

    // Down from the disabled Provider onto one the read did ask about.
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        panel.contains("closed the connection"),
        "the headline says what went wrong for the row the reader is on: {panel}"
    );
}

/// A read is a question this arrival asked, so only its own answer settles it:
/// a reader who stepped away and back has asked again, and the answer they left
/// behind must not stand in for the one they are waiting on.
#[test]
fn an_answer_to_a_superseded_read_settles_nothing() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let abandoned = read_providers_tab(&mut application);

    press(&mut application, KeyCode::Left, KeyModifiers::NONE);
    let ApplicationTransition::ListModels(awaited) =
        press(&mut application, KeyCode::Right, KeyModifiers::NONE)
    else {
        panic!("coming back asks again");
    };

    deliver_catalog(
        &mut application,
        abandoned,
        &[("codex", ProviderCatalogStatus::Fresh)],
    );
    assert!(
        row(&application, "Codex").contains(SPINNER),
        "the read in force is still out, whatever the abandoned one came back with"
    );

    deliver_catalog(
        &mut application,
        awaited,
        &[("codex", ProviderCatalogStatus::Fresh)],
    );
    assert!(
        !row(&application, "Codex").contains(SPINNER),
        "and its own answer is what settles it"
    );
}

/// A read that comes back saying nothing about a Provider has still come back:
/// the row reports that rather than waiting on an answer already given.
#[test]
fn a_provider_the_answer_passes_over_stops_waiting_and_says_so() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);

    deliver_catalog(
        &mut application,
        request,
        &[("codex", ProviderCatalogStatus::Fresh)],
    );
    let claude = row(&application, "Claude");
    assert!(
        claude.contains("error") && !claude.contains(SPINNER),
        "a provider the answer never named is answered badly, not still being read: {claude:?}"
    );
}

/// Turning a Provider off takes back everything Shaman had found out about it:
/// the row goes quiet, and so must the headline above it, which is the other
/// place a Provider speaks.
#[test]
fn turning_a_provider_off_after_a_read_silences_its_row_and_the_headline() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[(
            "codex",
            ProviderCatalogStatus::Unavailable {
                reason: ProviderUnavailability::NotSignedIn,
                message: "the codex CLI is not signed in".to_owned(),
                fix: "fix the CLI".to_owned(),
            },
        )],
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("not signed in"),
        "the provider has something to say while it is on"
    );

    deliver_snapshot(
        &mut application,
        without_codex(),
        &["provider.codex.enabled"],
    );
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        !panel.contains("not signed in"),
        "and nothing at all once it is one Shaman leaves entirely alone: {panel}"
    );
    let codex = row(&application, "Codex");
    assert!(
        codex.contains("disabled"),
        "which is all the row reports: {codex:?}"
    );
}

/// The line a narrow panel heads a Provider's own Settings with, which names
/// the Provider beside the way back to the Providers.
fn back_line(application: &Application, provider: &str) -> Option<String> {
    let rows = rendered_application_rows(application);
    let left = panel_left(&rows);
    rows.iter()
        .map(|row| inside(row, left).trim_end())
        .find(|row| row.starts_with(&format!("‹ {provider}")))
        .map(str::to_owned)
}

/// Enter is the Providers tab's one structural key: it steps the keys from a
/// Provider's row onto the Settings it carries beyond its Enablement, which a
/// narrow panel, having no pane to list them in, lists in the Providers'
/// place beneath a line naming the Provider. Esc steps back out rather than
/// closing the panel.
#[test]
fn enter_lists_a_providers_own_settings_in_a_narrow_panel_and_esc_steps_back_out() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.codex.enabled");
    assert!(
        !has_row(&application, "Reasoning summary"),
        "a provider's own settings are no rows of the list of providers"
    );
    let footer = rendered_application_rows(&application).join("\n");
    assert!(
        footer.contains("Space disable · Enter Codex's settings · Left/Right tabs")
            && footer.contains("Esc close"),
        "the provider's row teaches what its keys do to it: {footer}"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let rows = rendered_application_rows(&application);
    let screen = rows.join("\n");
    let back = back_line(&application, "Codex")
        .unwrap_or_else(|| panic!("the settings are headed by the provider they are: {screen}"));
    assert!(
        back.ends_with(SPINNER),
        "with the provider's condition where its row would have said it: {back:?}"
    );
    for provider in ["Copilot", "Claude"] {
        assert!(
            !has_row(&application, provider),
            "the provider's own settings stand in the providers' place: {screen}"
        );
    }
    assert_eq!(
        row_index(&rows, "Reasoning summary"),
        rendered_row(&rows, "‹ Codex") + 1,
        "{screen}"
    );
    for (label, value) in [
        ("Reasoning summary", "auto"),
        ("Approval policy", "on-request"),
        ("Sandbox mode", "workspace-write"),
    ] {
        assert_eq!(
            shown(&application, label),
            value,
            "each an ordinary setting row, value and provenance alike: {screen}"
        );
    }
    assert!(
        row(&application, "Reasoning summary").starts_with("› "),
        "the keys land on the first of them: {screen}"
    );
    assert_eq!(
        focused_key(&application),
        "provider.codex.reasoningSummary",
        "and the headline says what it does"
    );
    assert!(
        screen.contains("Space change · Ctrl+D reset · Esc back") && !screen.contains("Left/Right"),
        "the footer teaches only what the keys do here: {screen}"
    );

    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(
        has_row(&application, "Copilot") && back_line(&application, "Codex").is_none(),
        "Esc steps back out to the providers rather than closing the panel"
    );
    assert_eq!(focused_key(&application), "provider.codex.enabled");

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Settings ─"),
        "and Esc on the providers closes it"
    );
}

/// Left and Tab are the other ways out of a Provider's own Settings, the way
/// Esc is: from there, neither walks the tab bar.
#[test]
fn left_and_tab_step_back_out_of_a_providers_settings_instead_of_moving_on() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.claude.enabled");

    for code in [KeyCode::Left, KeyCode::Tab] {
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(focused_key(&application), "provider.claude.permissionMode");
        assert_eq!(
            press(&mut application, code, KeyModifiers::NONE),
            ApplicationTransition::Continue,
            "{code:?} read no providers, so walked no tab"
        );
        assert_eq!(
            focused_key(&application),
            "provider.claude.enabled",
            "{code:?} steps back out onto the provider"
        );
    }
    assert_eq!(
        press(&mut application, KeyCode::Right, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "Right on the providers walks on to the next tab"
    );
    assert!(!has_row(&application, "Claude"));

    // The command Esc stands for on the rows still means what it says,
    // wherever the keys are.
    click_tab(&mut application, "Providers");
    focus_setting(&mut application, "provider.claude.enabled");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    invoke(
        &mut application,
        CommandId::InvokeSemantic(SemanticCommandId::SettingsClose),
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("Settings ─"),
        "closing the panel by its command closes it from a provider's own settings too"
    );
}

/// A Provider's own Setting is edited as any other is: the focus walks onto
/// it, Space cycles its value, Ctrl+D takes its pin out, and its provenance
/// follows the refreshed snapshot.
#[test]
fn a_providers_own_setting_walks_cycles_and_resets_like_any_other_row() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.codex.enabled");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        focused_key(&application),
        "provider.codex.reasoningSummary",
        "Down walks the provider's own settings, wrapping past the last onto the first"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexReasoningSummary {
            value: Some(ReasoningSummaryDetail::Concise),
        }),
        "Space cycles the focused setting on from the value in force"
    );

    deliver_snapshot(
        &mut application,
        EffectiveSettings {
            provider: ProviderSettings {
                codex: CodexSettings {
                    reasoning_summary: ReasoningSummaryDetail::Concise,
                    ..CodexSettings::default()
                },
                ..ProviderSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["provider.codex.reasoningSummary"],
    );
    let summary = shown(&application, "Reasoning summary");
    assert_eq!(
        summary, "concise ●",
        "the row follows the refreshed snapshot the edit produced: {summary:?}"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::ProviderCodexReasoningSummary { value: None }),
        "and Ctrl+D unpins it as it would any other setting"
    );

    deliver_snapshot(
        &mut application,
        EffectiveSettings {
            provider: ProviderSettings {
                codex: CodexSettings {
                    reasoning_summary: ReasoningSummaryDetail::None,
                    ..CodexSettings::default()
                },
                ..ProviderSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["provider.codex.reasoningSummary"],
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexReasoningSummary {
            value: Some(ReasoningSummaryDetail::Auto),
        }),
        "a setting on its last value wraps to the first, like every other"
    );
}

/// A Provider's own Settings are its further Settings and nothing else: its
/// Enablement is what the Provider's row already says, so listing it among
/// them would give the reader two rows for one value.
#[test]
fn a_providers_enablement_never_appears_among_its_own_settings() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_providers_tab(&mut application);

    for provider in ["Codex", "Copilot", "Claude"] {
        let pane = pane(&application);
        assert!(
            !pane.iter().any(|row| row.contains("Provider")),
            "the {provider} pane lists no enablement among its settings: {pane:#?}"
        );
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
        let rows = rendered_application_rows(&application);
        let left = panel_left(&rows);
        assert!(
            !rows
                .iter()
                .any(|row| is_row_for(row, left, &format!("{provider} provider"))),
            "nor does the {provider} drill-in: {rows:#?}"
        );
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
        press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    }
}

/// Where the keys stand is view state the panel forgets: a reader returning to
/// the panel meets the same short list of Providers every time rather than
/// whatever they had stepped into.
#[test]
fn the_keys_are_back_on_the_providers_each_time_the_panel_opens() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.codex.enabled");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert!(back_line(&application, "Codex").is_some());

    invoke(
        &mut application,
        CommandId::InvokeSemantic(SemanticCommandId::SettingsClose),
    );
    open_providers_tab(&mut application);
    assert!(
        back_line(&application, "Codex").is_none() && has_row(&application, "Claude"),
        "the reopened panel lists the providers"
    );
    assert_eq!(focused_key(&application), "provider.codex.enabled");
}

/// Enablement governs what Shaman does with a Provider, not whether the reader
/// may configure it: a Provider turned off says so where it is accounted for,
/// still lists its Settings, and they take the edits that apply when it is
/// turned back on.
#[test]
fn a_disabled_providers_pane_says_so_and_its_settings_stay_editable() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        without_codex(),
        &["provider.codex.enabled"],
    );
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.codex.enabled");
    assert_eq!(
        shown(&application, "Codex"),
        "disabled ●",
        "the provider is one the reader turned off"
    );

    let details = pane(&application);
    assert_eq!(details[0], "Codex disabled", "{details:#?}");
    assert!(
        pane_text(&application).contains("Shaman leaves Codex entirely alone until you enable it."),
        "{details:#?}"
    );
    pane_row(&details, "Reasoning summary auto");
    pane_row(&details, "Sandbox mode workspace-write");
    let footer = rendered_application_rows(&application).join("\n");
    assert!(
        footer.contains("Space enable · Enter Codex's settings"),
        "Space would turn it back on: {footer}"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(shaman::protocol::CodexApprovalPolicy::Never),
        }),
        "and whose settings are edited as they would be were it enabled"
    );
}

/// The Providers tab is one row per Provider, each ending on its condition in
/// the column a Setting's row ends on its value in, and nothing more: no
/// Setting of a Provider's own, and no affordance standing for one.
#[test]
fn each_provider_row_ends_on_its_condition_in_the_value_column() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        without_codex(),
        &["provider.codex.enabled"],
    );
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            (
                "copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "Copilot holds no credentials".to_owned(),
                    fix: "run `copilot login`".to_owned(),
                },
            ),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );

    let rows = rendered_application_rows(&application);
    let left = panel_left(&rows);
    let listed = rows
        .iter()
        // The status line stands below the panel.
        .take(rows.len() - 1)
        .map(|row| inside(row, left))
        .filter(|row| row.starts_with("› ") || row.starts_with("  "))
        .filter(|row| !row.trim().is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        listed.len(),
        6,
        "one row per native provider and the three ways to add more: {rows:#?}"
    );
    assert_eq!(shown(&application, "Codex"), "disabled ●");
    assert_eq!(
        shown(&application, "Copilot"),
        "not signed in",
        "a provider Shaman cannot use names why in the column, its fix left to \
         where the reader is looking: {rows:#?}"
    );
    assert_eq!(
        row(&application, "Claude"),
        "  Claude",
        "an enabled provider still serving its catalog says nothing more than its name"
    );
    let column = |label: &str, value: &str| {
        let row = &listed[row_index_inside(&listed, label)];
        row[..row.find(value).expect("the row shows its condition")]
            .chars()
            .count()
    };
    assert_eq!(
        column("Codex", "disabled"),
        column("Copilot", "not signed in"),
        "the conditions stand in one column: {listed:#?}"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.contains('▸') || row.contains('▾')),
        "{rows:#?}"
    );
    let buffer = rendered_application_buffer(&application, 80, 15);
    assert_ne!(
        styling(&buffer, "not signed in"),
        styling(&buffer, "Copilot"),
        "a condition to fix stands out from the provider it is about"
    );
}

/// A wide panel accounts for the focused Provider in its pane: its name and
/// whether it is on, then its own Settings listed as the panel lists rows,
/// then the one among them focus picks out in detail.
#[test]
fn a_wide_panel_accounts_for_the_focused_provider_and_its_own_settings() {
    let workspace = workspace_dir();
    let mut settings = with_all_providers_enabled();
    settings.provider.codex.sandbox_mode = shaman::protocol::CodexSandboxMode::ReadOnly;
    let mut application =
        client_showing(workspace.path(), settings, &["provider.codex.sandboxMode"]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            ("copilot", ProviderCatalogStatus::Fresh),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );

    let details = pane(&application);
    assert_eq!(details[0], "Codex enabled", "{details:#?}");
    assert_eq!(details[1], "provider.codex.enabled", "{details:#?}");
    let summary = pane_row(&details, "Reasoning summary auto");
    assert_eq!(
        &details[summary + 1..summary + 3],
        ["Approval policy on-request", "Sandbox mode read-only ●"],
        "the provider's own settings, each with its value and a pin's mark, and no \
         condition led with for a provider with nothing to report: {details:#?}"
    );
    assert_eq!(summary, 3, "{details:#?}");
    pane_row(&details, "provider.codex.reasoningSummary");
    assert!(
        pane_text(&application).contains(
            "provider.codex.reasoningSummary How much reasoning summary detail each turn \
             asks Codex for"
        ),
        "then the first of them in detail: {details:#?}"
    );
    pane_row(&details, "● auto default");
    pane_row(&details, "Applies on the server");
    pane_row(&details, "Sidekicks read and change");

    let (list, _) = split_panel(&application);
    assert!(list[0].starts_with("› Codex"), "{list:#?}");
    assert!(
        !list.iter().any(|row| row.contains("Reasoning summary")),
        "the list holds the providers alone: {list:#?}"
    );
    let footer = rendered_application_rows_at(&application, WIDE.0, WIDE.1).join("\n");
    assert!(
        footer.contains(
            "Space disable · Enter Codex's settings · Left/Right tabs · Ctrl+D reset · b browse · \
             a add · u updates · Esc close"
        ),
        "{footer}"
    );

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let details = pane(&application);
    assert_eq!(details[0], "Copilot enabled", "the pane follows focus");
    pane_row(&details, "Permissions auto");
    pane_row(&details, "provider.copilot.permissions");
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let details = pane(&application);
    assert_eq!(details[0], "Claude enabled");
    pane_row(&details, "Permission mode auto");
}

/// Enter moves the keys into the pane, which reads as the side that has them:
/// its rule and the Provider's name take the accent, its focused row is drawn
/// as the keys', and the Provider's row in the list dims to the row they come
/// back to. Up and Down walk the pane, Space and Ctrl+D edit what they stand
/// on, and Esc, Left and Tab bring the keys back.
#[test]
fn enter_moves_the_keys_into_the_pane_where_they_edit_and_esc_brings_them_back() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            ("copilot", ProviderCatalogStatus::Fresh),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    let on_list = rendered_application_buffer(&application, WIDE.0, WIDE.1);

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let details = pane(&application);
    pane_row(&details, "› Reasoning summary auto");
    let in_pane = rendered_application_buffer(&application, WIDE.0, WIDE.1);
    assert_eq!(
        styling(&in_pane, "› Reasoning summary"),
        styling(&on_list, "› Codex"),
        "the pane's focused row is drawn as the keys' row"
    );
    assert_ne!(
        styling(&in_pane, "Codex  "),
        styling(&on_list, "› Codex"),
        "and the provider's row no longer is"
    );
    // Read beside the Enablement key the heading stands over: the Provider's
    // name above it, and the pane's rule two columns to its left.
    let drawn_at = |buffer: &Buffer, across: i32, down: i32| {
        let (column, row) = text_position(buffer, "provider.codex.enabled");
        let column = u16::try_from(i32::from(column) + across).expect("inside the buffer");
        let row = u16::try_from(i32::from(row) + down).expect("inside the buffer");
        buffer.cell((column, row)).expect("inside the buffer").fg
    };
    assert_ne!(
        drawn_at(&in_pane, 0, -1),
        drawn_at(&on_list, 0, -1),
        "the pane's heading reads as focused"
    );
    assert_ne!(
        drawn_at(&in_pane, -2, 0),
        drawn_at(&on_list, -2, 0),
        "and so does its rule"
    );
    let footer = rendered_application_rows_at(&application, WIDE.0, WIDE.1).join("\n");
    assert!(
        footer.contains("Space change · Ctrl+D reset · Esc back") && !footer.contains("Esc close"),
        "the footer teaches the keys the pane answers to: {footer}"
    );

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let details = pane(&application);
    pane_row(&details, "› Approval policy on-request");
    pane_row(&details, "provider.codex.approvalPolicy");
    assert!(
        split_panel(&application).0[0].starts_with("  Codex"),
        "the keys are off the list"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(shaman::protocol::CodexApprovalPolicy::Never),
        }),
        "Space edits the setting the pane has the keys on"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::ProviderCodexApprovalPolicy { value: None })
    );

    for code in [KeyCode::Esc, KeyCode::Left, KeyCode::Tab] {
        press(&mut application, code, KeyModifiers::NONE);
        assert!(
            split_panel(&application).0[0].starts_with("› Codex"),
            "{code:?} brings the keys back to the provider"
        );
        let details = pane(&application);
        pane_row(&details, "Approval policy on-request");
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
        pane_row(&pane(&application), "› Approval policy on-request");
    }
}

/// Hopping to the Providers tab to turn something on and back is a round trip
/// a reader makes mid-edit, so neither tab may forget where they were.
#[test]
fn each_tab_keeps_its_own_selected_row_while_the_panel_is_open() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "sidebar.initialScope");

    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    focus_setting(&mut application, "provider.copilot.enabled");

    press(&mut application, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(
        focused_key(&application),
        "sidebar.initialScope",
        "General is where the reader left it"
    );
    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(
        focused_key(&application),
        "provider.copilot.enabled",
        "and so is providers"
    );
}

#[test]
fn reopening_the_panel_starts_at_the_first_tab_and_its_top_row() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    press(&mut application, KeyCode::Right, KeyModifiers::NONE);
    focus_setting(&mut application, "provider.claude.enabled");
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);

    open_panel(&mut application);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("› Software update"),
        "the panel opens on the first tab's top row, remembering nothing"
    );
    let reopened = rendered_application_buffer(&application, 80, 15);
    assert_ne!(
        styling(&reopened, "General"),
        styling(&reopened, "Providers"),
        "with General active again"
    );
}

#[test]
fn choosing_a_value_pins_it_and_the_row_follows_the_refreshed_snapshot() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    let transition = press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE);
    assert_eq!(
        transition,
        MutatesSetting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        }),
        "choosing a value emits its set mutation immediately"
    );
    assert_eq!(
        shown(&application, "Default fold posture"),
        "folded",
        "the row waits for the server rather than showing an edit the file has not taken"
    );

    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            snapshot(
                opening_at(FoldPosture::Expanded),
                &["transcript.defaultFoldPosture"],
            ),
        )))
        .expect("receive the settings the edit left in force");
    assert_eq!(
        shown(&application, "Default fold posture"),
        "expanded ●",
        "the row reflects the refreshed snapshot the edit produced"
    );
}

#[test]
fn session_content_width_row_spells_maxima_and_space_selects_fill() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");

    assert_eq!(
        shown(&application, "Session content width"),
        "max 80 columns",
        "the built-in maximum is visible as a default"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Fill),
        }),
        "Space selects the setting's named fill choice"
    );

    deliver_snapshot(
        &mut application,
        with_content_width(SessionContentWidth::Maximum(132)),
        &["session.contentWidth"],
    );
    assert_eq!(
        shown(&application, "Session content width"),
        "max 132 columns ●",
        "an arbitrary maximum is spelled distinctly from its provenance"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::SessionContentWidth { value: None }),
        "the existing reset action removes the width pin"
    );
}

#[test]
fn session_content_width_opens_a_numeric_editor_prefilled_from_the_active_maximum() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_content_width(SessionContentWidth::Maximum(132)),
        &["session.contentWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");

    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "opening an editor is local presentation state"
    );
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Maximum columns") && rendered.contains("132"),
        "the numeric editor opens over the panel with the active maximum prefilled: {rendered}"
    );
}

#[test]
fn sidebar_width_at_launch_uses_the_numeric_editor_and_typed_mutation() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_sidebar_width(48),
        &["sidebar.initialWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "sidebar.initialWidth");

    assert_eq!(
        shown(&application, "Sidebar width at launch"),
        "48 columns ●",
        "the active width is shown in General"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Columns at launch") && rendered.contains("48"),
        "Enter opens the numeric editor prefilled from the effective setting: {rendered}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('6'), KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('0'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::SidebarInitialWidth { value: Some(60) })
    );
}

#[test]
fn aside_width_at_launch_uses_the_numeric_editor_and_typed_mutation() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_aside_width(48),
        &["aside.initialWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "aside.initialWidth");

    assert_eq!(
        shown(&application, "Aside width at launch"),
        "48 columns ●",
        "the active width is shown in General"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Columns at launch") && rendered.contains("48"),
        "Enter opens the numeric editor prefilled from the effective setting: {rendered}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('2'), KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('3'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a width below the columns' floor is refused rather than written"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('4'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::AsideInitialWidth { value: Some(24) })
    );
}

#[test]
fn a_valid_numeric_edit_emits_a_typed_mutation_and_waits_for_the_refreshed_snapshot() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_content_width(SessionContentWidth::Maximum(132)),
        &["session.contentWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('2'), KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('0'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Maximum(120)),
        }),
        "Enter applies the edited number through the setting's typed mutation"
    );
    assert_eq!(
        shown(&application, "Session content width"),
        "max 132 columns ●",
        "the row waits for the refreshed settings snapshot"
    );

    deliver_snapshot(
        &mut application,
        with_content_width(SessionContentWidth::Maximum(120)),
        &["session.contentWidth"],
    );
    assert_eq!(
        shown(&application, "Session content width"),
        "max 120 columns ●",
        "the refreshed snapshot moves the row to the accepted maximum"
    );
}

/// One Setting holds both the threshold and the word that suspends it, the way
/// `session.contentWidth` holds both a maximum and `fill`: Space steps onto the
/// named value, and the numeric editor chooses any of the rest.
#[test]
fn the_auto_settle_row_spells_its_threshold_and_space_turns_settling_off() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "sidebar.autoSettle");

    assert_eq!(
        shown(&application, "Settle idle sessions"),
        "3 days",
        "the built-in threshold is visible as a default: {:?}",
        row(&application, "Settle idle sessions")
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::SidebarAutoSettle {
            value: Some(AutoSettle::Off),
        }),
        "Space selects the setting's one named choice"
    );

    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "opening an editor is local presentation state"
    );
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Days idle") && rendered.contains('3'),
        "the numeric editor opens prefilled with the threshold in force: {rendered}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Char('7'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::SidebarAutoSettle {
            value: Some(AutoSettle::Idle(7)),
        }),
        "Enter applies the edited number through the setting's typed mutation"
    );
}

#[test]
fn invalid_numeric_input_stays_open_with_the_settings_validation_explanation() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "incomplete input produces no mutation"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("minimum: 50"),
        "incomplete input keeps the editor open with its concise explanation"
    );

    press(&mut application, KeyCode::Char('4'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a number below the minimum produces no mutation"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("minimum: 50"),
        "a number below the minimum remains editable with the same explanation"
    );
}

#[test]
fn fill_has_no_hidden_maximum_and_cancel_discards_the_numeric_edit() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_content_width(SessionContentWidth::Maximum(132)),
        &["session.contentWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Fill),
        })
    );
    deliver_snapshot(
        &mut application,
        with_content_width(SessionContentWidth::Fill),
        &["session.contentWidth"],
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let opened = rendered_application_rows(&application).join("\n");
    assert!(
        opened.contains("Maximum columns") && opened.contains("80"),
        "Fill opens from the setting's useful default rather than hidden state: {opened}"
    );
    press(&mut application, KeyCode::Char('9'), KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "cancelling produces no mutation"
    );
    assert_eq!(
        shown(&application, "Session content width"),
        "fill ●",
        "cancelling returns to the unchanged panel"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let reopened = rendered_application_rows(&application).join("\n");
    assert!(
        reopened.contains("Maximum columns") && reopened.contains("80"),
        "reopening from fill forgets the cancelled number: {reopened}"
    );
}

#[test]
fn numeric_editor_commands_can_be_invoked_semantically() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    for command in [
        SemanticCommandId::SettingsNumericDeleteBackward,
        SemanticCommandId::SettingsNumericDeleteBackward,
        SemanticCommandId::SettingsNumericInsert(NumericDigit::Five),
        SemanticCommandId::SettingsNumericInsert(NumericDigit::Zero),
    ] {
        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    command,
                )))
                .expect("invoke a numeric editor command"),
            ApplicationTransition::Continue
        );
    }
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::SettingsNumericApply,
            )))
            .expect("apply a numeric edit semantically"),
        MutatesSetting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Maximum(50)),
        }),
        "plugins and future pointer behavior reach the same typed mutation as the keyboard"
    );
}

#[test]
fn closing_the_settings_panel_also_closes_its_numeric_editor() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SettingsClose,
        )))
        .expect("close the settings panel through its semantic command");
    let closed = rendered_application_rows(&application).join("\n");
    assert!(
        !closed.contains("Maximum columns") && !closed.contains(" Settings "),
        "closing the owner leaves no invisible numeric editor behind: {closed}"
    );

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::SettingsNumericInsert(NumericDigit::Nine),
            )))
            .expect("invoke stale editor input after the panel closed"),
        ApplicationTransition::Continue,
        "input aimed at the closed editor changes nothing"
    );
}

#[test]
fn a_numeric_editor_hidden_by_a_newer_overlay_accepts_no_input() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    assert!(
        matches!(
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    SemanticCommandId::ModelList,
                )))
                .expect("open the model picker over the numeric editor"),
            ApplicationTransition::ListModels(_)
        ),
        "the newer overlay opens"
    );
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SettingsNumericInsert(NumericDigit::Nine),
        )))
        .expect("aim numeric input at the hidden editor");
    application
        .handle_event(ApplicationEvent::Command(CommandId::CloseModelPicker))
        .expect("close the newer overlay");

    for command in [
        SemanticCommandId::SettingsNumericDeleteBackward,
        SemanticCommandId::SettingsNumericDeleteBackward,
        SemanticCommandId::SettingsNumericInsert(NumericDigit::Five),
        SemanticCommandId::SettingsNumericInsert(NumericDigit::Zero),
    ] {
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                command,
            )))
            .expect("edit the visible numeric editor");
    }
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::SettingsNumericApply,
            )))
            .expect("apply after the newer overlay closes"),
        MutatesSetting(SettingMutation::SessionContentWidth {
            value: Some(SessionContentWidth::Maximum(50)),
        }),
        "the editor did not accept input while another overlay hid it"
    );
}

/// Space is the one change key, and it only ever steps forward: a Setting
/// holding its last value wraps to the first rather than stopping.
#[test]
fn space_cycles_a_setting_forward_and_wraps_past_the_last_value() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                reasoning_visibility: ReasoningVisibility::Shown,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.reasoningVisibility"],
    );
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.reasoningVisibility");

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptReasoningVisibility {
            value: Some(ReasoningVisibility::Hidden),
        }),
        "stepping on from the last value wraps to the first"
    );
}

/// This machine is a scope only beside another one, so the row steps past it
/// until a Remote is paired.
#[test]
fn the_sidebar_scope_row_offers_this_machine_only_while_a_remote_is_paired() {
    let workspace = workspace_dir();
    for (remotes, cycle) in [
        (
            Vec::new(),
            vec![SidebarScope::CurrentWorkspace, SidebarScope::AllWorkspaces],
        ),
        (
            vec![crate::tui_rendering::support::remote_granting(
                "studio", None,
            )],
            vec![
                SidebarScope::ThisMachine,
                SidebarScope::CurrentWorkspace,
                SidebarScope::AllWorkspaces,
            ],
        ),
    ] {
        let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
        crate::tui_rendering::support::deliver_remotes(&mut application, remotes);
        open_panel(&mut application);
        focus_setting(&mut application, "sidebar.initialScope");

        let details = pane(&application);
        assert_eq!(
            details.contains(&"○ this_machine".to_owned()),
            cycle.contains(&SidebarScope::ThisMachine),
            "the pane lists what the row steps through: {details:#?}"
        );
        for next in cycle {
            assert_eq!(
                press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
                MutatesSetting(SettingMutation::SidebarInitialScope { value: Some(next) })
            );
            deliver_snapshot(
                &mut application,
                with_sidebar_scope(next),
                &["sidebar.initialScope"],
            );
        }
    }
}

#[test]
fn the_aside_rows_stand_in_general_beside_the_sidebars_and_visibility_cycles() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "aside.initialVisibility");

    let rows = rendered_application_rows(&application);
    assert!(
        row_index(&rows, "Settle idle sessions") < row_index(&rows, "Aside at launch"),
        "the aside's settings follow the sidebar's on the General tab: {rows:?}"
    );
    assert_eq!(
        shown(&application, "Aside at launch"),
        "shown",
        "the aside begins shown unless a setting says otherwise"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::AsideInitialVisibility {
            value: Some(AsideVisibility::Hidden),
        })
    );

    focus_setting(&mut application, "aside.initialWidth");
    assert_eq!(
        shown(&application, "Aside width at launch"),
        "40 columns",
        "and begins 40 columns wide"
    );
}

/// Enter opens a row onto what it stands for and never edits, so on a row
/// standing for nothing to open — a General Setting cycled through words, or
/// one of a Provider's own Settings — it changes neither the shape of the
/// panel nor any value.
#[test]
fn enter_never_edits_a_value_and_opens_nothing_on_a_row_that_stands_for_nothing() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "Enter edited a transcript setting"
    );
    assert_eq!(
        shown(&application, "Default fold posture"),
        "folded",
        "every setting stays exactly where it was"
    );

    application
        .handle_event(ApplicationEvent::SettingMutationFailed {
            request: SettingRequest::new(),
            error: "Config document \"shaman.jsonc\" is not valid JSONC".to_owned(),
        })
        .expect("hear that an edit never landed");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("not valid JSONC"),
        "a key that does nothing takes nothing away, the standing complaint included"
    );

    click_tab(&mut application, "Providers");
    focus_setting(&mut application, "provider.codex.enabled");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let stepped_in = rendered_application_rows(&application);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "Enter edited one of a provider's own settings"
    );
    assert_eq!(
        rendered_application_rows(&application),
        stepped_in,
        "a provider's own setting has nothing further to step into"
    );
}

#[test]
fn resetting_a_pinned_setting_unpins_it_and_the_row_returns_to_the_default() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        opening_at(FoldPosture::Expanded),
        &["transcript.defaultFoldPosture"],
    );
    open_transcript_tab(&mut application);

    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::TranscriptDefaultFoldPosture { value: None }),
        "the reset action emits the unset mutation"
    );
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            snapshot(EffectiveSettings::default(), &[]),
        )))
        .expect("receive the settings the reset left in force");
    assert_eq!(
        shown(&application, "Default fold posture"),
        "folded",
        "the row returns to the built-in default, unmarked as pinned"
    );
}

#[test]
fn resetting_a_setting_unpins_it_whether_or_not_the_panel_thinks_it_is_pinned() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::TranscriptDefaultFoldPosture { value: None }),
        "the reset always asks the server to unpin, because the file is the server's to know"
    );
}

#[test]
fn an_edit_the_server_refuses_says_so_and_leaves_the_row_where_it_was() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);
    // The row the refusal is about is also one with something of its own to
    // say, so the complaint has to outrank it.
    deliver_catalog(
        &mut application,
        request,
        &[(
            "codex",
            ProviderCatalogStatus::Unavailable {
                reason: ProviderUnavailability::NotInstalled,
                message: "the codex CLI is not on PATH".to_owned(),
                fix: "fix the CLI".to_owned(),
            },
        )],
    );
    press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE);

    application
        .handle_event(ApplicationEvent::SettingMutationFailed {
            request: SettingRequest::new(),
            error: "Config document \"shaman.jsonc\" is not valid JSONC".to_owned(),
        })
        .expect("hear that the edit never landed");
    let panel = rendered_application_rows(&application).join("\n");
    assert!(
        panel.contains("not valid JSONC"),
        "the panel says why the config document did not change: {panel}"
    );
    assert!(
        !row(&application, "Codex").contains("disabled"),
        "a refused edit leaves the provider exactly where it was"
    );

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("not valid JSONC"),
        "the complaint does not outlive the attempt that earned it"
    );
}

/// The panel is driven by semantic command IDs so other surfaces can invoke
/// the same behaviors, which means an edit command can arrive from somewhere
/// the panel is not. None of them may reach a Setting the reader never opened.
#[test]
fn an_edit_command_invoked_while_the_panel_is_closed_touches_no_setting() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);

    for command in [
        SemanticCommandId::SettingsValueCycle,
        SemanticCommandId::SettingsReset,
    ] {
        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    command
                )))
                .expect("invoke a settings command with the panel closed"),
            ApplicationTransition::Continue,
            "{command:?} edited a setting with no panel open"
        );
    }
}

/// A Provider's own Setting listed in the Providers' place is an ordinary row,
/// so the pointer reaches it as it reaches any other — and no more than any
/// other: the value stays where it was until the reader edits it from the
/// keyboard. The line naming the Provider stands for its row among the
/// Providers, so pointing at it goes back to them.
#[test]
fn clicking_a_providers_own_setting_in_a_narrow_panel_focuses_it_without_editing() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.codex.enabled");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        click_row(&mut application, "Reasoning summary"),
        ApplicationTransition::Continue,
        "a provider's own setting is selected by a click, not edited by one"
    );
    assert_eq!(
        focused_key(&application),
        "provider.codex.reasoningSummary",
        "the row the reader pointed at is the focused one"
    );
    assert_eq!(
        shown(&application, "Reasoning summary"),
        "auto",
        "and it is worth exactly what it was worth before the click"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexReasoningSummary {
            value: Some(ReasoningSummaryDetail::Concise),
        }),
        "Space edits the row the click focused, the edit gate intact"
    );

    let buffer = rendered_application_buffer(&application, 80, 15);
    let (column, back) = text_position(&buffer, "‹ Codex");
    assert_eq!(
        click(&mut application, column + 2, back),
        ApplicationTransition::Continue
    );
    assert!(
        has_row(&application, "Claude") && back_line(&application, "Codex").is_none(),
        "pointing at the line naming the provider goes back to the providers"
    );
    assert_eq!(focused_key(&application), "provider.codex.enabled");
}

/// A box too short for its tab holds a window onto the rows rather than all of
/// them, so the row under the pointer is the one that window drew there and not
/// the tab's row of the same number.
#[test]
fn a_click_lands_on_the_row_the_window_drew_there() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_providers_tab(&mut application);
    focus_setting(&mut application, "provider.claude.enabled");

    // Short enough that the box has room for the last rows of the tab alone.
    let cramped = rendered_application_rows_at(&application, 80, 9);
    assert!(
        !cramped
            .iter()
            .any(|row| is_row_for(row, panel_left(&cramped), "Codex")),
        "the window has scrolled past the tab's first row: {cramped:?}"
    );

    click(
        &mut application,
        label_column_in(&cramped, "Copilot") as u16,
        row_index(&cramped, "Copilot") as u16,
    );
    assert_eq!(
        focused_key(&application),
        "provider.copilot.enabled",
        "the click landed on the row drawn there rather than on the tab's first"
    );
}

/// A pointer lands on what is on screen, so a frame that drew no panel leaves
/// nothing to land on: a terminal too small for the panel answers a click with
/// nothing rather than with where the panel last stood.
#[test]
fn a_click_at_a_terminal_too_small_to_draw_the_panel_changes_nothing() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);
    let rows = rendered_application_rows(&application);
    let listed_row = row_index(&rows, "Reasoning visibility") as u16;
    let column = label_column(&application, "Reasoning visibility") as u16;

    let cramped = rendered_application_rows_at(&application, 20, 4);
    assert!(
        !cramped.join("\n").contains("Reasoning visibility"),
        "the terminal is too small to draw the panel at all: {cramped:?}"
    );

    assert_eq!(
        click(&mut application, column, listed_row),
        ApplicationTransition::Continue,
        "a click asked something of a panel this frame never drew"
    );
    assert_eq!(
        focused_key(&application),
        "transcript.defaultFoldPosture",
        "the focus is where the reader left it, not where the panel used to be"
    );
}

/// The pointer reaches the panel as a command like any other, so the command
/// can arrive while the panel is closed. It must move no focus the reader
/// cannot see and send Shaman off to consult no Provider.
#[test]
fn a_pointer_command_invoked_while_the_panel_is_closed_changes_nothing() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    let before = rendered_application_rows(&application);

    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::FocusSettingsPanelAt {
                column: 4,
                screen_row: 6,
            }))
            .expect("point at a panel that is not open"),
        ApplicationTransition::Continue,
        "a click with no panel open asked something of Shaman"
    );
    assert_eq!(
        rendered_application_rows(&application),
        before,
        "and changed what is on screen"
    );
}

#[test]
fn the_open_panel_takes_the_keys_the_composer_would_otherwise_get() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);

    // Space-free, because Space is the panel's own change key rather than a
    // character the composer would have taken.
    type_terminal_text(&mut application, "not-a-prompt");
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("not-a-prompt"),
        "typing over an open panel never reaches the composer"
    );

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::SettingsClose,
            )))
            .expect("close a panel that is already closed"),
        ApplicationTransition::Continue,
        "closing a closed panel changes nothing"
    );
}

/// Effective settings whose only departure from the built-in defaults is which
/// Agent Selection derives a Session's Title.
fn deriving_titles_with(errand: DerivationErrand) -> EffectiveSettings {
    EffectiveSettings {
        derivation: DerivationSettings { errand },
        ..EffectiveSettings::default()
    }
}

/// The Agent Selection a reader would pin, and the Model the picker offers to
/// pin it with.
fn pinned_selection() -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5-mini"),
        options: Vec::new(),
    }
}

/// Two Models, so a test can tell the one the picker focuses from the one it
/// would have focused on its own: the second is the Provider's default.
fn two_model_catalog() -> ModelCatalog {
    // The cheap Model carries a Model Option, which is what makes the pin's own
    // Options worth asserting: a Model with none could not tell "the Model the
    // reader chose" from "that Model with today's defaults baked in".
    let mut cheap = model_descriptor(
        "codex",
        "gpt-5-mini",
        "GPT-5 Mini",
        false,
        ModelAvailability::Available,
    );
    cheap.options = vec![ModelOptionDescriptor {
        id: ModelOptionId::new("reasoning_effort"),
        label: "Reasoning".to_owned(),
        description: None,
        role: ModelOptionRole::ReasoningEffort,
        kind: ModelOptionKind::Select {
            choices: vec![ModelOptionChoice {
                id: ModelOptionChoiceId::new("low"),
                label: "Low".to_owned(),
                description: None,
                availability: ModelAvailability::Available,
            }],
            default: ModelOptionChoiceId::new("low"),
        },
    }];
    ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("codex"),
            display_name: "Codex".to_owned(),
            models: vec![
                cheap,
                model_descriptor(
                    "codex",
                    "gpt-5",
                    "GPT-5",
                    true,
                    ModelAvailability::Available,
                ),
            ],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: None,
            capabilities: None,
        }],
    }
}

/// The Model row the picker has focused, which is the row it marks.
fn focused_model(application: &Application) -> String {
    let rows = rendered_application_rows(application);
    rows.iter()
        .find(|row| row.contains('›'))
        .unwrap_or_else(|| panic!("the model picker focused nothing: {rows:?}"))
        .trim()
        .to_owned()
}

/// Title derivation is the first Setting the panel cannot present as a ring of
/// words: two of its values are words, and the third is an Agent Selection the
/// reader chooses at the Model picker rather than types.
#[test]
fn the_title_derivation_row_cycles_its_named_values_and_spells_a_pinned_selection() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "derivation.errand");

    assert_eq!(
        shown(&application, "Title, icon, and branch derivation"),
        "session",
        "the built-in default follows the session's own provider: {:?}",
        row(&application, "Title, icon, and branch derivation")
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Enter choose · "),
        "the focused row teaches the key that opens the surface its value is chosen at"
    );

    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Off),
        }),
        "Space walks the values the schema does name"
    );

    deliver_snapshot(
        &mut application,
        deriving_titles_with(DerivationErrand::Pinned(pinned_selection())),
        &["derivation.errand"],
    );
    let pinned_row = shown(&application, "Title, icon, and branch derivation");
    assert_eq!(
        pinned_row, "codex · gpt-5-mini ●",
        "a value the schema never named is spelled by the setting itself: {pinned_row:?}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::FollowSession),
        }),
        "and cycling off it returns to the first value that has a word"
    );
}

/// An Errand never runs on a Routing Tier, so the Setting pinning its Agent offers none: `auto`,
/// which has no other option, is pinned as chosen.
#[test]
fn pinning_title_derivation_offers_no_routing_tier() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "derivation.errand");
    let ApplicationTransition::ListModels(request) =
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE)
    else {
        panic!("opening the row opens the model picker onto a fresh catalog listing");
    };
    let tier = |id: &str| ModelOptionChoice {
        id: ModelOptionChoiceId::new(id),
        label: id.to_owned(),
        description: None,
        availability: ModelAvailability::Available,
    };
    let auto = shaman::protocol::ModelDescriptor {
        provider: ProviderId::new("copilot"),
        id: ModelId::new("auto"),
        display_name: "Auto".to_owned(),
        description: String::new(),
        is_default: true,
        availability: ModelAvailability::Available,
        options: vec![ModelOptionDescriptor {
            id: ModelOptionId::new(shaman::protocol::ROUTING_TIER_OPTION_ID),
            label: "Routing tier".to_owned(),
            description: None,
            role: ModelOptionRole::RoutingTier,
            kind: ModelOptionKind::Select {
                choices: vec![tier("balance"), tier("hydrafusion")],
                default: ModelOptionChoiceId::new("balance"),
            },
        }],
        details: Default::default(),
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: ProviderId::new("copilot"),
                    display_name: "Copilot".to_owned(),
                    models: vec![auto],
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: None,
                    capabilities: None,
                }],
            },
        })
        .expect("receive the catalog the picker asked for");

    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(AgentSelection {
                provider: ProviderId::new("copilot"),
                model: ModelId::new("auto"),
                options: Vec::new(),
            })),
        })
    );
}

#[test]
fn opening_the_title_derivation_row_pins_the_model_chosen_at_the_picker() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "derivation.errand");

    let ApplicationTransition::ListModels(request) =
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE)
    else {
        panic!("opening the row opens the model picker onto a fresh catalog listing");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: two_model_catalog(),
        })
        .expect("receive the catalog the picker asked for");
    let showing = rendered_application_rows(&application).join("\n");
    assert!(
        showing.contains("GPT-5 Mini") && !showing.contains("Title, icon, and branch derivation"),
        "the picker is drawn over the panel that opened it, and answers the keys: {showing}"
    );
    assert!(
        focused_model(&application).contains("· gpt-5 ·"),
        "a setting holding no selection yet opens the picker where it would open anyway: {:?}",
        focused_model(&application)
    );

    // Off the Provider's default and onto the cheap Model, which is the whole
    // point of pinning one for Title derivation.
    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "choosing a configurable model stages its options before saving"
    );
    let options = rendered_application_rows(&application).join("\n");
    assert!(options.contains("Model options"), "{options}");
    assert!(
        options.contains("Reasoning · Provider default"),
        "{options}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(pinned_selection())),
        }),
        "the model the reader chose is pinned as this setting's value, not as the agent, \
         and the pin claims the model alone rather than freezing today's model options"
    );
    assert!(
        !rendered_application_rows(&application)
            .join("\n")
            .contains("GPT-5 Mini"),
        "and the picker closes, leaving the reader back on the row they opened"
    );

    // The server answers the edit, and reopening the row lands on the choice
    // the reader made rather than back on the Provider's default.
    deliver_snapshot(
        &mut application,
        deriving_titles_with(DerivationErrand::Pinned(pinned_selection())),
        &["derivation.errand"],
    );
    let ApplicationTransition::ListModels(reopened) =
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE)
    else {
        panic!("reopening the row reads the catalog again");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request: reopened,
            catalog: two_model_catalog(),
        })
        .expect("receive the catalog the reopened picker asked for");
    assert!(
        focused_model(&application).contains("gpt-5-mini"),
        "the picker opens on the model this setting already holds: {:?}",
        focused_model(&application)
    );
}

/// The Session's own Model is not what this picker is asking about. The
/// listing the row's picker asks for lands after it opens, and every other
/// picker in Shaman focuses the Session's Selection when one does — so this is
/// the frame where a Setting's pin is easiest to lose.
#[test]
fn a_catalog_landing_leaves_the_pinned_model_focused_rather_than_the_sessions() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        deriving_titles_with(DerivationErrand::Pinned(pinned_selection())),
        &["derivation.errand"],
    );
    // A Session conversing at the Provider's default Model, which is the Model
    // this picker must not be dragged onto.
    application
        .handle_event(ApplicationEvent::SessionAttached(
            selected_session_snapshot(
                SessionId::new(),
                workspace.path(),
                AgentSelection {
                    provider: ProviderId::new("codex"),
                    model: ModelId::new("gpt-5"),
                    options: Vec::new(),
                },
            ),
        ))
        .expect("attach a session conversing at another model");
    open_panel(&mut application);
    focus_setting(&mut application, "derivation.errand");

    let ApplicationTransition::ListModels(request) =
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE)
    else {
        panic!("opening the row opens the model picker");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed {
            request,
            catalog: two_model_catalog(),
        })
        .expect("receive the catalog the picker asked for");

    assert!(
        focused_model(&application).contains("gpt-5-mini"),
        "the catalog landing moved the focus onto the session's model rather than the pin: {:?}",
        focused_model(&application)
    );
}

/// Cancelling is the other way out of the picker, and it must leave the panel
/// exactly as the reader left it rather than closing it along with the picker.
#[test]
fn cancelling_the_picker_leaves_the_settings_panel_where_it_was() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "derivation.errand");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);

    assert!(
        has_row(&application, "Title, icon, and branch derivation"),
        "Esc closes the picker alone"
    );
    assert_eq!(
        focused_key(&application),
        "derivation.errand",
        "and the panel is still focused on the row that opened it"
    );
}

fn open_title_options(application: &mut Application, catalog: ModelCatalog) {
    open_panel(application);
    focus_setting(application, "derivation.errand");
    let ApplicationTransition::ListModels(request) =
        press(application, KeyCode::Enter, KeyModifiers::NONE)
    else {
        panic!("title selection should request models");
    };
    application
        .handle_event(ApplicationEvent::ModelsListed { request, catalog })
        .expect("load title models");
    assert_eq!(
        press(application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert!(
        rendered_application_rows(application)
            .join("\n")
            .contains("Model options")
    );
}

fn configurable_title_catalog(provider: &str) -> ModelCatalog {
    let mut catalog = two_model_catalog();
    let entry = &mut catalog.providers[0];
    entry.provider = ProviderId::new(provider);
    entry.display_name = provider.to_owned();
    entry.models.truncate(1);
    let model = &mut entry.models[0];
    model.provider = ProviderId::new(provider);
    model.is_default = true;
    model.options.push(ModelOptionDescriptor {
        id: ModelOptionId::new("fast"),
        label: "Speed".to_owned(),
        description: None,
        role: ModelOptionRole::Speed,
        kind: ModelOptionKind::Toggle { default: false },
    });
    catalog
}

#[test]
fn title_options_pin_explicit_choices_even_equal_to_defaults_across_providers() {
    for provider in ["codex", "copilot", "claude"] {
        let workspace = workspace_dir();
        let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
        open_title_options(&mut application, configurable_title_catalog(provider));
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
        let choices = rendered_application_rows(&application).join("\n");
        assert!(choices.contains("Provider default [current]"), "{choices}");
        press(&mut application, KeyCode::Down, KeyModifiers::NONE);
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
        let mut expected = pinned_selection();
        expected.provider = ProviderId::new(provider);
        expected.options.push(ModelOptionSelection {
            id: ModelOptionId::new("reasoning_effort"),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new("low"),
            },
        });
        assert_eq!(
            press(&mut application, KeyCode::Enter, KeyModifiers::CONTROL),
            MutatesSetting(SettingMutation::DerivationErrand {
                value: Some(DerivationErrand::Pinned(expected)),
            }),
            "explicit Low is pinned while untouched Speed follows defaults for {provider}"
        );
    }
}

#[test]
fn title_options_reopen_own_overrides_and_can_restore_provider_defaults() {
    let workspace = workspace_dir();
    let mut selection = pinned_selection();
    selection.options.push(ModelOptionSelection {
        id: ModelOptionId::new("fast"),
        value: ModelOptionValue::Toggle { enabled: true },
    });
    let mut application = client_showing(
        workspace.path(),
        deriving_titles_with(DerivationErrand::Pinned(selection)),
        &["derivation.errand"],
    );
    application
        .handle_event(ApplicationEvent::SessionAttached(
            selected_session_snapshot(
                SessionId::new(),
                workspace.path(),
                AgentSelection {
                    provider: ProviderId::new("codex"),
                    model: ModelId::new("gpt-5"),
                    options: Vec::new(),
                },
            ),
        ))
        .expect("attach a session with a different agent selection");
    open_title_options(&mut application, configurable_title_catalog("codex"));
    let options = rendered_application_rows(&application).join("\n");
    assert!(options.contains("Speed · On"), "{options}");
    assert!(
        options.contains("Reasoning · Provider default"),
        "{options}"
    );
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    // On -> Provider default wraps past the last explicit choice.
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(pinned_selection())),
        })
    );
}

#[test]
fn cancelling_title_options_discards_staged_changes_and_preserves_the_setting() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_title_options(&mut application, configurable_title_catalog("codex"));
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("Speed · On")
    );
    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert_eq!(focused_key(&application), "derivation.errand");
    assert_eq!(
        shown(&application, "Title, icon, and branch derivation"),
        "session"
    );
}

#[test]
fn choosing_another_title_model_or_provider_starts_with_inherited_options() {
    for (provider, model) in [("codex", "another-model"), ("claude", "gpt-5-mini")] {
        let workspace = workspace_dir();
        let mut original = pinned_selection();
        original.options.push(ModelOptionSelection {
            id: ModelOptionId::new("fast"),
            value: ModelOptionValue::Toggle { enabled: true },
        });
        let mut application = client_showing(
            workspace.path(),
            deriving_titles_with(DerivationErrand::Pinned(original)),
            &["derivation.errand"],
        );
        let mut catalog = configurable_title_catalog(provider);
        catalog.providers[0].models[0].id = ModelId::new(model);
        open_title_options(&mut application, catalog);
        assert!(
            rendered_application_rows(&application)
                .join("\n")
                .contains("Speed · Provider default")
        );
        assert_eq!(
            press(&mut application, KeyCode::Enter, KeyModifiers::CONTROL),
            MutatesSetting(SettingMutation::DerivationErrand {
                value: Some(DerivationErrand::Pinned(AgentSelection {
                    provider: ProviderId::new(provider),
                    model: ModelId::new(model),
                    options: Vec::new(),
                })),
            })
        );
    }
}

#[test]
fn copy_text_selection_cycles_on_the_general_tab() {
    use shaman::protocol::TextSelectionCopy;
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    open_panel(&mut application);
    for (current, next) in [
        (TextSelectionCopy::Release, TextSelectionCopy::Manual),
        (TextSelectionCopy::Manual, TextSelectionCopy::Release),
    ] {
        let mut settings = EffectiveSettings::default();
        settings.text_selection.copy = current;
        deliver_snapshot(&mut application, settings, &["textSelection.copy"]);
        focus_setting(&mut application, "textSelection.copy");
        assert!(
            shown(&application, "Copy text selection")
                == match current {
                    TextSelectionCopy::Release => "release ●",
                    TextSelectionCopy::Manual => "manual ●",
                }
        );
        assert_eq!(
            press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
            MutatesSetting(SettingMutation::TextSelectionCopy { value: Some(next) })
        );
    }
}

#[test]
fn copy_as_plain_text_cycles_on_the_general_tab() {
    use shaman::protocol::TextSelectionPlainText::{Markdown, Visible};
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    open_panel(&mut application);
    for (current, shows, next) in [
        (Visible, "visible ●", Markdown),
        (Markdown, "markdown ●", Visible),
    ] {
        let mut settings = EffectiveSettings::default();
        settings.text_selection.plain_text = current;
        deliver_snapshot(&mut application, settings, &["textSelection.plainText"]);
        focus_setting(&mut application, "textSelection.plainText");
        assert_eq!(shown(&application, "Copy as plain text"), shows);
        assert_eq!(
            press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
            MutatesSetting(SettingMutation::TextSelectionPlainText { value: Some(next) })
        );
    }
}

#[test]
fn numeric_editor_selection_is_modal_over_the_settings_panel() {
    use super::selection::{drag, mouse};
    let workspace = workspace_dir();
    let mut settings = EffectiveSettings::default();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    let mut application = client_showing(workspace.path(), settings, &[]);
    open_panel(&mut application);
    focus_setting(&mut application, "session.contentWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let buffer = rendered_application_buffer(&application, 100, 32);
    let start = text_position(&buffer, "Maximum columns");
    assert_eq!(
        drag(&mut application, start, (start.0 + 14, start.1)),
        ApplicationTransition::CopyToClipboard("Maximum columns".into())
    );
    mouse(
        &mut application,
        MouseEventKind::Down(MouseButton::Left),
        (99, 31),
    );
    mouse(
        &mut application,
        MouseEventKind::Drag(MouseButton::Left),
        start,
    );
    assert!(
        !rendered_application_buffer(&application, 100, 32)[start]
            .modifier
            .contains(Modifier::REVERSED)
    );
    mouse(
        &mut application,
        MouseEventKind::Up(MouseButton::Left),
        start,
    );
    let screen = rendered_application_rows_at(&application, 100, 32).join("\n");
    assert!(!screen.contains("Maximum columns"));
    assert!(screen.contains("Session content width"));
}

/// A terminal wide enough that the panel splits, its rows on the left and the
/// focused Setting detailed in a pane beside them.
const WIDE: (u16, u16) = (140, 30);

/// A terminal as wide, but short enough that the pane has eighteen rows
/// rather than twenty.
const TIGHT: u16 = 24;

/// Shorter still, so the pane has sixteen: too few for Codex's account of
/// itself however closely it is packed.
const SHORT: u16 = 22;

/// The wide panel as its two sides, one string per screen row of each: the
/// rows on the left, and the pane beside them. Rows the split does not reach —
/// the tab bar, the controls — are neither's.
fn split_panel(application: &Application) -> (Vec<String>, Vec<String>) {
    split_panel_at(application, WIDE.1)
}

/// [`split_panel`] in a terminal `height` rows tall.
fn split_panel_at(application: &Application, height: u16) -> (Vec<String>, Vec<String>) {
    let rows = rendered_application_rows_at(application, WIDE.0, height);
    let left = panel_left(&rows);
    rows.iter()
        .filter_map(|row| {
            let start = row.char_indices().nth(left + 1)?.0;
            let parts = row[start..].split('│').collect::<Vec<_>>();
            (parts.len() >= 3).then(|| (parts[0].to_owned(), parts[1].to_owned()))
        })
        .unzip()
}

/// The pane's rows read as text, each with its runs of spaces closed up, so a
/// test names what a row says rather than how far its columns stand apart.
fn pane(application: &Application) -> Vec<String> {
    pane_at(application, WIDE.1)
}

/// [`pane`] in a terminal `height` rows tall.
fn pane_at(application: &Application, height: u16) -> Vec<String> {
    split_panel_at(application, height)
        .1
        .iter()
        .map(|row| row.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// The pane's text as one paragraph, wrapped rows rejoined, for a test of a
/// line the pane wraps.
fn pane_text(application: &Application) -> String {
    pane_text_at(application, WIDE.1)
}

/// [`pane_text`] in a terminal `height` rows tall.
fn pane_text_at(application: &Application, height: u16) -> String {
    pane_at(application, height)
        .into_iter()
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The pane row reading `text`, which says where it stands among the rest.
fn pane_row(pane: &[String], text: &str) -> usize {
    pane.iter()
        .position(|row| row == text)
        .unwrap_or_else(|| panic!("the pane has no row reading {text:?}: {pane:#?}"))
}

#[test]
fn a_wide_panel_details_the_focused_setting_in_a_pane_beside_its_rows() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        EffectiveSettings {
            transcript: TranscriptSettings {
                groups: shaman::protocol::GroupPosture::Expanded,
                ..TranscriptSettings::default()
            },
            ..EffectiveSettings::default()
        },
        &["transcript.groups"],
    );
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.groups");

    let details = pane(&application);
    assert_eq!(details[0], "Groups", "the pane is headed by the setting");
    assert_eq!(
        details[1], "transcript.groups",
        "then the key it is pinned by"
    );
    let text = pane_text(&application);
    assert!(
        text.contains(
            "How a session view opens its groups of work (commands, tool calls, and edits) and \
             of reasoning: collapsed, expanded, or not grouped at all"
        ),
        "the description is given whole, however many rows it takes: {details:#?}"
    );
    let collapsed = pane_row(&details, "○ collapsed default");
    assert_eq!(
        &details[collapsed + 1..collapsed + 3],
        ["● expanded", "○ off"],
        "every value it accepts, the one in force marked and the built-in default \
         tagged: {details:#?}"
    );
    let pinned = pane_row(&details, "Pinned");
    assert_eq!(
        &details[pinned + 1..pinned + 3],
        ["Applies in every client", "Sidekicks read and change"],
        "then where it applies and what a sidekick may do with it: {details:#?}"
    );

    let (list, _) = split_panel(&application);
    assert!(
        list[0].starts_with("  Default fold posture"),
        "the rows begin straight beneath the tab bar, the headline gone to the pane: \
         {list:#?}"
    );
    let groups = list
        .iter()
        .find(|row| row.contains("Groups"))
        .expect("the list has a groups row");
    assert_eq!(shown_in(groups), "expanded ●", "{groups:?}");
    assert!(
        !list.iter().any(|row| row.contains("transcript.groups")),
        "{list:#?}"
    );

    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    let details = pane(&application);
    assert_eq!(details[0], "Default fold posture", "the pane follows focus");
    pane_row(&details, "Built-in default");
}

#[test]
fn the_rows_end_on_a_value_column_that_holds_still_and_marks_a_pin() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        opening_at(FoldPosture::Expanded),
        &["transcript.defaultFoldPosture"],
    );
    open_transcript_tab(&mut application);

    let narrow = rendered_application_rows(&application);
    let (wide, _) = split_panel(&application);
    let left = panel_left(&narrow);
    let narrow = narrow
        .iter()
        .map(|row| inside(row, left).to_owned())
        .collect::<Vec<_>>();
    for rows in [narrow, wide] {
        let value_column = |label: &str, value: &str| {
            let row = &rows[row_index_inside(&rows, label)];
            row[..row.find(value).expect("the row shows its value")]
                .chars()
                .count()
        };
        assert_eq!(
            value_column("Default fold posture", "expanded"),
            value_column("Reasoning visibility", "hidden"),
            "the values stand in one column: {rows:#?}"
        );
        assert_eq!(
            value_column("Default fold posture", "expanded"),
            value_column("Command auto-expansion", "false"),
            "{rows:#?}"
        );
        let fold = &rows[row_index_inside(&rows, "Default fold posture")];
        let visibility = &rows[row_index_inside(&rows, "Reasoning visibility")];
        assert!(
            fold.trim_end().ends_with('●') && !visibility.contains('●'),
            "a pinned value is marked where the default is not: {rows:#?}"
        );
        assert!(
            !rows.iter().any(|row| row.contains('[')),
            "no row spells its provenance out: {rows:#?}"
        );
    }
}

/// Where the row for `label` stands among rows already read from inside the
/// box.
fn row_index_inside(rows: &[String], label: &str) -> usize {
    rows.iter()
        .position(|row| (row.starts_with("› ") || row.starts_with("  ")) && row.contains(label))
        .unwrap_or_else(|| panic!("no row for {label:?}: {rows:#?}"))
}

#[test]
fn the_pane_lists_an_open_settings_unnamed_values_beside_what_else_it_accepts() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_sidebar_width(48),
        &["sidebar.initialWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "sidebar.initialWidth");

    let details = pane(&application);
    let default = pane_row(
        &details,
        &format!(
            "○ {} columns default",
            SidebarSettings::default().initial_width
        ),
    );
    assert_eq!(
        &details[default + 1..default + 3],
        ["● 48 columns", "or an integer of at least 24"],
        "the built-in default, the value in force, and what else the setting takes: \
         {details:#?}"
    );
}

#[test]
fn the_pane_lists_a_list_settings_entries_one_to_a_row() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_workspace_roots(&["~/src", WORK_ROOT]),
        &["workspace.roots"],
    );
    open_panel(&mut application);
    click_tab(&mut application, "Source control");
    focus_setting(&mut application, "workspace.roots");

    let details = pane(&application);
    let first = pane_row(&details, "○ none default");
    assert_eq!(
        &details[first + 1..first + 3],
        ["● ~/src".to_owned(), WORK_ROOT.to_owned()],
        "each root on a row of its own beneath the one mark: {details:#?}"
    );
    assert!(
        pane_text(&application).contains("or a list of absolute paths or paths beginning with ~"),
        "{details:#?}"
    );
}

/// A Setting the TUI alone follows says so, where one every client follows
/// says that.
#[test]
fn the_pane_says_a_setting_governing_the_tui_alone_applies_in_the_tui_alone() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Appearance");
    focus_setting(&mut application, "appearance.mode");
    let text = pane_text(&application);
    assert!(text.contains("Applies in every client"), "{text}");

    focus_setting(&mut application, "appearance.showIcons");
    let text = pane_text(&application);
    assert!(text.contains("Applies in the TUI alone"), "{text}");
}

#[test]
fn the_pane_says_where_a_setting_applies_and_why_a_sidekick_may_only_read_it() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Source control");
    focus_setting(&mut application, "worktree.autoReclaim");

    let text = pane_text(&application);
    assert!(text.contains("Applies on the server"), "{text}");
    assert!(
        text.contains(
            "Sidekicks read only, since turning it on lets Shaman remove worktrees, ignored \
             files and all, which no later change can undo"
        ),
        "the reason is given whole, wrapped beneath its label: {text}"
    );
    let details = pane(&application);
    let sidekicks = details
        .iter()
        .position(|row| row.starts_with("Sidekicks"))
        .expect("the pane says what a sidekick may do");
    let (_, rows) = split_panel(&application);
    assert!(
        rows[sidekicks + 1].starts_with("            "),
        "a wrapped reason stands in past the labels: {rows:#?}"
    );

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    open_remote_access_tab(&mut application);
    focus_setting(&mut application, "serving.enabled");
    let details = pane(&application);
    pane_row(&details, "Sidekicks hidden from them");
}

#[test]
fn a_wide_panel_leads_its_pane_with_a_providers_condition_and_its_whole_fix() {
    const INSTALL_PAGE: &str =
        "https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli";
    let workspace = workspace_dir();
    let mut settings = with_all_providers_enabled();
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    let mut application = client_showing(workspace.path(), settings, &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            (
                "copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotInstalled,
                    message: "could not launch `copilot`".to_owned(),
                    fix: format!("install the Copilot CLI from {INSTALL_PAGE}"),
                },
            ),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);

    let details = pane(&application);
    pane_row(&details, "Not installed");
    let message = pane_row(&details, "could not launch copilot");
    assert_eq!(
        details[message + 1],
        "install the Copilot CLI from",
        "the fix stands beneath the condition: {details:#?}"
    );
    assert!(
        format!("{}{}", details[message + 2], details[message + 3]) == INSTALL_PAGE,
        "whole, its address on rows of its own: {details:#?}"
    );
    assert_eq!(
        &details[..2],
        ["Copilot enabled", "provider.copilot.enabled"],
        "beneath the provider's heading: {details:#?}"
    );
    let settings = pane_row(&details, "Permissions auto");
    assert!(
        message < settings,
        "and both lead the provider's own settings: {details:#?}"
    );
    let (list, _) = split_panel(&application);
    assert!(
        list[0].contains("Codex"),
        "the rows begin straight beneath the tab bar, the condition gone to the pane: \
         {list:#?}"
    );

    let tail = &details[message + 3];
    let buffer = rendered_application_buffer(&application, WIDE.0, WIDE.1);
    let start = text_position(&buffer, "install the Copilot CLI from");
    let tail_start = text_position(&buffer, tail);
    let end = (tail_start.0 + tail.len() as u16 - 1, tail_start.1);
    assert_eq!(
        super::selection::drag(&mut application, start, end),
        ApplicationTransition::CopyToClipboard(
            format!("install the Copilot CLI from {INSTALL_PAGE}").into()
        ),
        "the pane is read apart from the rows beside it, a wrapped fix as written"
    );
}

/// A refused edit is the most urgent thing the pane has to say, so it leads
/// even a pane too short for all it has to say, above the Provider's own
/// condition and its fix, and it reads as the same failure the narrow
/// headline reports.
#[test]
fn a_refused_edit_leads_the_pane_above_the_providers_own_condition() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[(
            "codex",
            ProviderCatalogStatus::Unavailable {
                reason: ProviderUnavailability::NotInstalled,
                message: "the codex CLI is not on PATH".to_owned(),
                fix: "fix the CLI".to_owned(),
            },
        )],
    );
    press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE);
    application
        .handle_event(ApplicationEvent::SettingMutationFailed {
            request: SettingRequest::new(),
            error: "Config document \"shaman.jsonc\" is not valid JSONC".to_owned(),
        })
        .expect("hear that the edit never landed");

    // Short enough that the pane has more to say than rows to say it in.
    let details = pane_at(&application, TIGHT);
    assert_eq!(
        details.last().map(String::as_str),
        Some("…"),
        "the pane is cut short: {details:#?}"
    );
    let text = pane_text_at(&application, TIGHT);
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("the pane says {needle:?}: {text}"))
    };
    assert!(
        at("Config document \"shaman.jsonc\" is not valid JSONC")
            < at("the codex CLI is not on PATH fix the CLI")
            && at("the codex CLI is not on PATH") < at("Reasoning summary auto"),
        "the refusal leads, and the provider's condition still follows with its fix, \
         ahead of the provider's own settings: {text}"
    );
    let buffer = rendered_application_buffer(&application, WIDE.0, TIGHT);
    assert_eq!(
        styling(&buffer, "is not valid JSONC"),
        styling(
            &rendered_application_buffer(&application, 80, 15),
            "is not valid JSONC"
        ),
        "it reads as the same failure the narrow headline reports"
    );
}

/// For a key an outside edit took the document ahead on, the panel shows the
/// value that governs: the row reads what is in force and keeps its pin mark as
/// it was, and the pane says the document differs and when that takes effect.
/// Changing it from here writes over the edit, from the value on screen.
#[test]
fn a_setting_a_document_is_ahead_on_shows_the_value_in_force_and_says_so() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    let document = super::support::named_workspace_path("shaman.jsonc");
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings::default(),
                pinned: Default::default(),
                diagnostics: vec![shaman::protocol::SettingsDiagnostic {
                    severity: shaman::protocol::SettingsDiagnosticSeverity::AtNextStart,
                    file: document,
                    key: Some("serving.enabled".to_owned()),
                    message: "says something other than the value in force, and takes effect at \
                              the next start"
                        .to_owned(),
                }],
            },
        )))
        .expect("receive the snapshot and its diagnostics");
    open_remote_access_tab(&mut application);
    // The diagnostic names the key too, wherever focus stands.
    focus_setting_labelled(&mut application, "Serving");

    assert_eq!(
        shown(&application, "Serving"),
        "false",
        "the row reads what governs, and no pin of what does not"
    );
    let pane = pane_text(&application);
    assert!(pane.contains("says something other than"), "{pane}");
    assert!(pane.contains("next start"), "{pane}");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::ActivateServing,
        "confirm the change from the value on screen"
    );
}

#[test]
fn a_diagnostic_naming_the_focused_setting_leads_the_pane_with_its_file() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    let file = super::support::named_workspace_path("shaman.jsonc");
    let diagnostic = |key: &str, message: &str| shaman::protocol::SettingsDiagnostic {
        severity: shaman::protocol::SettingsDiagnosticSeverity::Warning,
        file: file.clone(),
        key: Some(key.to_owned()),
        message: message.to_owned(),
    };
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings::default(),
                pinned: Default::default(),
                diagnostics: vec![
                    diagnostic(
                        "transcript.groups",
                        "ignored because its value is not one of \"collapsed\", \
                         \"expanded\", or \"off\"",
                    ),
                    diagnostic("transcript.reasoningVisibility", "ignored for a test"),
                ],
            },
        )))
        .expect("receive the snapshot and its diagnostics");
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.groups");

    let text = pane_text(&application);
    assert!(
        text.contains(&format!(
            "{}: ignored because its value is not one of \"collapsed\", \"expanded\", or \"off\"",
            file.display()
        )),
        "the pin Shaman ignored is named with the config document it was in: {text}"
    );
    assert!(
        !text.contains("ignored for a test"),
        "another setting's diagnostic is that setting's business: {text}"
    );
}

#[test]
fn a_panel_too_narrow_to_split_keeps_its_headline_above_the_rows() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    let narrow = rendered_application_rows_at(&application, 103, 20).join("\n");
    assert!(
        narrow.contains("transcript.defaultFoldPosture · How a session view opens"),
        "a panel short of the room to split heads its rows with the headline: {narrow}"
    );
    let wide = rendered_application_rows_at(&application, 104, 30);
    let left = panel_left(&wide);
    assert!(
        wide.iter()
            .any(|row| inside(row, left).starts_with("  Groups") && row.matches('│').count() >= 3),
        "with the room, it splits: {wide:#?}"
    );
    assert!(
        !wide.join("\n").contains("transcript.defaultFoldPosture ·"),
        "and the headline goes to the pane: {wide:#?}"
    );
}

#[test]
fn a_click_on_a_wide_panel_focuses_the_row_it_lands_on_and_never_the_pane() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);

    let buffer = rendered_application_buffer(&application, WIDE.0, WIDE.1);
    let (_, visibility_row) = text_position(&buffer, "Reasoning visibility");
    let (pane_column, _) = text_position(&buffer, "transcript.defaultFoldPosture");
    let before = rendered_application_rows_at(&application, WIDE.0, WIDE.1);
    for column in [pane_column, pane_column - 2] {
        assert_eq!(
            click(&mut application, column, visibility_row),
            ApplicationTransition::Continue
        );
        assert_eq!(
            rendered_application_rows_at(&application, WIDE.0, WIDE.1),
            before,
            "a click on the pane, or its border, beside a row focuses nothing"
        );
    }

    let (column, row) = text_position(&buffer, "Reasoning visibility");
    click(&mut application, column, row);
    assert_eq!(
        pane(&application)[0],
        "Reasoning visibility",
        "a click on a row focuses it, and the pane follows"
    );

    let buffer = rendered_application_buffer(&application, WIDE.0, WIDE.1);
    let (column, row) = text_position(&buffer, "Experimental");
    click(&mut application, column, row);
    assert!(
        pane_text(&application).contains("provider.copilot.fusionTiers"),
        "a tab label beyond the rows' columns still shows its tab"
    );
}

#[test]
fn a_numeric_editor_opens_over_a_wide_panel() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_sidebar_width(48),
        &["sidebar.initialWidth"],
    );
    open_panel(&mut application);
    focus_setting(&mut application, "sidebar.initialWidth");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    let screen = rendered_application_rows_at(&application, WIDE.0, WIDE.1).join("\n");
    assert!(
        screen.contains("Columns at launch") && screen.contains("48"),
        "the editor stands over the split panel: {screen}"
    );
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(pane(&application)[0], "Sidebar width at launch");
}

/// On the Providers tab the pane holds the one more thing a pointer can focus:
/// the focused Provider's own Settings, a click on one taking the keys in onto
/// it as Enter would, never editing it. A click on a Provider's row takes the
/// keys back to the list, and the rest of the pane focuses nothing.
#[test]
fn a_click_on_a_providers_own_setting_in_the_pane_takes_the_keys_onto_it() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    open_providers_tab(&mut application);

    let buffer = rendered_application_buffer(&application, WIDE.0, WIDE.1);
    let before = rendered_application_rows_at(&application, WIDE.0, WIDE.1);
    for needle in ["provider.codex.enabled", "How much reasoning summary"] {
        let (column, row) = text_position(&buffer, needle);
        assert_eq!(
            click(&mut application, column, row),
            ApplicationTransition::Continue
        );
        assert_eq!(
            rendered_application_rows_at(&application, WIDE.0, WIDE.1),
            before,
            "a click on {needle:?} in the pane focuses nothing"
        );
    }

    let (column, row) = text_position(&buffer, "Sandbox mode");
    assert_eq!(
        click(&mut application, column, row),
        ApplicationTransition::Continue,
        "a click on one of the provider's own settings edits nothing"
    );
    let details = pane(&application);
    pane_row(&details, "› Sandbox mode workspace-write");
    pane_row(&details, "provider.codex.sandboxMode");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexSandboxMode {
            value: Some(shaman::protocol::CodexSandboxMode::DangerFullAccess),
        }),
        "the keys are on the setting the reader pointed at"
    );

    let (column, row) = text_position(&buffer, "Copilot");
    click(&mut application, column, row);
    let (list, _) = split_panel(&application);
    assert!(
        list[1].starts_with("› Copilot"),
        "a click on a provider's row takes the keys back to the list: {list:#?}"
    );
    let details = pane(&application);
    assert_eq!(details[0], "Copilot enabled");
    pane_row(&details, "Permissions auto");
}

#[test]
fn a_diagnostic_naming_one_of_a_providers_own_settings_leads_its_pane() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    let file = super::support::named_workspace_path("shaman.jsonc");
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings::default(),
                pinned: Default::default(),
                diagnostics: vec![shaman::protocol::SettingsDiagnostic {
                    severity: shaman::protocol::SettingsDiagnosticSeverity::Warning,
                    file: file.clone(),
                    key: Some("provider.codex.sandboxMode".to_owned()),
                    message: "ignored for a test".to_owned(),
                }],
            },
        )))
        .expect("receive the snapshot and its diagnostics");
    open_providers_tab(&mut application);

    let text = pane_text(&application);
    let diagnostic = text
        .find(&format!("{}: ignored for a test", file.display()))
        .unwrap_or_else(|| panic!("the Codex pane leads with the ignored pin: {text}"));
    assert!(
        text.find("Sandbox mode workspace-write")
            .is_some_and(|settings| diagnostic < settings),
        "ahead of the settings it is about: {text}"
    );

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert!(
        !pane_text(&application).contains("ignored for a test"),
        "another provider's pin is that provider's business"
    );
}

/// Codex's pane in a terminal too short for all of it: the condition and its
/// fix lead, and the Provider's own Settings and the one focus picks out in
/// detail follow.
fn codex_unavailable_in_a_short_terminal() -> (super::support::WorkspaceDir, Application) {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), with_all_providers_enabled(), &[]);
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            (
                "codex",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "The codex CLI holds no credentials".to_owned(),
                    fix: "run `codex login`".to_owned(),
                },
            ),
            ("copilot", ProviderCatalogStatus::Fresh),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    (workspace, application)
}

/// A pane with more to say than rows to say it in leads with what asks
/// something of the reader while the keys are on the Providers. Once they are
/// on the Provider's own Settings, and packing its detail closer still leaves
/// it too tall, the pane keeps its heading and scrolls the rest beneath it,
/// an ellipsis standing for what went by, until the Setting the keys are on
/// shows with all of its detail.
#[test]
fn the_pane_scrolls_the_setting_the_keys_are_on_into_view_with_all_its_detail() {
    let (_workspace, mut application) = codex_unavailable_in_a_short_terminal();

    let details = pane_at(&application, SHORT);
    assert_eq!(details.len(), 16, "{details:#?}");
    assert_eq!(details[0], "Codex enabled");
    pane_row(&details, "The codex CLI holds no credentials");
    pane_row(&details, "run codex login");
    assert_eq!(
        details.last().map(String::as_str),
        Some("…"),
        "the keys on the Providers, the pane leads with the condition and is cut \
         short beneath: {details:#?}"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let details = pane_at(&application, SHORT);
    assert_eq!(
        &details[..3],
        ["Codex enabled", "provider.codex.enabled", "…"],
        "the heading holds while the rest scrolls beneath it: {details:#?}"
    );
    pane_row(&details, "› Reasoning summary auto");
    let text = pane_text_at(&application, SHORT);
    assert!(
        text.ends_with("Applies on the server Sidekicks read and change"),
        "the setting the keys are on shows with all of its detail: {details:#?}"
    );

    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    let details = pane_at(&application, SHORT);
    pane_row(&details, "› Approval policy on-request");
    let text = pane_text_at(&application, SHORT);
    assert!(
        text.ends_with(
            "Sidekicks read only, since it is part of an approval posture, which bounds \
             what agents may do without asking the user"
        ),
        "{details:#?}"
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(shaman::protocol::CodexApprovalPolicy::Never),
        }),
        "and Space edits the Setting on show"
    );

    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let details = pane_at(&application, SHORT);
    pane_row(&details, "The codex CLI holds no credentials");
}

/// Copilot's Fusion tiers configure a Provider but are still finding their
/// shape, so the Experimental tab presents them, off until the reader says so.
#[test]
fn copilots_fusion_tiers_stand_on_the_experimental_tab_and_start_off() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_experimental_tab(&mut application);
    focus_setting(&mut application, "provider.copilot.fusionTiers");

    assert_eq!(shown(&application, "Copilot Fusion tiers"), "false");
}

/// Scheduled Compaction is Experimental, so its three Settings stand on that
/// tab: off, at fifty cents, and for active Sessions until the reader says
/// otherwise. The minimum reads in dollars and is typed in whole cents, since
/// the editor takes digits alone, seeded with the one in force; a sum past
/// what it holds pins nothing.
#[test]
fn scheduled_compaction_stands_on_the_experimental_tab_and_takes_its_minimum_in_dollars() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_experimental_tab(&mut application);

    for (label, key, default) in [
        (
            "Scheduled compaction",
            "compaction.scheduled.enabled",
            "false",
        ),
        (
            "Scheduled compaction minimum",
            "compaction.scheduled.minimumPenalty",
            "$0.50",
        ),
        (
            "Scheduled compaction reaches",
            "compaction.scheduled.sessions",
            "active",
        ),
    ] {
        focus_setting(&mut application, key);
        assert_eq!(shown(&application, label), default, "{key}");
        let descriptor = shaman::settings::SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == key)
            .unwrap_or_else(|| panic!("the schema declares {key}"));
        assert_eq!(descriptor.scope, SettingScope::Server, "{key}");
    }

    focus_setting(&mut application, "compaction.scheduled.enabled");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::CompactionScheduledEnabled { value: Some(true) }),
        "Space turns it on"
    );
    focus_setting(&mut application, "compaction.scheduled.sessions");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::CompactionScheduledSessions {
            value: Some(shaman::protocol::ScheduledCompactionSessions::All),
        }),
        "and widens it to every session"
    );

    focus_setting(&mut application, "compaction.scheduled.minimumPenalty");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let rendered = rendered_application_rows(&application).join("\n");
    assert!(
        rendered.contains("Minimum in cents") && rendered.contains("› 50"),
        "Enter opens the editor on the minimum in force, in cents: {rendered}"
    );
    for _ in 0..2 {
        press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    }
    type_terminal_text(&mut application, "100000001");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "a sum past what the threshold holds pins nothing"
    );
    assert!(
        rendered_application_rows(&application)
            .join("\n")
            .contains("maximum: 100000000 cents"),
        "and the editor stays open saying so"
    );
    for _ in 0..9 {
        press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    }
    type_terminal_text(&mut application, "125");
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        MutatesSetting(SettingMutation::CompactionScheduledMinimumPenalty {
            value: shaman::protocol::PenaltyThreshold::from_cents(125),
        }),
        "Enter pins the cents the reader typed"
    );
    deliver_snapshot(
        &mut application,
        EffectiveSettings {
            compaction: shaman::protocol::CompactionSettings {
                scheduled: shaman::protocol::ScheduledCompactionSettings {
                    minimum_penalty: shaman::protocol::PenaltyThreshold::from_cents(125).unwrap(),
                    ..Default::default()
                },
            },
            ..EffectiveSettings::default()
        },
        &["compaction.scheduled.minimumPenalty"],
    );
    assert_eq!(
        shown(&application, "Scheduled compaction minimum"),
        "$1.25 ●",
        "the row reads the dollars the refreshed snapshot pinned"
    );
}

/// However much the pane has to lead with — a refused edit, a Provider's
/// condition and its fix, a pin Shaman ignored, each wrapped over rows of its
/// own — the Setting the keys are on is never pushed out of it.
#[test]
fn leads_however_long_never_push_the_setting_the_keys_are_on_out_of_the_pane() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    let file = super::support::named_workspace_path("shaman.jsonc");
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings::default(),
                pinned: Default::default(),
                diagnostics: vec![shaman::protocol::SettingsDiagnostic {
                    severity: shaman::protocol::SettingsDiagnosticSeverity::Warning,
                    file,
                    key: Some("provider.copilot.permissions".to_owned()),
                    message: "ignored because its value is not one of \"ask\", \"auto\", or \
                              \"allowAll\""
                        .to_owned(),
                }],
            },
        )))
        .expect("receive the snapshot and its diagnostics");
    let request = read_providers_tab(&mut application);
    deliver_catalog(
        &mut application,
        request,
        &[
            ("codex", ProviderCatalogStatus::Fresh),
            (
                "copilot",
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotInstalled,
                    message: "could not launch Copilot CLI server `copilot`: No such file or \
                              directory (os error 2)"
                        .to_owned(),
                    fix: "install the Copilot CLI from \
                          https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli"
                        .to_owned(),
                },
            ),
            ("claude", ProviderCatalogStatus::Fresh),
        ],
    );
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE);
    application
        .handle_event(ApplicationEvent::SettingMutationFailed {
            request: SettingRequest::new(),
            error: "Config document \"shaman.jsonc\" is not valid JSONC: expected a value \
                    at line 3, column 14, so Shaman left it exactly as it was"
                .to_owned(),
        })
        .expect("hear that the edit never landed");

    for height in [TIGHT, SHORT] {
        let details = pane_at(&application, height);
        pane_row(&details, "› Permissions auto");
        assert!(
            pane_text_at(&application, height).contains("is not valid JSONC"),
            "the refusal holds beneath the heading at {height} rows: {details:#?}"
        );
    }
    assert!(
        pane_text_at(&application, TIGHT).ends_with(
            "Sidekicks read only, since it is part of an approval posture, which bounds what \
             agents may do without asking the user"
        ),
        "with the room, all of the setting's detail too: {:#?}",
        pane_at(&application, TIGHT)
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCopilotPermissions {
            value: Some(shaman::protocol::CopilotPermissions::AllowAll),
        })
    );
}

/// A pointer lands on the rows a scrolled pane drew, wherever the scroll put
/// them, and on nothing where an ellipsis stands for rows it did not.
#[test]
fn a_click_lands_on_the_setting_a_scrolled_pane_drew_there() {
    let (_workspace, mut application) = codex_unavailable_in_a_short_terminal();
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    let buffer = rendered_application_buffer(&application, WIDE.0, SHORT);
    let (column, row) = text_position(&buffer, "provider.codex.enabled");
    let before = pane_at(&application, SHORT);
    rendered_application_buffer(&application, WIDE.0, SHORT);
    click(&mut application, column, row + 1);
    assert_eq!(
        pane_at(&application, SHORT),
        before,
        "the ellipsis focuses nothing"
    );

    rendered_application_buffer(&application, WIDE.0, SHORT);
    let (column, row) = text_position(&buffer, "Sandbox mode");
    click(&mut application, column, row);
    pane_row(
        &pane_at(&application, SHORT),
        "› Sandbox mode workspace-write",
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexSandboxMode {
            value: Some(shaman::protocol::CodexSandboxMode::DangerFullAccess),
        })
    );
}

/// Drags from the start of `first` to the end of `last` in the wide panel,
/// both as the pane draws them, answering with what the selection copied.
fn copy_across(application: &mut Application, first: &str, last: &str) -> ApplicationTransition {
    let buffer = rendered_application_buffer(application, WIDE.0, WIDE.1);
    let start = text_position(&buffer, first);
    let tail = text_position(&buffer, last);
    let end = (tail.0 + last.chars().count() as u16 - 1, tail.1);
    super::selection::drag(application, start, end)
}

/// What a selection copies of the pane's facts and values is what the pane
/// says of them, label and mark and all, whether the line fits on its row or
/// wraps over several (ADR-0020).
#[test]
fn a_fact_or_a_value_copies_with_its_label_whether_or_not_it_wraps() {
    let workspace = workspace_dir();
    let mut settings = with_workspace_roots(&["~/src", WORK_ROOT]);
    settings.text_selection.copy = shaman::protocol::TextSelectionCopy::Release;
    let mut application = client_showing(workspace.path(), settings, &["workspace.roots"]);
    open_panel(&mut application);
    click_tab(&mut application, "Source control");
    focus_setting(&mut application, "worktree.autoReclaim");

    assert_eq!(
        copy_across(&mut application, "Applies    on", "on the server"),
        ApplicationTransition::CopyToClipboard("Applies    on the server".into()),
        "a fact on one row copies with its label"
    );
    assert_eq!(
        copy_across(
            &mut application,
            "Sidekicks  read only",
            "no later change can undo"
        ),
        ApplicationTransition::CopyToClipboard(
            "Sidekicks  read only, since turning it on lets Shaman remove worktrees, ignored \
             files and all, which no later change can undo"
                .into()
        ),
        "and so does one wrapped over several, as written"
    );

    focus_setting(&mut application, "workspace.roots");
    assert_eq!(
        copy_across(&mut application, "● ~/src", "● ~/src"),
        ApplicationTransition::CopyToClipboard("● ~/src".into()),
        "an entry of a list copies with its mark"
    );
    let ApplicationTransition::CopyToClipboard(single) =
        copy_across(&mut application, "○ none", "default")
    else {
        panic!("a value on a row of its own copies");
    };
    assert!(
        single.text.starts_with("○ none") && single.text.ends_with("default"),
        "as a value on a row of its own does, with its mark and its tag: {single:?}"
    );
}

/// The home of the reader's own Server, rooted for the platform the test runs
/// on.
#[cfg(windows)]
const READER_HOME: &str = r"C:\Users\reader";
#[cfg(not(windows))]
const READER_HOME: &str = "/home/reader";

/// A pin Shaman ignored is named by the Config Document it is in, spelled from
/// the reader's home as every other path of their own Server is, so the pane
/// says where without a run of rows to say it in.
#[test]
fn a_diagnostic_names_its_config_document_from_the_readers_home() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    application
        .handle_event(ApplicationEvent::OriginCatalog {
            origin: Origin::Local,
            event: ManagedEvent::SessionCatalogReconciled(
                shaman::protocol::SessionCatalogSnapshot {
                    workspace_paths: shaman::protocol::WorkspacePaths {
                        home: Some(READER_HOME.to_owned()),
                        ..shaman::protocol::WorkspacePaths::default()
                    },
                    revision: shaman::protocol::SessionCatalogRevision::INITIAL,
                    session_ids: Vec::new(),
                    checkout_states: Vec::new(),
                },
            ),
        })
        .expect("hear how the reader's own server spells its paths");
    let file = Path::new(READER_HOME)
        .join(".config")
        .join("shaman")
        .join("shaman.jsonc");
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: EffectiveSettings::default(),
                pinned: Default::default(),
                diagnostics: vec![shaman::protocol::SettingsDiagnostic {
                    severity: shaman::protocol::SettingsDiagnosticSeverity::Warning,
                    file,
                    key: Some("transcript.groups".to_owned()),
                    message: "ignored for a test".to_owned(),
                }],
            },
        )))
        .expect("receive the snapshot and its diagnostic");
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.groups");

    let details = pane(&application);
    pane_row(
        &details,
        &format!(
            "~{MAIN_SEPARATOR}.config{MAIN_SEPARATOR}shaman{MAIN_SEPARATOR}shaman.jsonc: ignored \
             for a test"
        ),
    );
}

/// A Setting the keys are on can be scrolled to, but why the reader's last
/// edit of it never reached the Config Document cannot be scrolled away: the
/// refusal holds beneath the heading while everything else scrolls, because
/// a wide panel has no headline to say it in instead.
#[test]
fn a_refused_edit_holds_in_view_while_the_pane_scrolls_to_the_setting_refused() {
    let (_workspace, mut application) = codex_unavailable_in_a_short_terminal();
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::ProviderCodexSandboxMode {
            value: Some(shaman::protocol::CodexSandboxMode::DangerFullAccess),
        })
    );
    application
        .handle_event(ApplicationEvent::SettingMutationFailed {
            request: SettingRequest::new(),
            error: "Config document \"shaman.jsonc\" is not valid JSONC".to_owned(),
        })
        .expect("hear that the edit never landed");

    for height in [TIGHT, SHORT] {
        let details = pane_at(&application, height);
        assert_eq!(
            &details[..4],
            [
                "Codex enabled",
                "provider.codex.enabled",
                "",
                "Config document \"shaman.jsonc\" is not valid JSONC"
            ],
            "the refusal holds beneath the heading at {height} rows: {details:#?}"
        );
        assert_eq!(
            details[4], "…",
            "with the rest scrolled beneath it: {details:#?}"
        );
        pane_row(&details, "› Sandbox mode workspace-write");
    }
}

/// A Provider's pane too tall for its rows first gives up the blank rows standing the picked Setting's
/// detail apart, and scrolls only where that is not enough: packed, Codex's
/// account of itself fits a full-height pane whole, its condition and all.
#[test]
fn the_pane_packs_its_detail_before_it_scrolls_anything_out_of_view() {
    let (_workspace, mut application) = codex_unavailable_in_a_short_terminal();
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);

    let details = pane(&application);
    assert!(
        !details.iter().any(|row| row == "…"),
        "nothing is scrolled or cut away: {details:#?}"
    );
    let text = pane_text(&application);
    assert!(
        text.starts_with(
            "Codex enabled provider.codex.enabled Not signed in The codex CLI holds no \
             credentials run codex login › Reasoning summary auto"
        ),
        "the condition and its fix stay above the Provider's own Settings: {details:#?}"
    );
    assert!(
        text.ends_with("Applies on the server Sidekicks read and change"),
        "and the setting the keys are on shows to the foot of its detail: {details:#?}"
    );
    let key = pane_row(&details, "provider.codex.reasoningSummary");
    assert_eq!(
        details[key - 1],
        "Sandbox mode workspace-write",
        "its detail packed up against the Settings above it: {details:#?}"
    );
}

/// A Provider's pane packs just the same while the keys are on the Providers,
/// so a pane packing would fit whole is never cut short of its last fact.
#[test]
fn the_pane_packs_its_detail_while_the_keys_are_on_the_providers() {
    let (_workspace, application) = codex_unavailable_in_a_short_terminal();

    let details = pane(&application);
    assert!(
        !details.iter().any(|row| row == "…"),
        "nothing is cut away: {details:#?}"
    );
    assert!(
        pane_text(&application).ends_with("Applies on the server Sidekicks read and change"),
        "the picked setting shows to the foot of its detail: {details:#?}"
    );
}

/// The list editor's rows are where typing lands, so the pointer moves that
/// place as the keys do, and pressing a row moves it there rather than saving
/// the list as Enter would.
#[test]
fn the_pointer_moves_the_list_editors_focus_and_a_press_saves_nothing() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_workspace_roots(&["~/src", WORK_ROOT]),
        &["workspace.roots"],
    );
    open_workspace_roots_editor(&mut application);
    assert!(application.wants_pointer_motion());
    let cell = |application: &Application, text: &str| {
        text_position(&rendered_application_buffer(application, 80, 15), text)
    };

    let work = cell(&application, WORK_ROOT);
    assert!(point_at(&mut application, work));
    assert!(screen(&application).contains(&format!("› {WORK_ROOT}")));

    let addition = cell(&application, "add a root");
    assert_eq!(
        left_click_at(&mut application, addition),
        ApplicationTransition::Continue,
        "pressing a row saves nothing"
    );
    type_terminal_text(&mut application, ARCHIVE_ROOT);
    assert!(
        screen(&application).contains(&format!("› {ARCHIVE_ROOT}")),
        "typing lands on the row pressed: {}",
        screen(&application)
    );
}

/// The pointer stands focus on a row as the arrows do, and passing over the
/// tab bar shows no other tab: a tab is shown by pressing it, never by
/// pointing at it.
#[test]
fn the_pointer_focuses_a_row_and_passing_over_a_tab_shows_nothing_else() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_transcript_tab(&mut application);
    assert!(application.wants_pointer_motion());

    let rows = rendered_application_rows(&application);
    let reasoning = (
        label_column(&application, "Reasoning visibility") as u16,
        row_index(&rows, "Reasoning visibility") as u16,
    );
    assert!(point_at(&mut application, reasoning));
    assert_eq!(focused_key(&application), "transcript.reasoningVisibility");

    let tab = text_position(
        &rendered_application_buffer(&application, 80, 15),
        "Providers",
    );
    assert!(!point_at(&mut application, tab));
    assert_eq!(
        focused_key(&application),
        "transcript.reasoningVisibility",
        "the tab shown stays shown"
    );
}

/// Builds a Session snapshot with one active Turn holding two completed
/// commands whose output exceeds the fold budget, so both Group and Fold
/// refolding are immediately observable in the open Transcript.
fn two_command_session(workspace: &Path) -> shaman::protocol::SessionSnapshot {
    use shaman::protocol::{
        Activity, ActivityId, ActivityStatus, SessionStatus, SessionTimestamp, TranscriptItem,
        Turn, TurnId, TurnStatus,
    };

    let mut snapshot = selected_session_snapshot(
        SessionId::new(),
        workspace,
        AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-5"),
            options: Vec::new(),
        },
    );
    let turn_id = TurnId::new();
    let first = ActivityId::new();
    let second = ActivityId::new();
    let output_1 = (1..=10)
        .map(|i| format!("first output line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let output_2 = (1..=10)
        .map(|i| format!("second output line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    snapshot.session.status = SessionStatus::Active;
    snapshot.turns.push(Turn {
        id: turn_id,
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Active,
        started_at: Some(SessionTimestamp(1_000)),
        settled_at: None,
        last_output_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    snapshot.activities = vec![
        Activity::Command {
            id: first,
            turn_id,
            status: ActivityStatus::Completed,
            command: "cargo check".to_owned(),
            cwd: None,
            output: output_1,
            output_truncated: false,
            exit_status: Some(0),
            read: None,
        },
        Activity::Command {
            id: second,
            turn_id,
            status: ActivityStatus::Completed,
            command: "cargo test".to_owned(),
            cwd: None,
            output: output_2,
            output_truncated: false,
            exit_status: Some(0),
            read: None,
        },
    ];
    snapshot.transcript = vec![
        TranscriptItem::Activity { activity_id: first },
        TranscriptItem::Activity {
            activity_id: second,
        },
    ];
    snapshot
}

#[test]
fn changing_default_fold_posture_from_the_panel_refolds_the_open_transcript_at_once() {
    use shaman::protocol::GroupPosture;

    let workspace = workspace_dir();
    let mut settings = EffectiveSettings::default();
    settings.transcript.compact_progress = false;
    settings.transcript.groups = GroupPosture::Off;
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.aside.initial_visibility = AsideVisibility::Hidden;
    let mut application =
        client_showing(workspace.path(), settings.clone(), &["transcript.groups"]);
    application
        .handle_event(ApplicationEvent::SessionAttached(two_command_session(
            workspace.path(),
        )))
        .expect("attach open Session");

    // Start folded, then manually open the first command to its Peek.
    let initial = rendered_application_rows_at(&application, 80, 36);
    assert!(
        !initial.join("\n").contains("first output line")
            && !initial.join("\n").contains("second output line"),
        "both commands start folded: {}",
        initial.join("\n")
    );
    let check_row = rendered_row(&initial, "✓ cargo check") as u16;
    left_click_at(&mut application, (4, check_row));
    let peeked = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        peeked.contains("first output line 10") && !peeked.contains("second output line"),
        "manual click opens the first command alone: {peeked}"
    );

    // Changing an unrelated Setting from the panel leaves the manual fold intact.
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.imagePreviews");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptImagePreviews { value: Some(false) })
    );
    settings.transcript.image_previews = false;
    deliver_snapshot(
        &mut application,
        settings.clone(),
        &["transcript.groups", "transcript.imagePreviews"],
    );
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let after_unrelated = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        after_unrelated.contains("first output line 10")
            && !after_unrelated.contains("second output line"),
        "an unrelated Setting change leaves the manual fold intact: {after_unrelated}"
    );

    // Change `transcript.defaultFoldPosture` to Expanded from the settings panel.
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.defaultFoldPosture");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Expanded),
        })
    );
    settings.transcript.default_fold_posture = FoldPosture::Expanded;
    deliver_snapshot(
        &mut application,
        settings.clone(),
        &[
            "transcript.groups",
            "transcript.imagePreviews",
            "transcript.defaultFoldPosture",
        ],
    );
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let expanded = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        expanded.contains("first output line 1")
            && expanded.contains("second output line 1")
            && !expanded.contains("… +"),
        "the open Transcript refolds to expanded at once, dropping the manual Peek: {expanded}"
    );

    // Manually fold the second command, then change `transcript.defaultFoldPosture`
    // back to Folded from the settings panel.
    let expanded_rows = rendered_application_rows_at(&application, 80, 36);
    let test_row = rendered_row(&expanded_rows, "✓ cargo test") as u16;
    left_click_at(&mut application, (4, test_row));
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.defaultFoldPosture");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Folded),
        })
    );
    settings.transcript.default_fold_posture = FoldPosture::Folded;
    deliver_snapshot(
        &mut application,
        settings,
        &[
            "transcript.groups",
            "transcript.imagePreviews",
            "transcript.defaultFoldPosture",
        ],
    );
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let refolded = rendered_application_rows_at(&application, 80, 36).join("\n");
    assert!(
        refolded.contains("✓ cargo check")
            && refolded.contains("✓ cargo test")
            && !refolded.contains("first output line")
            && !refolded.contains("second output line"),
        "switching back to Folded refolds every command in the open Transcript: {refolded}"
    );
}

#[test]
fn changing_transcript_groups_from_the_panel_refolds_the_open_transcript_at_once() {
    use shaman::protocol::GroupPosture;

    let workspace = workspace_dir();
    let mut settings = EffectiveSettings::default();
    settings.transcript.compact_progress = false;
    settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
    settings.aside.initial_visibility = AsideVisibility::Hidden;
    let mut application = client_showing(workspace.path(), settings.clone(), &[]);
    application
        .handle_event(ApplicationEvent::SessionAttached(two_command_session(
            workspace.path(),
        )))
        .expect("attach open Session");

    // Starts collapsed as a single Group header.
    let collapsed = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        collapsed.contains("✓ 2 commands") && !collapsed.contains("cargo check"),
        "Group starts collapsed: {collapsed}"
    );

    // Step `transcript.groups` from collapsed -> expanded in the settings panel.
    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.groups");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptGroups {
            value: Some(GroupPosture::Expanded),
        })
    );
    settings.transcript.groups = GroupPosture::Expanded;
    deliver_snapshot(&mut application, settings.clone(), &["transcript.groups"]);
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let expanded_rows = rendered_application_rows_at(&application, 80, 24);
    let expanded = expanded_rows.join("\n");
    assert!(
        expanded.contains("✓ 2 commands")
            && expanded.contains("✓ cargo check")
            && expanded.contains("✓ cargo test"),
        "changing transcript.groups to expanded opens the Group in the open Transcript: {expanded}"
    );

    // Manually collapse the Group, then step `transcript.groups` to off and
    // reset back to collapsed: the manual override is dropped.
    let group_row = rendered_row(&expanded_rows, "✓ 2 commands") as u16;
    left_click_at(&mut application, (4, group_row));
    let manually_collapsed = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        manually_collapsed.contains("✓ 2 commands") && !manually_collapsed.contains("cargo check"),
        "manual click collapsed the Group: {manually_collapsed}"
    );

    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.groups");
    assert_eq!(
        press(&mut application, KeyCode::Char(' '), KeyModifiers::NONE),
        MutatesSetting(SettingMutation::TranscriptGroups {
            value: Some(GroupPosture::Off),
        })
    );
    settings.transcript.groups = GroupPosture::Off;
    deliver_snapshot(&mut application, settings.clone(), &["transcript.groups"]);
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let ungrouped = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        !ungrouped.contains("2 commands")
            && ungrouped.contains("✓ cargo check")
            && ungrouped.contains("✓ cargo test"),
        "off lays out standalone rows: {ungrouped}"
    );

    open_transcript_tab(&mut application);
    focus_setting(&mut application, "transcript.groups");
    assert_eq!(
        press(&mut application, KeyCode::Char('d'), KeyModifiers::CONTROL),
        MutatesSetting(SettingMutation::TranscriptGroups { value: None })
    );
    settings.transcript.groups = GroupPosture::Collapsed;
    deliver_snapshot(&mut application, settings, &[]);
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);
    let regrouped = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(
        regrouped.contains("✓ 2 commands") && !regrouped.contains("cargo check"),
        "resetting transcript.groups folds the open Transcript back to collapsed: {regrouped}"
    );
}

/// The heading the writing instructions' text editor opens under.
const INSTRUCTIONS_EDITOR: &str = "Writing instructions";
/// What says quietly that the writing instructions have no effect.
const INSTRUCTIONS_INACTIVE: &str = "Applies when writing style is Custom instructions";

fn with_writing_style(
    style: shaman::protocol::WritingStyle,
    instructions: &str,
) -> EffectiveSettings {
    EffectiveSettings {
        source_control: shaman::protocol::SourceControlSettings {
            writing_style: style,
            writing_style_instructions: instructions.to_owned(),
        },
        ..EffectiveSettings::default()
    }
}

fn pins_instructions(text: &str) -> MutatesSetting {
    MutatesSetting(SettingMutation::SourceControlWritingStyleInstructions {
        value: Some(text.to_owned()),
    })
}

/// The writing instructions stand directly beneath the style that follows
/// them whichever is in force, keeping what they hold, and say quietly where
/// they have no effect.
#[test]
fn the_writing_instructions_are_always_shown_and_say_where_they_have_no_effect() {
    use shaman::protocol::WritingStyle::{CustomInstructions, RepositoryConventions};
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_writing_style(RepositoryConventions, "Be brief.\nNo emoji."),
        &["sourceControl.writingStyleInstructions"],
    );
    open_panel(&mut application);
    click_tab(&mut application, "Source control");
    let rows = rendered_application_rows(&application);
    assert_eq!(
        row_index(&rows, "Writing instructions"),
        row_index(&rows, "Writing style") + 1,
        "{rows:?}"
    );
    assert_eq!(
        shown(&application, "Writing instructions"),
        "Be brief. … ●",
        "what they say is kept and shown while another style is in force"
    );
    assert_eq!(
        row_index(&rows, INSTRUCTIONS_INACTIVE),
        row_index(&rows, "Writing instructions") + 1,
        "it is said wherever focus stands: {rows:?}"
    );
    focus_setting(&mut application, "sourceControl.writingStyleInstructions");
    let focused = screen(&application);
    assert!(focused.contains(INSTRUCTIONS_INACTIVE), "{focused}");
    press(&mut application, KeyCode::Down, KeyModifiers::NONE);
    assert_ne!(
        focused_key(&application),
        "sourceControl.writingStyleInstructions",
        "focus passes over it"
    );
    focus_setting(&mut application, "sourceControl.writingStyleInstructions");
    assert!(focused.contains("Enter choose"), "{focused}");

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let opened = screen(&application);
    assert!(
        opened.contains("19 / 2,000")
            && opened.contains("No emoji.")
            && opened.contains(INSTRUCTIONS_INACTIVE),
        "{opened}"
    );
    press(&mut application, KeyCode::Esc, KeyModifiers::NONE);

    deliver_snapshot(
        &mut application,
        with_writing_style(CustomInstructions, "Be brief.\nNo emoji."),
        &["sourceControl.writingStyleInstructions"],
    );
    let followed = screen(&application);
    assert!(!followed.contains(INSTRUCTIONS_INACTIVE), "{followed}");
}

/// The text editor is the panel's surface for a Setting holding several lines
/// of text: it types and breaks lines as the composer does, and saves and
/// gives up as the list editor does.
#[test]
fn the_writing_instructions_are_written_over_several_lines_and_saved_as_one_mutation() {
    let workspace = workspace_dir();
    let mut application = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    open_panel(&mut application);
    click_tab(&mut application, "Source control");
    focus_setting(&mut application, "sourceControl.writingStyleInstructions");
    assert_eq!(shown(&application, INSTRUCTIONS_EDITOR), "none");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    let opened = screen(&application);
    assert!(
        opened.contains("0 / 2,000")
            && opened.contains("How commit messages and pull requests should read")
            && opened.contains("Enter save"),
        "{opened}"
    );

    type_terminal_text(&mut application, "Be brief");
    press(&mut application, KeyCode::Char('j'), KeyModifiers::CONTROL);
    type_terminal_text(&mut application, "No emoji");
    press(&mut application, KeyCode::Up, KeyModifiers::NONE);
    type_terminal_text(&mut application, ".");
    press(&mut application, KeyCode::End, KeyModifiers::NONE);
    press(&mut application, KeyCode::Enter, KeyModifiers::SHIFT);
    let written = screen(&application);
    assert!(
        written.contains("Be brief.") && written.contains("19 / 2,000"),
        "{written}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        pins_instructions("Be brief.\nNo emoji"),
    );
    assert!(
        !screen(&application).contains("/ 2,000"),
        "saving closes it"
    );

    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    type_terminal_text(&mut application, "unwanted");
    assert_eq!(
        press(&mut application, KeyCode::Esc, KeyModifiers::NONE),
        ApplicationTransition::Continue,
        "giving up pins nothing"
    );
    assert!(!screen(&application).contains("/ 2,000"));
}

/// A paste too long is seen whole and cut down by the reader, never cut for
/// them: until it fits, saving says why not and pins nothing. The row's own
/// reset takes the pin away.
#[test]
fn writing_instructions_too_long_are_not_saved_and_reset_unpins_them() {
    let workspace = workspace_dir();
    let mut application = client_showing(
        workspace.path(),
        with_writing_style(
            shaman::protocol::WritingStyle::CustomInstructions,
            "Be brief.",
        ),
        &["sourceControl.writingStyleInstructions"],
    );
    open_panel(&mut application);
    click_tab(&mut application, "Source control");
    focus_setting(&mut application, "sourceControl.writingStyleInstructions");
    press(&mut application, KeyCode::Enter, KeyModifiers::NONE);
    application
        .handle_terminal_event(InputEvent::Paste("x".repeat(1_992)))
        .expect("paste into the editor");
    assert!(screen(&application).contains("2,001 / 2,000"));
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        ApplicationTransition::Continue
    );
    let refused = screen(&application);
    assert!(
        refused.contains("it may run to 2,000 characters at most"),
        "{refused}"
    );
    press(&mut application, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        press(&mut application, KeyCode::Enter, KeyModifiers::NONE),
        pins_instructions(&format!("Be brief.{}", "x".repeat(1_991))),
    );

    assert_eq!(
        invoke(
            &mut application,
            CommandId::InvokeSemantic(SemanticCommandId::SettingsReset)
        ),
        MutatesSetting(SettingMutation::SourceControlWritingStyleInstructions { value: None }),
    );
    for hidden in [
        CommandId::InvokeSemanticText(SemanticCommandId::SettingsTextInsert, "x".to_owned()),
        CommandId::InvokeSemantic(SemanticCommandId::SettingsTextSave),
    ] {
        assert_eq!(
            invoke(&mut application, hidden),
            ApplicationTransition::Continue,
            "input aimed at a closed editor changes nothing"
        );
    }
}

#[test]
fn manage_remote_access_command_opens_local_settings_directly() {
    let workspace = workspace_dir();
    let mut app = client_showing(workspace.path(), EffectiveSettings::default(), &[]);
    invoke(
        &mut app,
        CommandId::InvokeSemantic(SemanticCommandId::RemoteAccessOpen),
    );
    assert_eq!(focused_key(&app), "serving.enabled");
    assert!(screen(&app).contains("This machine"));
}
