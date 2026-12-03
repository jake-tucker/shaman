use std::path::PathBuf;

use rune::TextEdit;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::ManagedEvent;
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AppearanceMode, ChildDirectory, DerivationErrand, DirectoryListing, DirectorySourceControl,
    EffectiveSettings, ModelAvailability, ModelCatalog, ModelDescriptor, ModelId,
    ModelOptionChoice, ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId, ModelOptionKind,
    ModelOptionSelection, ModelOptionValue, Outlook, ProviderCatalogStatus, ProviderId,
    ProviderInventory, ProviderInventoryEntry, ProviderKind, ProviderModelCatalog, ProviderSource,
    ProviderUnavailability, SettingMutation, SettingsSnapshot,
};

use super::*;
use crate::run::Ask;
use crate::run::own::{OwnAnswer, OwnRequest, ProvidersAnswer, ProvidersRequest};
use crate::testing::{
    Opened, Opening, answered_with_onboarding, asked, find, hand, hand_own, land, press, running,
    server, settings, settings_as, text_of,
};

fn attach_with_onboarding(
    onboarded: bool,
) -> (
    rune::Runtime<Window>,
    shaman_client_runtime::Replies<crate::run::Desktop>,
) {
    let Opened { mut rt, .. } = Opening::new().open();
    let (replier, replies) = shaman_client_runtime::replies();
    land(&mut rt, crate::start::StartEvent::Running(replier));
    land(&mut rt, server(ManagedEvent::Connecting));
    land(
        &mut rt,
        answered_with_onboarding(uuid::Uuid::new_v4(), onboarded),
    );
    land(&mut rt, settings(AppearanceMode::System));
    (rt, replies)
}

fn sample_inventory() -> ProviderInventory {
    ProviderInventory {
        providers: vec![
            ProviderInventoryEntry {
                id: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                kind: ProviderKind::Native,
                source: ProviderSource::Native,
                shadowed: Vec::new(),
                enabled: false,
                availability: ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "Not signed in".to_owned(),
                    fix: "Run `codex login` in a terminal.".to_owned(),
                },
                launch: None,
                registry: None,
                manual: None,
            },
            ProviderInventoryEntry {
                id: ProviderId::new("copilot"),
                display_name: "Copilot".to_owned(),
                kind: ProviderKind::Native,
                source: ProviderSource::Native,
                shadowed: Vec::new(),
                enabled: false,
                availability: ProviderCatalogStatus::Fresh,
                launch: None,
                registry: None,
                manual: None,
            },
            ProviderInventoryEntry {
                id: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                kind: ProviderKind::Native,
                source: ProviderSource::Native,
                shadowed: Vec::new(),
                enabled: false,
                availability: ProviderCatalogStatus::Fresh,
                launch: None,
                registry: None,
                manual: None,
            },
        ],
    }
}

fn sample_catalog() -> ModelCatalog {
    let haiku = ModelDescriptor {
        provider: ProviderId::new("claude"),
        id: ModelId::new("claude-haiku-4-5"),
        display_name: "Claude Haiku 4.5".to_owned(),
        description: "Fast and inexpensive".to_owned(),
        is_default: true,
        options: vec![ModelOptionDescriptor {
            id: ModelOptionId::new("thinking"),
            label: "Thinking".to_owned(),
            description: None,
            role: shaman_protocol::ModelOptionRole::ReasoningEffort,
            kind: ModelOptionKind::Select {
                choices: vec![
                    ModelOptionChoice {
                        id: ModelOptionChoiceId::new("off"),
                        label: "Off".to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    },
                    ModelOptionChoice {
                        id: ModelOptionChoiceId::new("low"),
                        label: "Low".to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    },
                ],
                default: ModelOptionChoiceId::new("off"),
            },
        }],
        availability: ModelAvailability::Available,
        details: Default::default(),
    };
    let copilot_model = ModelDescriptor {
        provider: ProviderId::new("copilot"),
        id: ModelId::new("gpt-4.1-mini"),
        display_name: "GPT-4.1 Mini".to_owned(),
        description: String::new(),
        is_default: true,
        options: Vec::new(),
        availability: ModelAvailability::Available,
        details: Default::default(),
    };
    ModelCatalog {
        providers: vec![
            ProviderModelCatalog {
                provider: ProviderId::new("claude"),
                display_name: "Claude".to_owned(),
                kind: Some(ProviderKind::Native),
                capabilities: None,
                approval_posture: None,
                status: ProviderCatalogStatus::Fresh,
                models: vec![haiku],
            },
            ProviderModelCatalog {
                provider: ProviderId::new("copilot"),
                display_name: "Copilot".to_owned(),
                kind: Some(ProviderKind::Native),
                capabilities: None,
                approval_posture: None,
                status: ProviderCatalogStatus::Fresh,
                models: vec![copilot_model],
            },
            ProviderModelCatalog {
                provider: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                kind: Some(ProviderKind::Native),
                capabilities: None,
                approval_posture: None,
                status: ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "Not signed in".to_owned(),
                    fix: "Run `codex login` in a terminal.".to_owned(),
                },
                models: Vec::new(),
            },
        ],
    }
}

fn deliver_inventory(rt: &mut rune::Runtime<Window>, asks: &[Ask], inventory: ProviderInventory) {
    let read_id = asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Own(OwnRequest::Providers(ProvidersRequest::Read { request_id })) => {
                Some(*request_id)
            }
            _ => None,
        })
        .expect("expected ProvidersRequest::Read");
    hand_own(
        rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: read_id,
            result: Ok(inventory),
        }),
    );
}

#[test]
fn attaching_to_unonboarded_server_opens_onboarding_and_external_onboarded_withdraws_it() {
    let (mut rt, mut replies) = attach_with_onboarding(false);

    // Offered onboarding opens automatically on Step 1 (Providers), covering the workspace.
    assert!(rt.state.onboarding.is_open());
    assert_eq!(
        rt.state.onboarding.opening,
        Some(OnboardingOpening::Offered)
    );
    assert!(find(&rt, ROOT_KEY).is_some());
    assert_eq!(text_of(&rt, STEP_TITLE_KEY), "Providers");
    assert!(find(&rt, "notice-strip-text").is_none());

    // Opening asks the Server for its provider inventory.
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Own(OwnRequest::Providers(ProvidersRequest::Read { .. }))
        )),
        "expected provider inventory read on onboarding open: {asks:?}"
    );

    // When another Client (e.g. the TUI) finishes onboarding, Onboarded(true) withdraws the offered flow.
    land(&mut rt, server(ManagedEvent::Onboarded(true)));
    assert!(!rt.state.onboarding.is_open());
    assert!(find(&rt, ROOT_KEY).is_none());
    assert!(find(&rt, "composer").is_some());
}

#[test]
fn skipping_onboarding_marks_server_onboarded_and_returns_to_workspace() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let _ = asked(&mut replies);

    assert!(find(&rt, SKIP_KEY).is_some());
    press(&mut rt, SKIP_KEY);

    assert!(!rt.state.onboarding.is_open());
    assert!(find(&rt, ROOT_KEY).is_none());
    assert!(find(&rt, "composer").is_some());

    let asks = asked(&mut replies);
    assert!(
        asks.iter()
            .any(|ask| matches!(ask, Ask::Own(OwnRequest::MarkOnboarded { .. }))),
        "skipping onboarding must mark the Server onboarded: {asks:?}"
    );

    // A late Onboarded(false) on the same connection does not re-open a dismissed flow.
    land(&mut rt, server(ManagedEvent::Onboarded(false)));
    assert!(!rt.state.onboarding.is_open());
}

#[test]
fn requesting_onboarding_opens_it_and_stays_open_across_onboarded_true() {
    let Opened { mut rt, .. } = Opening::new().open();
    let mut replies = running(&mut rt);
    let _ = asked(&mut replies);

    // Server is already onboarded, so onboarding did not auto-open.
    assert!(!rt.state.onboarding.is_open());

    // Reader explicitly invokes OnboardingOpen (as /onboarding or Command Palette does).
    rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::OnboardingOpen, tx));
    });
    rt.frame(0.0);

    assert!(rt.state.onboarding.is_open());
    assert_eq!(
        rt.state.onboarding.opening,
        Some(OnboardingOpening::Requested)
    );
    assert!(find(&rt, ROOT_KEY).is_some());

    // An Onboarded(true) event does NOT withdraw a flow the reader explicitly requested.
    land(&mut rt, server(ManagedEvent::Onboarded(true)));
    assert!(rt.state.onboarding.is_open());
}

#[test]
fn providers_step_starts_locked_with_default_disabled_providers_and_unlocks_when_available_enabled()
{
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    land(
        &mut rt,
        server(ManagedEvent::ModelCatalog(sample_catalog())),
    );

    // All native providers default to disabled, so Continue is locked and does not advance.
    assert_eq!(
        text_of(&rt, LOCK_NOTE_KEY),
        "Enable at least one provider to continue."
    );
    press(&mut rt, NEXT_KEY);
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Providers);

    // Enabling an unavailable provider (Codex) surfaces its plain fix hint and keeps Continue locked.
    press(&mut rt, &provider_card_key(&ProviderId::new("codex")));
    let mut_asks = asked(&mut replies);
    let codex_req = mut_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) if matches!(
                **mutation,
                SettingMutation::ProviderCodexEnabled { value: Some(true) }
            ) =>
            {
                Some(*request_id)
            }
            _ => None,
        })
        .expect("expected ProviderCodexEnabled(true)");

    // While toggle is in flight, Continue stays locked.
    press(&mut rt, NEXT_KEY);
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Providers);

    let mut snap = SettingsSnapshot::default();
    snap.settings.provider.codex.enabled = true;
    hand(
        &mut rt,
        RuntimeEvent::SettingMutated {
            request_id: codex_req,
            snapshot: Box::new(snap.clone()),
        },
    );
    assert_eq!(
        text_of(&rt, LOCK_NOTE_KEY),
        "No enabled provider is currently available."
    );
    assert_eq!(
        text_of(&rt, &provider_fix_key(&ProviderId::new("codex"))),
        "Run codex login in a terminal."
    );
    press(&mut rt, NEXT_KEY);
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Providers);

    // Enabling an available provider (Claude) unlocks Continue once saved.
    press(&mut rt, &provider_card_key(&ProviderId::new("claude")));
    let claude_asks = asked(&mut replies);
    let claude_req = claude_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) if matches!(
                **mutation,
                SettingMutation::ProviderClaudeEnabled { value: Some(true) }
            ) =>
            {
                Some(*request_id)
            }
            _ => None,
        })
        .expect("expected ProviderClaudeEnabled(true)");
    snap.settings.provider.claude.enabled = true;
    hand(
        &mut rt,
        RuntimeEvent::SettingMutated {
            request_id: claude_req,
            snapshot: Box::new(snap),
        },
    );
    assert!(find(&rt, LOCK_NOTE_KEY).is_none());
    press(&mut rt, NEXT_KEY);
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Derivation);
}

#[test]
fn providers_step_recheck_and_acp_registry_browser_work_inline() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());

    press(&mut rt, RECHECK_KEY);
    let recheck_asks = asked(&mut replies);
    assert!(
        recheck_asks.iter().any(|ask| matches!(
            ask,
            Ask::Own(OwnRequest::Providers(
                ProvidersRequest::RecheckAvailability { .. }
            ))
        )),
        "expected RecheckAvailability: {recheck_asks:?}"
    );

    press(&mut rt, BROWSE_REGISTRY_KEY);
    let registry_asks = asked(&mut replies);
    assert!(
        registry_asks.iter().any(|ask| matches!(
            ask,
            Ask::Own(OwnRequest::Providers(ProvidersRequest::ReadRegistry { .. }))
        )),
        "expected ReadRegistry: {registry_asks:?}"
    );
    assert!(find(&rt, REGISTRY_BACK_KEY).is_some());

    press(&mut rt, REGISTRY_BACK_KEY);
    assert_eq!(
        rt.state.settings.providers.subview,
        crate::settings::providers::ProvidersSubview::Detail
    );
    assert!(find(&rt, BROWSE_REGISTRY_KEY).is_some());
}

#[test]
fn esc_leaves_registry_subview_before_skipping_onboarding() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    let _ = asked(&mut replies);

    press(&mut rt, BROWSE_REGISTRY_KEY);
    assert_eq!(
        rt.state.settings.providers.subview,
        crate::settings::providers::ProvidersSubview::Registry
    );

    let esc = rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    };
    rt.key(esc.clone());
    rt.frame(0.0);
    assert_eq!(
        rt.state.settings.providers.subview,
        crate::settings::providers::ProvidersSubview::Detail,
        "first Esc leaves the inline ACP registry back to Providers"
    );
    assert!(rt.state.onboarding.is_open());

    rt.key(esc);
    rt.frame(0.0);
    assert!(
        !rt.state.onboarding.is_open(),
        "second Esc skips onboarding"
    );
    let skip_asks = asked(&mut replies);
    assert!(
        skip_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Own(OwnRequest::MarkOnboarded { .. }))),
        "Esc skip marks the offered Server onboarded: {skip_asks:?}"
    );
}

#[test]
fn derivation_step_pins_model_with_options_handles_refusal_and_advances_on_success() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    land(
        &mut rt,
        settings_as(|s| {
            s.provider.claude.enabled = true;
        }),
    );
    land(
        &mut rt,
        server(ManagedEvent::ModelCatalog(sample_catalog())),
    );
    let _ = asked(&mut replies);

    // Advance from Step 1 -> Step 2 (Derivation).
    press(&mut rt, NEXT_KEY);
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Derivation);
    assert_eq!(text_of(&rt, STEP_TITLE_KEY), "Derivation");

    // Claude's model is offered, while disabled Copilot's model is NOT offered.
    let haiku_key = derivation::model_chip_key(&ProviderId::new("claude"), "claude-haiku-4-5");
    let copilot_key = derivation::model_chip_key(&ProviderId::new("copilot"), "gpt-4.1-mini");
    assert!(find(&rt, &haiku_key).is_some());
    assert!(find(&rt, &copilot_key).is_none());

    // Select Claude Haiku 4.5 and pick its Thinking = Low option.
    press(&mut rt, &haiku_key);
    press(&mut rt, &derivation::option_choice_key("thinking", "low"));
    press(&mut rt, NEXT_KEY);

    let save_asks = asked(&mut replies);
    let (req_id, mutation) = save_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) => Some((*request_id, (**mutation).clone())),
            _ => None,
        })
        .expect("expected DerivationErrand mutation");
    match mutation {
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(selection)),
        } => {
            assert_eq!(selection.provider, ProviderId::new("claude"));
            assert_eq!(selection.model, ModelId::new("claude-haiku-4-5"));
            assert!(selection.options.contains(&ModelOptionSelection {
                id: ModelOptionId::new("thinking"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new("low"),
                },
            }));
        }
        other => panic!("unexpected mutation: {other:?}"),
    }

    // Refusal holds on Step 2 and displays an error.
    hand(
        &mut rt,
        RuntimeEvent::SettingMutationFailed {
            request_id: req_id,
            error: "disk full".to_owned(),
        },
    );
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Derivation);
    assert!(text_of(&rt, derivation::ERROR_KEY).contains("disk full"));

    // Retrying and landing SettingMutated advances to Step 3 (Workspace roots).
    press(&mut rt, NEXT_KEY);
    let retry_id = asked(&mut replies)
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting { request_id, .. }) => Some(*request_id),
            _ => None,
        })
        .expect("expected retry mutation");
    let saved_providers = rt.state.model.settings().provider.clone();
    hand(
        &mut rt,
        RuntimeEvent::SettingMutated {
            request_id: retry_id,
            snapshot: Box::new(SettingsSnapshot {
                settings: EffectiveSettings {
                    provider: saved_providers,
                    ..EffectiveSettings::default()
                },
                ..SettingsSnapshot::default()
            }),
        },
    );
    assert_eq!(rt.state.onboarding.step, OnboardingStep::WorkspaceRoots);
    assert_eq!(text_of(&rt, STEP_TITLE_KEY), "Workspace roots");
}

#[test]
fn roots_step_validates_browses_with_directory_browser_saves_and_marks_onboarded() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    land(
        &mut rt,
        settings_as(|s| {
            s.provider.claude.enabled = true;
        }),
    );
    let _ = asked(&mut replies);

    // Jump straight to Step 3 via the rail.
    press(&mut rt, &rail_step_key(OnboardingStep::WorkspaceRoots));
    assert_eq!(rt.state.onboarding.step, OnboardingStep::WorkspaceRoots);

    // Relative path is refused by WORKSPACE_ROOTS_LIST validation.
    rt.update(|w, _| w.onboarding.roots_input = TextEdit::new("relative/dir"));
    rt.frame(0.0);
    press(&mut rt, roots::ADD_KEY);
    assert!(find(&rt, roots::ERROR_KEY).is_some());
    assert!(rt.state.onboarding.roots_draft.is_empty());

    // Valid tilde path is added.
    rt.update(|w, _| w.onboarding.roots_input = TextEdit::new("~/Projects"));
    rt.frame(0.0);
    press(&mut rt, roots::ADD_KEY);
    assert_eq!(rt.state.onboarding.roots_draft, ["~/Projects"]);
    assert!(find(&rt, &roots::root_row_key(0)).is_some());

    // Browse… opens the real Directory Browser with FromOnboarding provenance on Local.
    press(&mut rt, roots::BROWSE_KEY);
    assert!(rt.state.model.directory_browser().opened_from_onboarding());
    assert_eq!(
        text_of(&rt, "directory-browser-title"),
        "Choose a workspace root"
    );
    let list_ask = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory {
                outlook,
                listing_id,
                ..
            }) => Some((outlook, listing_id)),
            _ => None,
        })
        .expect("expected ListDirectory ask");
    assert_eq!(list_ask.0, Outlook::Local);

    let root_dir = PathBuf::from(if cfg!(windows) {
        r"C:\Users\someone"
    } else {
        "/Users/someone"
    });
    let chosen_dir = root_dir.join("work");
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id: list_ask.1,
            result: Ok(DirectoryListing {
                root: root_dir.clone(),
                parent: root_dir.parent().map(PathBuf::from),
                source_control: DirectorySourceControl::Plain,
                children: vec![ChildDirectory {
                    name: "work".to_owned(),
                    path: chosen_dir.clone(),
                    source_control: DirectorySourceControl::Plain,
                    hidden: false,
                }],
            }),
        },
    );
    // Focus child row "work" and press Choose ("Add work").
    press(&mut rt, "directory-browser-row-1");
    assert!(
        text_of(&rt, "directory-browser-choose").starts_with("Add work"),
        "expected Add work button, got {:?}",
        text_of(&rt, "directory-browser-choose")
    );
    press(&mut rt, "directory-browser-choose");

    assert!(!rt.state.model.directory_browser().is_open());
    assert!(rt.state.onboarding.is_open());
    assert_eq!(
        rt.state.onboarding.roots_draft,
        ["~/Projects", &chosen_dir.to_string_lossy()]
    );

    // Remove the first root, leaving only the browsed directory.
    press(&mut rt, &roots::root_remove_key(0));
    assert_eq!(
        rt.state.onboarding.roots_draft,
        [chosen_dir.to_string_lossy().into_owned()]
    );

    // Finish pins WorkspaceRoots, then marks the Server onboarded once saved.
    press(&mut rt, NEXT_KEY);
    let save_asks = asked(&mut replies);
    let (roots_req, mutation) = save_asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) => Some((*request_id, (**mutation).clone())),
            _ => None,
        })
        .expect("expected WorkspaceRoots mutation");
    assert_eq!(
        mutation,
        SettingMutation::WorkspaceRoots {
            value: Some(vec![chosen_dir.to_string_lossy().into_owned()]),
        }
    );
    assert!(rt.state.onboarding.is_open(), "holds open until save lands");

    hand(
        &mut rt,
        RuntimeEvent::SettingMutated {
            request_id: roots_req,
            snapshot: Box::new(SettingsSnapshot::default()),
        },
    );
    assert!(!rt.state.onboarding.is_open());
    assert!(find(&rt, "composer").is_some());
    let finish_asks = asked(&mut replies);
    assert!(
        finish_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Own(OwnRequest::MarkOnboarded { .. }))),
        "finishing onboarding must mark Server onboarded: {finish_asks:?}"
    );
}

#[test]
fn finishing_roots_unchanged_skips_setting_mutation_and_marks_onboarded() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    land(
        &mut rt,
        settings_as(|s| {
            s.provider.claude.enabled = true;
        }),
    );
    let _ = asked(&mut replies);

    press(&mut rt, &rail_step_key(OnboardingStep::WorkspaceRoots));
    press(&mut rt, NEXT_KEY);

    assert!(!rt.state.onboarding.is_open());
    let finish_asks = asked(&mut replies);
    assert!(
        finish_asks
            .iter()
            .all(|ask| !matches!(ask, Ask::Runtime(RuntimeRequest::MutateSetting { .. }))),
        "unchanged roots must not send MutateSetting: {finish_asks:?}"
    );
    assert!(
        finish_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Own(OwnRequest::MarkOnboarded { .. }))),
        "expected MarkOnboarded: {finish_asks:?}"
    );
}

#[test]
fn refused_provider_toggle_shows_error_on_step_1() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    let _ = asked(&mut replies);

    press(&mut rt, &provider_card_key(&ProviderId::new("claude")));
    let req_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting { request_id, .. }) => Some(request_id),
            _ => None,
        })
        .expect("expected provider enablement mutation");

    hand(
        &mut rt,
        RuntimeEvent::SettingMutationFailed {
            request_id: req_id,
            error: "config file is read-only".to_owned(),
        },
    );
    assert_eq!(
        text_of(&rt, providers::TOGGLE_ERROR_KEY),
        crate::settings::SAVE_FAILED_MESSAGE,
        "refused provider toggle must render its error on Step 1"
    );
}

#[test]
fn jumping_to_step_3_from_derivation_saves_pending_derivation_change() {
    let (mut rt, mut replies) = attach_with_onboarding(false);
    let asks = asked(&mut replies);
    deliver_inventory(&mut rt, &asks, sample_inventory());
    land(
        &mut rt,
        settings_as(|s| {
            s.provider.claude.enabled = true;
        }),
    );
    let _ = asked(&mut replies);

    press(&mut rt, NEXT_KEY);
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Derivation);
    press(&mut rt, derivation::OFF_KEY);

    // Clicking Step 3 directly in the left rail must commit the pending Derivation edit.
    press(&mut rt, &rail_step_key(OnboardingStep::WorkspaceRoots));
    let req_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) => matches!(
                *mutation,
                SettingMutation::DerivationErrand {
                    value: Some(DerivationErrand::Off),
                }
            )
            .then_some(request_id),
            _ => None,
        })
        .expect("rail jump from Derivation must persist the changed DerivationErrand");
    assert_eq!(rt.state.onboarding.step, OnboardingStep::Derivation);

    hand(
        &mut rt,
        RuntimeEvent::SettingMutated {
            request_id: req_id,
            snapshot: Box::new(SettingsSnapshot::default()),
        },
    );
    assert_eq!(rt.state.onboarding.step, OnboardingStep::WorkspaceRoots);
}

#[test]
fn skipping_requested_onboarding_on_already_onboarded_server_does_not_re_mark() {
    let (mut rt, mut replies) = attach_with_onboarding(true);
    let _ = asked(&mut replies);

    rt.update(|w, tx| w.open_onboarding_requested(tx));
    rt.frame(0.0);
    let _ = asked(&mut replies);
    assert!(rt.state.onboarding.is_open());

    press(&mut rt, SKIP_KEY);
    assert!(!rt.state.onboarding.is_open());
    let asks = asked(&mut replies);
    assert!(
        asks.iter()
            .all(|ask| !matches!(ask, Ask::Own(OwnRequest::MarkOnboarded { .. }))),
        "skipping a retake on an already-onboarded Server must not send MarkOnboarded: {asks:?}"
    );
}
