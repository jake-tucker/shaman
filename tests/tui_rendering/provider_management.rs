//! Setting ACP Providers up from the TUI: the settings panel's Providers tab
//! listing the Server's inventory, the ACP Registry browser, the manual ACP
//! form, the acts a Provider's source allows, and Onboarding's Providers step
//! over the same inventory.

use std::path::Path;

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};

use crate::tui_rendering::support::{
    MutatesSetting, connected_application, deliver_settings, fixture_instance_id, ready_health,
    rendered_application_rows_at, workspace_dir,
};
use shaman::{
    managed_client::{ManagedEvent, ProviderRefusalKind},
    protocol::{
        AcpChannel, AcpEnv, AcpLaunch, AcpLaunchOutline, AcpProviderPin, EffectiveSettings,
        ManualAcpProvider, ManualAcpProviderSaved, ModelCatalog, ProviderCatalogStatus, ProviderId,
        ProviderInventory, ProviderInventoryEntry, ProviderKind, ProviderModelCatalog,
        ProviderSource, ProviderUnavailability, RegistryCatalog, RegistryCatalogEntry,
        RegistryInstall, SettingMutation,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, ProviderAsk, ProviderFailure,
        ProviderManaged, TerminalFacts, UpdatesChecked,
    },
};

const NARROW: (u16, u16) = (130, 30);
const WIDE: (u16, u16) = (190, 40);

fn screen(application: &Application) -> String {
    rendered_application_rows_at(application, NARROW.0, NARROW.1).join("\n")
}

fn wide(application: &Application) -> String {
    rendered_application_rows_at(application, WIDE.0, WIDE.1).join("\n")
}

fn press_with(
    application: &mut Application,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, modifiers)))
        .expect("handle a key")
}

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    press_with(application, code, KeyModifiers::NONE)
}

fn type_text(application: &mut Application, text: &str) {
    for character in text.chars() {
        press(application, KeyCode::Char(character));
    }
}

fn entry(
    id: &str,
    name: &str,
    kind: ProviderKind,
    source: ProviderSource,
) -> ProviderInventoryEntry {
    ProviderInventoryEntry {
        id: ProviderId::new(id),
        display_name: name.to_owned(),
        kind,
        source,
        shadowed: Vec::new(),
        enabled: source.enabled_by_default(),
        availability: ProviderCatalogStatus::Fresh,
        launch: None,
        registry: None,
        manual: None,
    }
}

fn natives() -> Vec<ProviderInventoryEntry> {
    [
        ("codex", "Codex"),
        ("copilot", "Copilot"),
        ("claude", "Claude"),
    ]
    .into_iter()
    .map(|(id, name)| entry(id, name, ProviderKind::Native, ProviderSource::Native))
    .collect()
}

fn install(id: &str, name: &str, version: &str) -> RegistryInstall {
    RegistryInstall {
        id: ProviderId::new(id),
        name: name.to_owned(),
        version: version.to_owned(),
        channel: AcpChannel::Npx,
        checksum_verified: None,
        update_available: None,
    }
}

/// An inventory holding, beside the Native Providers: Gemini defined by hand
/// over its install from the ACP Registry, with a secret in its env; Qwen
/// installed from the ACP Registry; and Goose and OpenCode found on this
/// machine and never turned on.
fn mixed_inventory() -> ProviderInventory {
    let launch = AcpLaunch {
        command: "gemini".to_owned(),
        args: vec!["--acp".to_owned()],
        env: AcpEnv::from([("GEMINI_API_KEY", "a-very-secret-value")]),
    };
    let mut gemini = entry(
        "gemini",
        "Gemini CLI",
        ProviderKind::Acp,
        ProviderSource::Manual,
    );
    gemini.shadowed = vec![ProviderSource::Registry];
    gemini.registry = Some(install("gemini", "Gemini CLI", "0.4.1"));
    gemini.launch = Some(launch.outline());
    gemini.manual = Some(ManualAcpProvider {
        display_name: Some("Gemini CLI".to_owned()),
        acp: launch,
    });
    let mut qwen = entry(
        "qwen-code",
        "Qwen Code",
        ProviderKind::Acp,
        ProviderSource::Registry,
    );
    qwen.registry = Some(install("qwen-code", "Qwen Code", "1.2.0"));
    qwen.launch = Some(AcpLaunchOutline {
        command: "npx".to_owned(),
        args: vec!["--yes".to_owned(), "@qwen-code/qwen-code@1.2.0".to_owned()],
        env: Vec::new(),
    });
    let mut providers = natives();
    providers.extend([
        entry(
            "opencode",
            "OpenCode",
            ProviderKind::Acp,
            ProviderSource::AutoDetected,
        ),
        qwen,
        entry(
            "goose",
            "Goose",
            ProviderKind::Acp,
            ProviderSource::AutoDetected,
        ),
        gemini,
    ]);
    ProviderInventory { providers }
}

/// Answers the inventory read the Application asked for beside its last
/// transition, which every surface presenting the Providers asks as it
/// arrives.
fn answer_inventory(application: &mut Application, inventory: ProviderInventory) {
    let request = application
        .take_provider_asks()
        .into_iter()
        .rev()
        .find_map(|ask| match ask {
            ApplicationTransition::ReadProviderInventory(request) => Some(request),
            _ => None,
        })
        .expect("the inventory is read afresh");
    application
        .handle_event(ApplicationEvent::ProviderInventoryRead {
            request,
            result: Ok(inventory),
        })
        .expect("hear the inventory");
}

/// The panel open on the Providers tab, the Server having told `inventory`.
fn providers_tab(workspace: &Path, inventory: ProviderInventory) -> Application {
    let mut application = connected_application(workspace);
    deliver_settings(&mut application, EffectiveSettings::default());
    press_with(&mut application, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(&mut application, KeyCode::Char(','));
    assert!(
        matches!(
            press(&mut application, KeyCode::Right),
            ApplicationTransition::ListModels(_)
        ),
        "arriving on the providers tab reads their availability"
    );
    answer_inventory(&mut application, inventory);
    application
}

/// Where the row a list begins with `label` stands among `rows`: a row of
/// the box, past its border and any focus marker, rather than a headline
/// naming it in passing.
fn row_index(rows: &[String], label: &str) -> usize {
    rows.iter()
        .position(|row| {
            row.split('│').any(|part| {
                let part = part.trim_start();
                part.strip_prefix("› ").unwrap_or(part).starts_with(label)
            })
        })
        .unwrap_or_else(|| panic!("no row says {label:?}: {}", rows.join("\n")))
}

/// Walks the panel's focus down to the row saying `label`.
fn focus_row(application: &mut Application, label: &str) {
    for _ in 0..24 {
        if screen(application).contains(&format!("› {label}")) {
            return;
        }
        press(application, KeyCode::Down);
    }
    panic!("never focused {label:?}: {}", screen(application));
}

/// A refusal as `ProviderFailure::of` tells it: what the Server said, as a
/// sentence.
fn failure(kind: ProviderRefusalKind, message: &str) -> ProviderFailure {
    ProviderFailure {
        kind,
        message: shaman_client_model::provider_management::refusal_sentence(message),
    }
}

#[test]
fn the_providers_tab_groups_configured_providers_before_those_only_detected() {
    let workspace = workspace_dir();
    let application = providers_tab(workspace.path(), mixed_inventory());
    let rows = rendered_application_rows_at(&application, NARROW.0, NARROW.1);
    let order = [
        "Configured providers",
        "Codex",
        "Copilot",
        "Claude",
        "Gemini CLI",
        "Qwen Code",
        "Detected on this machine",
        "Goose",
        "OpenCode",
        "Browse ACP registry…",
        "Add manual ACP provider…",
        "Check for updates",
    ]
    .map(|label| row_index(&rows, label));
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "the native providers in fixed order, then the configured ACP providers by ID, then \
         those detected, then the ways to add more: {}",
        rows.join("\n")
    );
    let goose = &rows[row_index(&rows, "Goose")];
    assert!(
        goose.contains("disabled"),
        "a provider only found is off: {goose}"
    );
}

#[test]
fn space_on_a_detected_provider_turns_it_on_and_the_inventory_promotes_it() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    focus_row(&mut application, "Goose");
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        MutatesSetting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("goose"),
            pin: AcpProviderPin::Enabled(Some(true)),
        }),
    );

    let mut settings = EffectiveSettings::default();
    settings.provider.acp.insert(
        ProviderId::new("goose"),
        shaman::protocol::AcpProviderSettings {
            enabled: Some(true),
            ..Default::default()
        },
    );
    deliver_settings(&mut application, settings);
    let mut promoted = mixed_inventory();
    for entry in &mut promoted.providers {
        if entry.id.as_str() == "goose" {
            entry.enabled = true;
        }
    }
    answer_inventory(&mut application, promoted);
    let rows = rendered_application_rows_at(&application, NARROW.0, NARROW.1);
    assert!(
        row_index(&rows, "Goose") < row_index(&rows, "Detected on this machine"),
        "turned on, it joins the configured providers: {}",
        rows.join("\n")
    );
    assert!(
        screen(&application).contains("› Goose"),
        "focus goes with it: {}",
        screen(&application)
    );
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        MutatesSetting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("goose"),
            pin: AcpProviderPin::Enabled(Some(false)),
        }),
        "so a second Space acts on the provider picked, never one that slid into its row"
    );
}

#[test]
fn a_failed_inventory_read_is_said_on_the_tab() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    deliver_settings(&mut application, EffectiveSettings::default());
    press_with(&mut application, KeyCode::Char('x'), KeyModifiers::CONTROL);
    press(&mut application, KeyCode::Char(','));
    press(&mut application, KeyCode::Right);
    let request = application
        .take_provider_asks()
        .into_iter()
        .find_map(|ask| match ask {
            ApplicationTransition::ReadProviderInventory(request) => Some(request),
            _ => None,
        })
        .expect("the inventory is read");
    application
        .handle_event(ApplicationEvent::ProviderInventoryRead {
            request,
            result: Err(failure(ProviderRefusalKind::Failed, "connection refused")),
        })
        .expect("hear the failure");
    let shown = screen(&application);
    assert!(
        shown.contains("Couldn't read providers. Connection refused."),
        "{shown}"
    );
    assert!(
        shown.contains("Codex"),
        "the native providers still list: {shown}"
    );
}

#[test]
fn inventory_reads_are_coalesced_while_one_is_out() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    // The tab is on show, so each push asks the inventory again.
    deliver_settings(&mut application, EffectiveSettings::default());
    let first = application.take_provider_asks();
    assert_eq!(first.len(), 1, "{first:?}");
    for _ in 0..3 {
        deliver_settings(&mut application, EffectiveSettings::default());
    }
    assert!(
        application.take_provider_asks().is_empty(),
        "no second read while one is out"
    );
    let ApplicationTransition::ReadProviderInventory(request) = first[0].clone() else {
        panic!("an inventory read");
    };
    application
        .handle_event(ApplicationEvent::ProviderInventoryRead {
            request,
            result: Ok(mixed_inventory()),
        })
        .expect("hear the inventory");
    assert_eq!(
        application.take_provider_asks().len(),
        1,
        "the one owed goes out once the answer lands"
    );
}

#[test]
fn a_providers_details_name_its_source_what_it_overrides_and_its_env_by_names_alone() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    focus_row(&mut application, "Gemini CLI");
    let pane = wide(&application);
    for said in [
        "Source",
        "Manual",
        "Overrides registry v0.4.1",
        "gemini --acp",
        "GEMINI_API_KEY",
    ] {
        assert!(pane.contains(said), "the details say {said:?}: {pane}");
    }
    assert!(
        !pane.contains("a-very-secret-value"),
        "never an env value in read-only details: {pane}"
    );
    let narrow = screen(&application);
    assert!(
        narrow.contains("Manual · Overrides registry v0.4.1"),
        "a narrow panel's headline names the source: {narrow}"
    );
}

#[test]
fn uninstall_asks_twice_and_a_conflict_is_said_inline() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    focus_row(&mut application, "Qwen Code");
    press(&mut application, KeyCode::Enter);
    focus_row(&mut application, "Uninstall");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "asking once only asks to confirm"
    );
    let asked = screen(&application);
    assert!(
        asked.contains("Uninstall Qwen Code? Past sessions that used it stay readable."),
        "{asked}"
    );
    let ApplicationTransition::ManageProvider {
        request,
        provider,
        ask,
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("asking again uninstalls");
    };
    assert_eq!(
        (provider.as_str(), &ask),
        ("qwen-code", &ProviderAsk::Uninstall)
    );

    application
        .handle_event(ApplicationEvent::ProviderManaged {
            request,
            provider,
            result: Err(failure(
                ProviderRefusalKind::Conflict,
                "a session on qwen-code is working",
            )),
        })
        .expect("hear the refusal");
    let refused = screen(&application);
    assert!(
        refused.contains("Qwen Code: Couldn't uninstall it now. A session on qwen-code is"),
        "the conflict is said where the reader is: {refused}"
    );
}

fn catalog_entry(id: &str, name: &str, supported: bool) -> RegistryCatalogEntry {
    RegistryCatalogEntry {
        id: ProviderId::new(id),
        name: name.to_owned(),
        version: "2.0.0".to_owned(),
        description: format!("{name}, over ACP"),
        website: None,
        repository: None,
        available_channels: if supported {
            vec![AcpChannel::Binary, AcpChannel::Npx]
        } else {
            Vec::new()
        },
        default_channel: supported.then_some(AcpChannel::Binary),
        platform_supported: supported,
        quarantine_reason: None,
        installed_version: None,
        checksum_published: supported.then_some(true),
    }
}

fn registry(stale: bool) -> RegistryCatalog {
    let mut risky = catalog_entry("risky", "Risky Agent", true);
    risky.quarantine_reason = Some("ships an unsigned updater".to_owned());
    let mut unchecked = catalog_entry("unchecked", "Unchecked Agent", true);
    unchecked.checksum_published = Some(false);
    let mut qwen = catalog_entry("qwen-code", "Qwen Code", true);
    qwen.installed_version = Some("1.2.0".to_owned());
    RegistryCatalog {
        entries: vec![
            catalog_entry("elsewhere", "Elsewhere Agent", false),
            qwen,
            risky,
            unchecked,
        ],
        stale,
        fetched_at_millis: 0,
    }
}

/// Opens the ACP Registry browser with `b` and answers its read.
fn open_browser(application: &mut Application, catalog: RegistryCatalog) {
    let ApplicationTransition::ReadAcpRegistry { request, refresh } =
        press(application, KeyCode::Char('b'))
    else {
        panic!("b opens the ACP registry browser, reading it");
    };
    assert!(!refresh, "opening reads what the server read lately");
    application
        .handle_event(ApplicationEvent::AcpRegistryRead {
            request,
            result: Ok(catalog),
        })
        .expect("hear the ACP registry");
}

#[test]
fn the_registry_browser_lists_what_runs_here_first_and_searches_it() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    open_browser(&mut application, registry(false));
    let rows = rendered_application_rows_at(&application, NARROW.0, NARROW.1);
    assert!(
        row_index(&rows, "Qwen Code") < row_index(&rows, "Elsewhere Agent"),
        "an entry this machine cannot run waits at the foot: {}",
        rows.join("\n")
    );
    assert!(rows[row_index(&rows, "Qwen Code")].contains("update available"));
    assert!(rows[row_index(&rows, "Elsewhere Agent")].contains("not available here"));

    type_text(&mut application, "unchecked");
    let searched = screen(&application);
    assert!(!searched.contains("Qwen Code v"), "{searched}");
    assert!(
        searched.contains("unverified checksum"),
        "a download with no checksum says so before installing: {searched}"
    );
    press(&mut application, KeyCode::Tab);
    assert!(
        screen(&application).contains("Channel: npx"),
        "Tab cycles the channel: {}",
        screen(&application)
    );
    let ApplicationTransition::ManageProvider { provider, ask, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter installs the focused entry");
    };
    assert_eq!(provider.as_str(), "unchecked");
    assert_eq!(
        ask,
        ProviderAsk::Install {
            channel: Some(AcpChannel::Npx)
        }
    );
    assert!(
        screen(&application).contains("installing"),
        "the install wears a spinner of its own: {}",
        screen(&application)
    );
}

#[test]
fn a_quarantined_entry_installs_only_once_confirmed() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    open_browser(&mut application, registry(false));
    type_text(&mut application, "risky");
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "the first Enter asks to confirm"
    );
    let asked = screen(&application);
    assert!(asked.contains("Press Enter again to install"), "{asked}");
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::ManageProvider {
            ask: ProviderAsk::Install { .. },
            ..
        }
    ));
}

#[test]
fn an_offline_registry_says_so_and_refresh_reads_it_afresh() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    open_browser(&mut application, registry(true));
    let offline = screen(&application);
    assert!(
        offline.contains("Offline — showing cached registry"),
        "{offline}"
    );
    assert!(matches!(
        press_with(&mut application, KeyCode::Char('r'), KeyModifiers::CONTROL),
        ApplicationTransition::ReadAcpRegistry { refresh: true, .. }
    ));
}

#[test]
fn the_manual_form_judges_its_draft_and_masks_env_values_until_revealed() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    press(&mut application, KeyCode::Char('a'));
    assert!(screen(&application).contains("Add manual ACP provider"));

    type_text(&mut application, "My Agent");
    assert_eq!(
        press_with(&mut application, KeyCode::Char('s'), KeyModifiers::CONTROL),
        ApplicationTransition::Continue
    );
    assert!(
        screen(&application).contains("Not a usable ID"),
        "a malformed ID is refused beside it: {}",
        screen(&application)
    );
    for _ in 0.."My Agent".len() {
        press(&mut application, KeyCode::Backspace);
    }
    type_text(&mut application, "my-agent");
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    type_text(&mut application, "./my-agent");
    press_with(&mut application, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(
        screen(&application).contains("relative path"),
        "a relative command is refused: {}",
        screen(&application)
    );
    for _ in 0.."./".len() {
        press(&mut application, KeyCode::Backspace);
    }
    // The command is now "./my-ag", so it is cleared and typed afresh.
    for _ in 0.."./my-agent".len() {
        press(&mut application, KeyCode::Backspace);
    }
    type_text(&mut application, "my-agent");
    press(&mut application, KeyCode::Down);
    type_text(&mut application, "--acp");
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    type_text(&mut application, "TOKEN=hunter2");
    let masked = screen(&application);
    assert!(masked.contains("TOKEN=••••••••"), "{masked}");
    assert!(!masked.contains("hunter2"), "{masked}");
    press_with(&mut application, KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert!(screen(&application).contains("TOKEN=hunter2"));

    let ApplicationTransition::ManageProvider {
        request,
        provider,
        ask,
    } = press_with(&mut application, KeyCode::Char('s'), KeyModifiers::CONTROL)
    else {
        panic!("a sound draft is saved: {}", screen(&application));
    };
    let ProviderAsk::Define(definition) = &ask else {
        panic!("saving defines the provider by hand");
    };
    assert_eq!(provider.as_str(), "my-agent");
    assert_eq!(definition.acp.command, "my-agent");
    assert_eq!(definition.acp.args, ["--acp"]);
    assert_eq!(
        definition.acp.env.variables().collect::<Vec<_>>(),
        [("TOKEN", "hunter2")]
    );

    application
        .handle_event(ApplicationEvent::ProviderManaged {
            request,
            provider: provider.clone(),
            result: Err(failure(
                ProviderRefusalKind::Invalid,
                "~ cannot be expanded on this machine",
            )),
        })
        .expect("hear the refusal");
    assert!(
        screen(&application).contains("~ cannot be expanded on this machine"),
        "what the server refused is said in the form: {}",
        screen(&application)
    );

    let ApplicationTransition::ManageProvider { request, .. } =
        press_with(&mut application, KeyCode::Char('s'), KeyModifiers::CONTROL)
    else {
        panic!("saving again sends it again");
    };
    let mut saved = entry(
        "my-agent",
        "my-agent",
        ProviderKind::Acp,
        ProviderSource::Manual,
    );
    saved.manual = Some(definition.clone());
    application
        .handle_event(ApplicationEvent::ProviderManaged {
            request,
            provider,
            result: Ok(ProviderManaged::Defined(Box::new(ManualAcpProviderSaved {
                provider: saved,
                draining_sessions: 0,
            }))),
        })
        .expect("hear it saved");
    let after = screen(&application);
    assert!(!after.contains("Add manual ACP provider "), "{after}");
    assert!(after.contains("Saved my-agent."), "{after}");
    assert!(
        application
            .take_provider_asks()
            .iter()
            .any(|ask| matches!(ask, ApplicationTransition::ReadProviderInventory(_))),
        "a saved definition reads the inventory afresh"
    );
}

#[test]
fn editing_a_definition_locks_its_id_and_check_for_updates_says_what_it_found() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    focus_row(&mut application, "Gemini CLI");
    press(&mut application, KeyCode::Enter);
    focus_row(&mut application, "Edit configuration…");
    press(&mut application, KeyCode::Enter);
    let form = screen(&application);
    assert!(form.contains("Edit manual ACP provider"), "{form}");
    assert!(form.contains("gemini  (locked)"), "{form}");
    assert!(form.contains("GEMINI_API_KEY=••••••••"), "{form}");
    press(&mut application, KeyCode::Esc);

    press(&mut application, KeyCode::Esc);
    let ApplicationTransition::CheckProviderUpdates(request) =
        press(&mut application, KeyCode::Char('u'))
    else {
        panic!("u checks for updates");
    };
    let mut updated = mixed_inventory();
    for entry in &mut updated.providers {
        if let Some(install) = entry
            .registry
            .as_mut()
            .filter(|_| entry.id.as_str() == "qwen-code")
        {
            install.update_available = Some("2.0.0".to_owned());
        }
    }
    application
        .handle_event(ApplicationEvent::ProviderUpdatesChecked {
            request,
            result: Ok(UpdatesChecked {
                stale: false,
                inventory: updated,
            }),
        })
        .expect("hear what the check found");
    let checked = screen(&application);
    assert!(
        checked.contains("Updates available: Qwen Code v2.0.0."),
        "{checked}"
    );
}

/// Onboarding offered to a Server whose Native Providers are all missing.
fn onboarding_without_natives(workspace: &Path) -> Application {
    let mut application = Application::new(workspace, TerminalFacts::default());
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(
            ready_health(fixture_instance_id(), 42_424).with_onboarded(false),
        )))
        .expect("connect");
    deliver_settings(&mut application, EffectiveSettings::default());
    push_catalog(&mut application, &[]);
    application
}

fn push_catalog(application: &mut Application, acp: &[(&str, ProviderCatalogStatus)]) {
    let missing = ProviderCatalogStatus::Unavailable {
        reason: ProviderUnavailability::NotInstalled,
        message: "not installed".to_owned(),
        fix: "install it".to_owned(),
    };
    let providers = ["codex", "copilot", "claude"]
        .iter()
        .map(|id| (*id, missing.clone()))
        .chain(acp.iter().cloned())
        .map(|(id, status)| ProviderModelCatalog {
            provider: ProviderId::new(id),
            display_name: id.to_owned(),
            models: Vec::new(),
            status,
            approval_posture: None,
            kind: None,
            capabilities: None,
        })
        .collect();
    application
        .handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
            ModelCatalog { providers },
        )))
        .expect("hear the catalog");
}

#[test]
fn onboarding_with_no_native_provider_completes_through_an_install_from_the_registry() {
    let workspace = workspace_dir();
    let mut application = onboarding_without_natives(workspace.path());
    answer_inventory(
        &mut application,
        ProviderInventory {
            providers: natives(),
        },
    );
    let step = screen(&application);
    assert!(step.contains("Next is locked"), "{step}");
    assert!(step.contains("Install from ACP registry…"), "{step}");

    for _ in 0..3 {
        press(&mut application, KeyCode::Down);
    }
    let ApplicationTransition::ReadAcpRegistry { request, .. } =
        press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter on the install row opens the ACP registry browser");
    };
    application
        .handle_event(ApplicationEvent::AcpRegistryRead {
            request,
            result: Ok(registry(false)),
        })
        .expect("hear the ACP registry");
    type_text(&mut application, "unchecked");
    let ApplicationTransition::ManageProvider {
        request, provider, ..
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter installs");
    };
    let mut installed = install("unchecked", "Unchecked Agent", "2.0.0");
    installed.channel = AcpChannel::Binary;
    installed.checksum_verified = Some(false);
    let transition = application
        .handle_event(ApplicationEvent::ProviderManaged {
            request,
            provider,
            result: Ok(ProviderManaged::Installed(installed.clone())),
        })
        .expect("hear the install");
    assert!(
        matches!(transition, ApplicationTransition::RecheckProviders { .. }),
        "the install landing re-reads every provider: {transition:?}"
    );
    let back = screen(&application);
    assert!(
        back.contains("Step 1 of 4") && !back.contains("┌ ACP registry"),
        "the browser closes, back on the providers step: {back}"
    );

    let mut acp = entry(
        "unchecked",
        "Unchecked Agent",
        ProviderKind::Acp,
        ProviderSource::Registry,
    );
    acp.registry = Some(installed);
    let mut providers = natives();
    providers.push(acp);
    answer_inventory(&mut application, ProviderInventory { providers });
    push_catalog(
        &mut application,
        &[("unchecked", ProviderCatalogStatus::Fresh)],
    );
    let listed = screen(&application);
    assert!(
        listed.contains("[x] Unchecked Agent · available"),
        "{listed}"
    );
    assert!(!listed.contains("Next is locked"), "{listed}");
    for _ in 0..8 {
        if screen(&application).contains("› Confirm") {
            break;
        }
        press(&mut application, KeyCode::Down);
    }
    press(&mut application, KeyCode::Enter);
    assert!(
        screen(&application).contains("Step 2 of 4"),
        "an ACP provider alone passes the step: {}",
        screen(&application)
    );
}

#[test]
fn onboarding_lists_detected_providers_apart_and_space_turns_one_on() {
    let workspace = workspace_dir();
    let mut application = onboarding_without_natives(workspace.path());
    answer_inventory(&mut application, mixed_inventory());
    let rows = rendered_application_rows_at(&application, NARROW.0, NARROW.1);
    assert!(
        row_index(&rows, "[x] Qwen Code") < row_index(&rows, "Detected on this machine")
            && row_index(&rows, "Detected on this machine") < row_index(&rows, "[ ] Goose")
            && row_index(&rows, "[ ] OpenCode") < row_index(&rows, "Install from ACP registry…"),
        "{}",
        rows.join("\n")
    );
    for _ in 0..5 {
        press(&mut application, KeyCode::Down);
    }
    assert_eq!(
        press(&mut application, KeyCode::Char(' ')),
        MutatesSetting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("goose"),
            pin: AcpProviderPin::Enabled(Some(true)),
        }),
        "{}",
        screen(&application)
    );
}

#[test]
fn the_manual_form_scrolls_to_keep_focus_and_save_in_view_on_a_short_screen() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    press(&mut application, KeyCode::Char('a'));
    type_text(&mut application, "many");
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    type_text(&mut application, "many");
    press(&mut application, KeyCode::Down);
    for arg in 0..12 {
        type_text(&mut application, &format!("--arg-{arg}"));
        press(&mut application, KeyCode::Down);
    }
    let short = rendered_application_rows_at(&application, NARROW.0, 24).join("\n");
    assert!(
        short.contains("› Add an argument"),
        "the row focus stands on is in view: {short}"
    );
    assert!(
        short.contains("Save"),
        "Save keeps its place at the foot: {short}"
    );
    assert!(short.contains("Ctrl+S save"), "{short}");
    for _ in 0..13 {
        press(&mut application, KeyCode::Up);
    }
    let top = rendered_application_rows_at(&application, NARROW.0, 24).join("\n");
    assert!(
        top.contains("› many"),
        "scrolled back up to the command: {top}"
    );
}

#[test]
fn the_registry_browser_forgets_an_old_install_and_reads_the_catalog_again_when_one_lands() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    open_browser(&mut application, registry(false));
    type_text(&mut application, "unchecked");
    let ApplicationTransition::ManageProvider {
        request, provider, ..
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter installs");
    };
    let mut installed = install("unchecked", "Unchecked Agent", "2.0.0");
    installed.checksum_verified = Some(false);
    application
        .handle_event(ApplicationEvent::ProviderManaged {
            request,
            provider,
            result: Ok(ProviderManaged::Installed(installed)),
        })
        .expect("hear the install");
    assert!(
        application.take_provider_asks().iter().any(|ask| matches!(
            ask,
            ApplicationTransition::ReadAcpRegistry { refresh: false, .. }
        )),
        "the catalog is read again so its badges follow the install"
    );
    assert_eq!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::Continue,
        "an entry installed from here is not installed again"
    );
    assert!(screen(&application).contains("Unchecked Agent is installed"));

    press(&mut application, KeyCode::Esc);
    open_browser(&mut application, registry(false));
    type_text(&mut application, "unchecked");
    let reopened = screen(&application);
    assert!(
        !reopened.contains("· installed"),
        "an install from before is the catalog's to say, which says it is not: {reopened}"
    );
}

#[test]
fn an_install_that_fails_after_the_browser_closed_raises_a_notice() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    open_browser(&mut application, registry(false));
    type_text(&mut application, "unchecked");
    let ApplicationTransition::ManageProvider {
        request, provider, ..
    } = press(&mut application, KeyCode::Enter)
    else {
        panic!("Enter installs");
    };
    press(&mut application, KeyCode::Esc);
    application
        .handle_event(ApplicationEvent::ProviderManaged {
            request,
            provider,
            result: Err(failure(
                ProviderRefusalKind::AcpRegistry,
                "download timed out",
            )),
        })
        .expect("hear the failure");
    press(&mut application, KeyCode::Esc);
    let shown = screen(&application);
    assert!(
        shown.contains("unchecked: Couldn't install it. Download timed out."),
        "{shown}"
    );
}

#[test]
fn onboarding_recheck_reads_the_inventory_again() {
    let workspace = workspace_dir();
    let mut application = onboarding_without_natives(workspace.path());
    answer_inventory(
        &mut application,
        ProviderInventory {
            providers: natives(),
        },
    );
    assert!(matches!(
        press(&mut application, KeyCode::Char('r')),
        ApplicationTransition::RecheckProviders { .. }
    ));
    assert!(
        application
            .take_provider_asks()
            .iter()
            .any(|ask| matches!(ask, ApplicationTransition::ReadProviderInventory(_))),
        "a provider installed elsewhere is listed too"
    );
}

#[test]
fn the_shared_provider_commands_act_on_the_providers_tab() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    assert!(
        matches!(
            press(&mut application, KeyCode::Char('r')),
            ApplicationTransition::ListModels(_)
        ),
        "r re-checks every enabled provider's availability"
    );
    focus_row(&mut application, "Qwen Code");
    press(&mut application, KeyCode::Enter);
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(
                shaman::tui::CommandId::InvokeSemantic(
                    shaman::tui::SemanticCommandId::SettingsProviderToggle,
                ),
            ))
            .expect("toggle"),
        MutatesSetting(SettingMutation::ProviderAcp {
            provider: ProviderId::new("qwen-code"),
            pin: AcpProviderPin::Enabled(Some(false)),
        }),
        "the toggle turns the provider in focus off from among its own items"
    );
}

/// The inventory beside the Native Providers, Qwen offering an update to
/// v2.0.0 from the ACP Registry.
fn qwen_offering_an_update() -> ProviderInventory {
    let mut inventory = mixed_inventory();
    for entry in &mut inventory.providers {
        if entry.id.as_str() == "qwen-code"
            && let Some(install) = entry.registry.as_mut()
        {
            install.update_available = Some("2.0.0".to_owned());
        }
    }
    inventory
}

/// Steps in to Qwen's own items and presses its update, which reads the ACP
/// Registry's catalog first: answers the request it is read under.
fn press_qwens_update(application: &mut Application) -> shaman::tui::ProviderRequest {
    focus_row(application, "Qwen Code");
    press(application, KeyCode::Enter);
    focus_row(application, "Update to v2.0.0");
    let ApplicationTransition::ReadAcpRegistry { request, refresh } =
        press(application, KeyCode::Enter)
    else {
        panic!("updating reads the catalog first: {}", screen(application));
    };
    assert!(!refresh, "as the server read it lately");
    request
}

#[test]
fn an_update_from_a_providers_details_asks_first_where_the_registry_quarantined_it() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), qwen_offering_an_update());
    let request = press_qwens_update(&mut application);
    let mut catalog = registry(false);
    for entry in &mut catalog.entries {
        if entry.id.as_str() == "qwen-code" {
            entry.quarantine_reason = Some("ships an unsigned updater".to_owned());
        }
    }
    assert_eq!(
        application
            .handle_event(ApplicationEvent::AcpRegistryRead {
                request,
                result: Ok(catalog),
            })
            .expect("hear the catalog"),
        ApplicationTransition::Continue,
        "nothing is updated before the reader says so"
    );
    let asked = wide(&application);
    assert!(
        asked.contains("The ACP registry quarantined v2.0.0: Ships an unsigned"),
        "{asked}"
    );
    assert!(
        asked.contains("Press Enter again to update anyway."),
        "{asked}"
    );
    assert!(asked.contains("Enter to confirm"), "{asked}");
    assert!(
        matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::ManageProvider {
                ask: ProviderAsk::Update { channel: None },
                ref provider,
                ..
            } if provider.as_str() == "qwen-code"
        ),
        "asking again is the reader's word, through the channel installed from"
    );

    // Walking away takes the question back, so the next press reads again.
    let mut application = providers_tab(workspace.path(), qwen_offering_an_update());
    let request = press_qwens_update(&mut application);
    let mut catalog = registry(false);
    catalog.entries[1].quarantine_reason = Some("ships an unsigned updater".to_owned());
    application
        .handle_event(ApplicationEvent::AcpRegistryRead {
            request,
            result: Ok(catalog),
        })
        .expect("hear the catalog");
    press(&mut application, KeyCode::Up);
    press(&mut application, KeyCode::Down);
    assert!(
        matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::ReadAcpRegistry { .. }
        ),
        "{}",
        screen(&application)
    );
}

#[test]
fn an_update_from_a_providers_details_goes_ahead_where_the_registry_quarantined_nothing() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), qwen_offering_an_update());
    let request = press_qwens_update(&mut application);
    assert!(
        matches!(
            application
                .handle_event(ApplicationEvent::AcpRegistryRead {
                    request,
                    result: Ok(registry(false)),
                })
                .expect("hear the catalog"),
            ApplicationTransition::ManageProvider {
                ask: ProviderAsk::Update { channel: None },
                ..
            }
        ),
        "nothing quarantined updates at once"
    );
    assert!(
        screen(&application).contains("Updating Qwen Code…"),
        "{}",
        screen(&application)
    );

    // The shared command updates the Provider in focus too.
    let mut application = providers_tab(workspace.path(), qwen_offering_an_update());
    focus_row(&mut application, "Qwen Code");
    assert!(matches!(
        application
            .handle_event(ApplicationEvent::Command(
                shaman::tui::CommandId::InvokeSemantic(
                    shaman::tui::SemanticCommandId::SettingsProviderUpdate,
                ),
            ))
            .expect("update"),
        ApplicationTransition::ReadAcpRegistry { refresh: false, .. }
    ));
}

#[test]
fn an_update_from_the_registry_browser_goes_through_the_channel_cycled_to() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    open_browser(&mut application, registry(false));
    type_text(&mut application, "qwen");
    press(&mut application, KeyCode::Tab);
    assert!(
        matches!(
            press(&mut application, KeyCode::Enter),
            ApplicationTransition::ManageProvider {
                ask: ProviderAsk::Update {
                    channel: Some(AcpChannel::Binary),
                },
                ..
            }
        ),
        "the update goes through binary, cycled to from npx: {}",
        screen(&application)
    );
}

#[test]
fn a_check_for_updates_made_offline_says_so() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), mixed_inventory());
    let ApplicationTransition::CheckProviderUpdates(request) =
        press(&mut application, KeyCode::Char('u'))
    else {
        panic!("u checks for updates");
    };
    application
        .handle_event(ApplicationEvent::ProviderUpdatesChecked {
            request,
            result: Ok(UpdatesChecked {
                stale: true,
                inventory: mixed_inventory(),
            }),
        })
        .expect("hear what the check found");
    let checked = wide(&application);
    assert!(
        checked.contains("Offline: updates are judged by what the ACP registry")
            && !checked.contains("│ Every installed provider"),
        "the offline note leads what the check found: {checked}"
    );
}

#[test]
fn an_update_asked_from_the_providers_row_steps_onto_its_question_rather_than_leave_it_unseen() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), qwen_offering_an_update());
    focus_row(&mut application, "Qwen Code");
    let update = || {
        ApplicationEvent::Command(shaman::tui::CommandId::InvokeSemantic(
            shaman::tui::SemanticCommandId::SettingsProviderUpdate,
        ))
    };
    let ApplicationTransition::ReadAcpRegistry { request, .. } =
        application.handle_event(update()).expect("update")
    else {
        panic!("the command reads the catalog first");
    };
    let mut catalog = registry(false);
    catalog.entries[1].quarantine_reason = Some("ships an unsigned updater".to_owned());
    application
        .handle_event(ApplicationEvent::AcpRegistryRead {
            request,
            result: Ok(catalog),
        })
        .expect("hear the catalog");
    let asked = wide(&application);
    assert!(
        asked.contains("› Update to v2.0.0"),
        "the keys step onto the update: {asked}"
    );
    assert!(
        asked.contains("The ACP registry quarantined v2.0.0")
            && asked.contains("Press Enter again to update anyway."),
        "and its question is on show: {asked}"
    );
    assert!(
        matches!(
            application.handle_event(update()).expect("update"),
            ApplicationTransition::ManageProvider {
                ask: ProviderAsk::Update { channel: None },
                ..
            }
        ),
        "asked again, seen, it is the reader's word"
    );
}

#[test]
fn an_update_judged_by_a_registry_read_offline_says_so_and_asks() {
    let workspace = workspace_dir();
    let mut application = providers_tab(workspace.path(), qwen_offering_an_update());
    let request = press_qwens_update(&mut application);
    assert_eq!(
        application
            .handle_event(ApplicationEvent::AcpRegistryRead {
                request,
                result: Ok(registry(true)),
            })
            .expect("hear the catalog"),
        ApplicationTransition::Continue,
        "what was read before is not taken as fresh"
    );
    let asked = wide(&application);
    assert!(
        asked.contains("Offline: whether v2.0.0 is quarantined is judged by"),
        "{asked}"
    );
    assert!(asked.contains("Enter to confirm"), "{asked}");
    assert!(matches!(
        press(&mut application, KeyCode::Enter),
        ApplicationTransition::ManageProvider {
            ask: ProviderAsk::Update { channel: None },
            ..
        }
    ));
}
