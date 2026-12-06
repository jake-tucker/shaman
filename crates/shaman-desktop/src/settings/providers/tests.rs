use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::provider_management::REMOVAL_KEEPS_SESSIONS;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_managed_client::ProviderRefusalKind;
use shaman_protocol::{
    AcpChannel, AcpPermissions, AcpProviderPin, CodexApprovalPolicy, ModelCatalog, ProviderId,
    RegistryInstall, RegistryUpdate, SettingMutation, SettingsSnapshot,
};

use super::removal;
use super::*;
use crate::fixtures;
use crate::run::Desktop;
use crate::run::own::{
    CatalogRead, OwnAnswer, OwnRequest, ProviderFailure, ProvidersAnswer, ProvidersRequest,
};
use crate::settings::{
    SETTINGS_CLOSE_KEY, SETTINGS_FOOT_KEY, SETTINGS_HEADER_KEY, SETTINGS_RAIL_KEY,
    SETTINGS_SHEET_KEY, SETTINGS_TITLE_KEY, SHEET_MAX_HEIGHT, SHEET_MAX_WIDTH, nav_key,
};
use crate::testing::{
    Opening, answered_with_onboarding, asked, element, find, hand, hand_own, land, press, rect,
    running, server, settings_as, text_of, within,
};
use crate::window::Window;
use shaman_client_model::commands::SemanticCommandId;

pub(super) const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

pub(super) fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

/// A headless window attached to a Server whose Settings are the fixtures' for its Providers.
pub(super) fn attached() -> (Runtime<Window>, Replies<Desktop>) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(fixtures::provider_settings));
    settled(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies)
}

/// The window's own Providers requests among what it asked.
pub(super) fn providers_requests(asks: &[Ask<Desktop>]) -> Vec<ProvidersRequest> {
    asks.iter()
        .filter_map(|ask| match ask {
            Ask::Own(OwnRequest::Providers(request)) => Some(request.clone()),
            _ => None,
        })
        .collect()
}

/// The catalog read an update pressed from a Provider's detail asks first, answered with `catalog`: answers what the
/// window asked once it heard it.
pub(super) fn answer_update_catalog(
    rt: &mut Runtime<Window>,
    replies: &mut Replies<Desktop>,
    catalog: shaman_protocol::RegistryCatalog,
) -> Vec<ProvidersRequest> {
    let request_id = match providers_requests(&asked(replies)).as_slice() {
        [
            ProvidersRequest::ReadRegistry {
                request_id,
                refresh: false,
            },
        ] => *request_id,
        other => panic!("updating reads the catalog as the server read it lately: {other:?}"),
    };
    hand_own(
        rt,
        OwnAnswer::Providers(ProvidersAnswer::RegistryRead {
            request_id,
            result: Ok(catalog),
        }),
    );
    providers_requests(&asked(replies))
}

/// The Setting changes among what the window asked.
fn mutations(asks: &[Ask<Desktop>]) -> Vec<(u64, SettingMutation)> {
    asks.iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting {
                request_id,
                mutation,
            }) => Some((*request_id, (**mutation).clone())),
            _ => None,
        })
        .collect()
}

/// The request number of the one read of the Providers among what the window asked.
pub(super) fn read_asked(replies: &mut Replies<Desktop>) -> u64 {
    let reads = providers_requests(&asked(replies))
        .into_iter()
        .filter_map(|request| match request {
            ProvidersRequest::Read { request_id } => Some(request_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reads.len(),
        1,
        "one read of the providers is asked: {reads:?}"
    );
    reads[0]
}

/// The settings view opened, its Providers group pressed, and the fixtures' inventory answering the read it asks.
pub(super) fn on_providers(rt: &mut Runtime<Window>, replies: &mut Replies<Desktop>) {
    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    press(rt, &nav_key(SettingGroup::Providers));
    let request_id = read_asked(replies);
    hand_own(
        rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id,
            result: Ok(fixtures::provider_inventory()),
        }),
    );
    settled(rt);
}

/// Presses what is keyed `key` in the detail, scrolled into view first.
pub(super) fn press_in_detail(rt: &mut Runtime<Window>, key: &'static str) {
    rt.update(move |_, tx| tx.scroll_into_view_in(DETAIL_KEY, key));
    settled(rt);
    press(rt, key);
}

pub(super) fn select(rt: &mut Runtime<Window>, provider: &str) {
    press(rt, &row_key(&ProviderId::new(provider)));
    settled(rt);
}

#[test]
fn the_rail_switches_between_general_and_providers_at_unified_920_by_680_without_foot_note() {
    let (mut rt, mut replies) = attached();
    rt.update(|window, tx| window.open_settings(tx));
    settled(&mut rt);

    assert_eq!(text_of(&rt, SETTINGS_TITLE_KEY), "Settings");
    assert!(find(&rt, SETTINGS_CLOSE_KEY).is_some());
    assert!(find(&rt, SETTINGS_HEADER_KEY).is_some());
    assert_eq!(element(&rt, SETTINGS_RAIL_KEY).role, "tablist");
    let general_sheet = rect(&rt, SETTINGS_SHEET_KEY);
    assert_eq!(
        (general_sheet.w, general_sheet.h),
        (SHEET_MAX_WIDTH, SHEET_MAX_HEIGHT)
    );
    assert!(
        find(&rt, SETTINGS_FOOT_KEY).is_none(),
        "non-Providers groups omit the bottom footer bar"
    );
    assert!(
        find(&rt, "settings-foot-note").is_none(),
        "the obsolete TUI foot note is retired"
    );
    assert!(
        find(&rt, CHECK_UPDATES_KEY).is_none(),
        "General offers no Provider checks"
    );
    assert!(providers_requests(&asked(&mut replies)).is_empty());

    press(&mut rt, &nav_key(SettingGroup::Providers));
    settled(&mut rt);
    assert_eq!(rt.state.settings.group, SettingGroup::Providers);
    read_asked(&mut replies);
    let providers_sheet = rect(&rt, SETTINGS_SHEET_KEY);
    assert_eq!(
        (providers_sheet.w, providers_sheet.h),
        (SHEET_MAX_WIDTH, SHEET_MAX_HEIGHT),
        "switching to Providers keeps the sheet dimensions unified"
    );
    assert!(
        find(&rt, "settings-foot-note").is_none() && find(&rt, FOOT_NOTICE_KEY).is_none(),
        "Providers footer leaves its left side blank at rest"
    );
    let foot = text_of(&rt, SETTINGS_FOOT_KEY);
    for words in [CHECK_FOR_UPDATES, RECHECK_AVAILABILITY] {
        assert!(foot.contains(words), "{words:?} in the footer: {foot:?}");
    }

    // ↑ or ← on the rail switches back to General (selection-follows-focus).
    rt.update(|_, tx| tx.focus(nav_key(SettingGroup::Providers), true));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Left,
        mods: BARE,
    });
    settled(&mut rt);
    assert_eq!(rt.state.settings.group, SettingGroup::General);
    assert_eq!(rect(&rt, SETTINGS_SHEET_KEY).w, SHEET_MAX_WIDTH);
}

#[test]
fn settings_are_usable_after_skipping_onboarding() {
    let mut rt = Opening::new().open().rt;
    let (replier, mut replies) = shaman_client_runtime::replies();
    land(&mut rt, crate::start::StartEvent::Running(replier));
    land(&mut rt, server(ManagedEvent::Connecting));
    land(&mut rt, answered_with_onboarding(uuid::Uuid::nil(), false));
    land(&mut rt, settings_as(fixtures::provider_settings));
    settled(&mut rt);
    assert!(rt.state.onboarding.is_open());
    press(&mut rt, crate::onboarding::SKIP_KEY);
    let _ = asked(&mut replies);

    on_providers(&mut rt, &mut replies);
    assert!(rt.state.settings.is_open());
    assert!(find(&rt, &row_key(&ProviderId::new("codex"))).is_some());
}

#[test]
fn the_list_groups_configured_providers_over_detected_ones_with_badges_and_pinned_actions() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);

    let rows = within(&rt, LIST_ROWS_KEY)
        .into_iter()
        .filter_map(|element| element.key)
        .filter(|key| {
            key.starts_with("settings-provider-row-")
                || key.starts_with("settings-providers-group-")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            group_key(ProviderGroup::Configured).to_owned(),
            row_key(&ProviderId::new("codex")),
            row_key(&ProviderId::new("copilot")),
            row_key(&ProviderId::new("claude")),
            row_key(&ProviderId::new("goose")),
            row_key(&ProviderId::new("opencode")),
            row_key(&ProviderId::new("qwen-code")),
            group_key(ProviderGroup::Detected).to_owned(),
            row_key(&ProviderId::new("gemini")),
        ]
    );
    assert_eq!(
        text_of(&rt, group_key(ProviderGroup::Configured)),
        "Configured providers"
    );
    assert_eq!(
        text_of(&rt, group_key(ProviderGroup::Detected)),
        "Detected on this machine"
    );
    for (provider, badge) in [
        ("opencode", "Update"),
        ("goose", "Manual"),
        ("qwen-code", "Off"),
    ] {
        assert_eq!(text_of(&rt, &badge_key(&ProviderId::new(provider))), badge);
    }
    assert!(find(&rt, &badge_key(&ProviderId::new("codex"))).is_none());
    assert!(find(&rt, &dot_key(&ProviderId::new("copilot"))).is_some());

    let pane = rect(&rt, LIST_PANE_KEY);
    assert_eq!(pane.w, LIST_PANE_WIDTH);
    let browse = rect(&rt, BROWSE_KEY);
    let add = rect(&rt, ADD_MANUAL_KEY);
    assert_eq!(text_of(&rt, BROWSE_KEY), BROWSE_REGISTRY);
    assert_eq!(text_of(&rt, ADD_MANUAL_KEY), ADD_MANUAL);
    assert!(add.bottom() <= pane.bottom() + 0.5 && add.bottom() > pane.bottom() - 24.0);
    assert!(
        browse.y < add.y,
        "pinned at the pane's foot, one over the other"
    );

    // Every grown scroll viewport has a height of its own, so none collapses to nothing.
    for key in [LIST_KEY, DETAIL_KEY] {
        let viewport = rect(&rt, key);
        assert!(viewport.h > 100.0, "{key} is {viewport:?}");
    }
}

#[test]
fn the_detail_shows_source_shadowing_launch_by_env_names_and_lifecycle_actions() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");

    assert_eq!(text_of(&rt, TITLE_KEY), "Goose");
    assert_eq!(text_of(&rt, SOURCE_KEY), "Manual");
    let shadowed = text_of(&rt, SHADOWED_KEY);
    assert!(
        shadowed.contains("Overrides detected binary."),
        "{shadowed:?}"
    );
    assert!(
        shadowed.contains("the binary detected on this machine"),
        "{shadowed:?}"
    );
    let launch = text_of(&rt, LAUNCH_KEY);
    assert!(
        launch.contains("GOOSE_PROVIDER, OPENAI_API_KEY"),
        "{launch:?}"
    );
    let everything = rt
        .elements()
        .into_iter()
        .filter_map(|element| element.text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !everything.contains("sk-not-shown") && !everything.contains("openai\n"),
        "an env value is never shown"
    );
    assert_eq!(text_of(&rt, EDIT_KEY), "Edit configuration…");
    assert_eq!(text_of(&rt, REMOVE_KEY), "Remove…");
    for word in ["agent", "Agent"] {
        assert!(
            !text_of(&rt, DETAIL_KEY).contains(word),
            "never calls a provider an {word}"
        );
    }

    select(&mut rt, "opencode");
    assert_eq!(text_of(&rt, SOURCE_KEY), "Registry v1.4.2 · npx");
    assert!(text_of(&rt, UPDATE_KEY).contains("Update available: v1.5.0"));
    assert!(text_of(&rt, INSTALL_KEY).contains("v1.4.2"));
    assert_eq!(text_of(&rt, REMOVE_KEY), "Uninstall…");
    assert!(find(&rt, EDIT_KEY).is_none());

    select(&mut rt, "codex");
    assert_eq!(text_of(&rt, SOURCE_KEY), "Native");
    assert!(
        find(&rt, REMOVE_KEY).is_none(),
        "nothing removes a Native Provider"
    );
    assert!(find(&rt, LAUNCH_KEY).is_none());
}

#[test]
fn availability_reads_in_plain_text_and_rechecks_on_asking() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "copilot");

    let availability = text_of(&rt, AVAILABILITY_KEY);
    assert!(availability.contains("Not signed in"), "{availability:?}");
    assert!(
        availability.contains("Run copilot login in a terminal, then re-check."),
        "{availability:?}"
    );
    assert!(
        !availability.contains('`'),
        "no raw Markdown backticks: {availability:?}"
    );

    press(&mut rt, RECHECK_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::RecheckAvailability { request_id }] => *request_id,
        other => panic!("one re-check is asked: {other:?}"),
    };
    rt.frame(0.0);
    assert!(text_of(&rt, AVAILABILITY_KEY).contains("Checking availability…"));
    assert_eq!(text_of(&rt, RECHECK_ALL_KEY), RECHECKING_AVAILABILITY);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::AvailabilityRechecked {
            request_id,
            result: Ok(()),
        }),
    );
    let request_id = read_asked(&mut replies);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id,
            result: Ok(fixtures::provider_inventory()),
        }),
    );
    assert_eq!(text_of(&rt, RECHECK_ALL_KEY), RECHECK_AVAILABILITY);

    // Checking for updates reads what the ACP Registry offers now, then the Providers again; a failure says so.
    press(&mut rt, CHECK_UPDATES_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::CheckForUpdates { request_id }] => *request_id,
        other => panic!("one check for updates is asked: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::UpdatesChecked {
            request_id,
            result: Err(ProviderFailure {
                kind: Some(ProviderRefusalKind::AcpRegistry),
                message: "The ACP registry could not be reached.".to_owned(),
            }),
        }),
    );
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        "Couldn't check for updates. The ACP registry could not be reached."
    );
}

#[test]
fn enablement_and_approval_posture_change_through_settings_and_spring_back_on_failure() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");

    press(&mut rt, ENABLE_KEY);
    let goose = ProviderId::new("goose");
    let changes = mutations(&asked(&mut replies));
    assert_eq!(
        changes
            .iter()
            .map(|(_, change)| change.clone())
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderAcp {
            provider: goose.clone(),
            pin: AcpProviderPin::Enabled(Some(false)),
        }]
    );
    rt.frame(0.0);
    assert_eq!(
        text_of(&rt, &badge_key(&goose)),
        "Off",
        "shown off at once, before the Server answers"
    );
    hand(
        &mut rt,
        RuntimeEvent::SettingMutationFailed {
            request_id: changes[0].0,
            error: "refused".to_owned(),
        },
    );
    assert_eq!(
        text_of(&rt, ERROR_KEY),
        crate::settings::SAVE_FAILED_MESSAGE
    );
    assert_eq!(text_of(&rt, &badge_key(&goose)), "Manual", "springs back");

    // The fixtures allow Goose everything, so its posture shows "Reset", which takes the pin out.
    let permissions = AcpProviderSetting::Permissions.name();
    press(&mut rt, &setting_choice_key(permissions, 1));
    press(&mut rt, &setting_reset_key(permissions));
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, change)| change)
            .collect::<Vec<_>>(),
        [
            SettingMutation::ProviderAcp {
                provider: goose.clone(),
                pin: AcpProviderPin::Permissions(Some(AcpPermissions::DontAsk)),
            },
            SettingMutation::ProviderAcp {
                provider: goose,
                pin: AcpProviderPin::Permissions(None),
            },
        ]
    );
    assert_eq!(
        text_of(&rt, &setting_spelling_key(permissions, 2)),
        "allowAll"
    );

    // A Native Provider's posture is its schema's Settings, and its other Settings are listed beneath.
    select(&mut rt, "codex");
    press(
        &mut rt,
        &setting_choice_key("provider.codex.approvalPolicy", 0),
    );
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, change)| change)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Untrusted),
        }]
    );
    assert!(text_of(&rt, DETAIL_KEY).contains("Reasoning summary"));
    press(
        &mut rt,
        &setting_reset_key("provider.codex.reasoningSummary"),
    );
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, change)| change)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCodexReasoningSummary { value: None }]
    );
}

#[test]
fn approval_posture_choices_stack_onto_two_lines_below_the_two_column_floor() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "copilot");
    let key = setting_choice_key("provider.copilot.permissions", 0);
    let wide = rect(&rt, &key);
    assert!(
        rect(&rt, LIST_PANE_KEY).right() <= rect(&rt, DETAIL_KEY).x + 0.5,
        "side by side"
    );

    rt.set_viewport((600.0, 760.0), 2.0);
    settled(&mut rt);
    rt.update(|window, _| window.layout_width = 600.0);
    settled(&mut rt);
    let sheet = rect(&rt, SETTINGS_SHEET_KEY);
    assert!(sheet.w < TWO_COLUMN_FLOOR, "{sheet:?}");
    let narrow = rect(&rt, &key);
    assert!(
        narrow.h > wide.h + 8.0,
        "the meaning wraps beneath the words: {narrow:?} against {wide:?}"
    );
    assert!(
        rect(&rt, DETAIL_KEY).y >= rect(&rt, LIST_PANE_KEY).bottom() - 0.5,
        "the list stacks over the detail"
    );
    for key in [LIST_KEY, DETAIL_KEY] {
        assert!(rect(&rt, key).h > 40.0, "{key} keeps a height of its own");
    }
}

#[test]
fn removal_confirms_in_a_dialog_that_says_what_stays_and_surfaces_a_conflict_inline() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");

    press_in_detail(&mut rt, REMOVE_KEY);
    settled(&mut rt);
    assert_eq!(rect(&rt, removal::DIALOG_KEY).w, removal::DIALOG_WIDTH);
    assert_eq!(text_of(&rt, removal::TITLE_KEY), "Remove provider");
    assert_eq!(text_of(&rt, removal::PROMPT_KEY), "Remove “Goose”?");
    let notes = text_of(&rt, removal::NOTES_KEY);
    assert!(notes.contains(REMOVAL_KEEPS_SESSIONS), "{notes:?}");
    assert!(
        notes.contains(
            "Once it's removed, Shaman runs it from the binary detected on this machine."
        ),
        "{notes:?}"
    );

    press(&mut rt, removal::CONFIRM_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [
            ProvidersRequest::RemoveManual {
                request_id,
                provider,
            },
        ] if provider.as_str() == "goose" => *request_id,
        other => panic!("goose's definition is removed: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Removed {
            request_id,
            provider: ProviderId::new("goose"),
            result: Err(ProviderFailure {
                kind: Some(ProviderRefusalKind::Conflict),
                message: "A session of goose is working; remove it once that has finished."
                    .to_owned(),
            }),
        }),
    );
    assert_eq!(
        text_of(&rt, removal::ERROR_KEY),
        "Couldn't remove it now. A session of goose is working; remove it once that has finished."
    );
    assert!(
        rt.state.settings.providers.removal.is_some(),
        "it stays open to ask again"
    );

    press(&mut rt, removal::CONFIRM_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::RemoveManual { request_id, .. }] => *request_id,
        other => panic!("asked again: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Removed {
            request_id,
            provider: ProviderId::new("goose"),
            result: Ok(()),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, removal::DIALOG_KEY).is_none());
    read_asked(&mut replies);
    assert!(rt.state.settings.is_open(), "the sheet stays open beneath");
}

#[test]
fn esc_shuts_the_removal_dialog_then_steps_back_from_a_subview_then_shuts_the_sheet() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");
    let esc = |rt: &mut Runtime<Window>| {
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: BARE,
        });
        settled(rt);
    };

    press_in_detail(&mut rt, REMOVE_KEY);
    settled(&mut rt);
    assert_eq!(text_of(&rt, removal::TITLE_KEY), "Uninstall provider");
    esc(&mut rt);
    assert!(rt.state.settings.providers.removal.is_none());
    assert!(rt.state.settings.is_open());

    press(&mut rt, BROWSE_KEY);
    settled(&mut rt);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Registry
    );
    assert_eq!(text_of(&rt, SETTINGS_TITLE_KEY), "ACP registry");
    assert!(find(&rt, crate::settings::SETTINGS_BACK_KEY).is_some());
    esc(&mut rt);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Detail
    );
    assert!(rt.state.settings.is_open());
    esc(&mut rt);
    assert!(!rt.state.settings.is_open());
}

#[test]
fn an_update_reports_what_drains_on_the_provider_as_it_was() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");

    press(&mut rt, UPDATE_BUTTON_KEY);
    let request_id =
        match answer_update_catalog(&mut rt, &mut replies, fixtures::registry_catalog(false))
            .as_slice()
        {
            [
                ProvidersRequest::Update {
                    request_id,
                    provider,
                    channel: None,
                },
            ] if provider.as_str() == "opencode" => *request_id,
            other => panic!("opencode is updated: {other:?}"),
        };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Updated {
            request_id,
            provider: ProviderId::new("opencode"),
            result: Ok(RegistryUpdate {
                install: RegistryInstall {
                    id: ProviderId::new("opencode"),
                    name: "OpenCode".to_owned(),
                    version: "1.5.0".to_owned(),
                    channel: AcpChannel::Npx,
                    checksum_verified: None,
                    update_available: None,
                },
                changed: true,
                draining_sessions: 2,
            }),
        }),
    );
    assert_eq!(
        text_of(&rt, NOTICE_KEY),
        "Updated to v1.5.0. 2 working sessions finish their turn on the provider as it was."
    );
    read_asked(&mut replies);
}

#[test]
fn the_providers_are_read_again_as_the_server_pushes_settings_or_its_catalog_while_shown() {
    let (mut rt, mut replies) = attached();
    land(
        &mut rt,
        server(ManagedEvent::ModelCatalog(ModelCatalog {
            providers: Vec::new(),
        })),
    );
    assert!(
        providers_requests(&asked(&mut replies)).is_empty(),
        "nothing is read while the tab is not shown"
    );

    on_providers(&mut rt, &mut replies);
    land(
        &mut rt,
        server(ManagedEvent::ModelCatalog(ModelCatalog {
            providers: Vec::new(),
        })),
    );
    let request_id = read_asked(&mut replies);
    land(
        &mut rt,
        server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
    );
    land(
        &mut rt,
        server(ManagedEvent::ModelCatalog(ModelCatalog {
            providers: Vec::new(),
        })),
    );
    assert!(
        providers_requests(&asked(&mut replies)).is_empty(),
        "a read in flight is not asked twice"
    );
    let mut inventory = fixtures::provider_inventory();
    inventory
        .providers
        .retain(|entry| entry.id.as_str() != "goose");
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id,
            result: Ok(inventory),
        }),
    );
    assert!(find(&rt, &row_key(&ProviderId::new("goose"))).is_none());
    // What was pushed while it ran is read once, as it answers.
    let owed = read_asked(&mut replies);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: owed,
            result: Err(ProviderFailure {
                kind: None,
                message: crate::run::own::NOT_ANSWERING.to_owned(),
            }),
        }),
    );
    assert!(
        providers_requests(&asked(&mut replies)).is_empty(),
        "nothing more was owed"
    );
    assert_eq!(
        text_of(&rt, REFRESH_FAILED_KEY),
        "Couldn't refresh providers. Shaman's server isn't answering."
    );
    assert!(
        find(&rt, &row_key(&ProviderId::new("codex"))).is_some(),
        "the list last read stays"
    );
}

#[test]
fn approval_posture_choices_are_one_tab_stop_the_arrows_and_space_choose_among() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "copilot");
    let setting = "provider.copilot.permissions";
    // The fixtures leave Copilot at its default, `auto`, which holds the group's one Tab stop.
    rt.update(move |_, tx| tx.focus(setting_choice_key(setting, 1), true));
    settled(&mut rt);
    let key = |rt: &mut Runtime<Window>, key| {
        rt.key(KeyEvent { key, mods: BARE });
        settled(rt);
    };
    key(&mut rt, Key::Down);
    let focused = rt
        .elements()
        .into_iter()
        .find(|element| element.focused && !element.exiting)
        .and_then(|element| element.key);
    assert_eq!(focused, Some(setting_choice_key(setting, 2)));
    // As a radio group does, the arrows choose as they move.
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, change)| change)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCopilotPermissions {
            value: Some(shaman_protocol::CopilotPermissions::AllowAll),
        }]
    );
    // Space chooses the choice in focus.
    rt.update(move |_, tx| tx.focus(setting_choice_key(setting, 0), true));
    settled(&mut rt);
    let _ = asked(&mut replies);
    key(&mut rt, Key::Text(" ".to_owned()));
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, change)| change)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCopilotPermissions {
            value: Some(shaman_protocol::CopilotPermissions::Ask),
        }]
    );
}

#[test]
fn an_enablement_and_a_posture_change_in_flight_each_keep_their_own_answer() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");
    press(&mut rt, ENABLE_KEY);
    press(
        &mut rt,
        &setting_choice_key(AcpProviderSetting::Permissions.name(), 0),
    );
    let changes = mutations(&asked(&mut replies));
    assert_eq!(changes.len(), 2);
    hand(
        &mut rt,
        RuntimeEvent::SettingMutationFailed {
            request_id: changes[0].0,
            error: "refused".to_owned(),
        },
    );
    assert_eq!(
        text_of(&rt, ERROR_KEY),
        crate::settings::SAVE_FAILED_MESSAGE,
        "the Enablement's failure is said though a posture change followed it"
    );
    assert_eq!(
        text_of(&rt, &badge_key(&ProviderId::new("goose"))),
        "Manual"
    );
}

#[test]
fn the_providers_commands_run_what_their_controls_do() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "codex");
    let run = |rt: &mut Runtime<Window>, command| {
        rt.update(move |window, tx| {
            assert!(window.run_settings_command(command, tx), "{command:?}");
        });
        rt.frame(0.0);
    };
    run(&mut rt, SemanticCommandId::SettingsProvidersRecheck);
    run(&mut rt, SemanticCommandId::SettingsProvidersCheckUpdates);
    run(&mut rt, SemanticCommandId::SettingsProviderToggle);
    let asks = asked(&mut replies);
    assert!(matches!(
        providers_requests(&asks).as_slice(),
        [
            ProvidersRequest::RecheckAvailability { .. },
            ProvidersRequest::CheckForUpdates { .. }
        ]
    ));
    assert_eq!(
        mutations(&asks)
            .into_iter()
            .map(|(_, change)| change)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCodexEnabled { value: Some(false) }]
    );
    rt.update(|window, tx| {
        assert!(
            !window.run_settings_command(SemanticCommandId::SettingsProviderLeave, tx),
            "no subview to leave"
        );
    });
}

#[test]
fn edit_configuration_opens_the_manual_form_on_the_provider_it_edits() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");
    press_in_detail(&mut rt, EDIT_KEY);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::ManualForm {
            editing: Some(ProviderId::new("goose"))
        }
    );
    assert_eq!(text_of(&rt, SETTINGS_TITLE_KEY), "Edit manual ACP provider");
}

#[test]
fn a_check_for_updates_says_when_the_registry_was_offline_and_an_update_when_nothing_changed() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");
    press(&mut rt, CHECK_UPDATES_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::CheckForUpdates { request_id }] => *request_id,
        other => panic!("one check for updates is asked: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::UpdatesChecked {
            request_id,
            result: Ok(CatalogRead::Stale),
        }),
    );
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        provider_management::updates_checked_words(true).unwrap()
    );
    let read = read_asked(&mut replies);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: read,
            result: Ok(fixtures::provider_inventory()),
        }),
    );

    press(&mut rt, UPDATE_BUTTON_KEY);
    let request_id =
        match answer_update_catalog(&mut rt, &mut replies, fixtures::registry_catalog(false))
            .as_slice()
        {
            [ProvidersRequest::Update { request_id, .. }] => *request_id,
            other => panic!("opencode is updated: {other:?}"),
        };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Updated {
            request_id,
            provider: ProviderId::new("opencode"),
            result: Ok(RegistryUpdate {
                install: RegistryInstall {
                    id: ProviderId::new("opencode"),
                    name: "OpenCode".to_owned(),
                    version: "1.4.2".to_owned(),
                    channel: AcpChannel::Npx,
                    checksum_verified: None,
                    update_available: None,
                },
                changed: false,
                draining_sessions: 0,
            }),
        }),
    );
    assert_eq!(text_of(&rt, NOTICE_KEY), "Already up to date at v1.4.2.");
}

/// The ACP Registry's catalog, `opencode`'s update quarantined.
fn opencode_quarantined() -> shaman_protocol::RegistryCatalog {
    let mut catalog = fixtures::registry_catalog(false);
    for entry in &mut catalog.entries {
        if entry.id.as_str() == "opencode" {
            entry.quarantine_reason = Some("Ships an unsigned updater.".to_owned());
        }
    }
    catalog
}

#[test]
fn an_update_the_registry_quarantined_asks_in_the_update_buttons_place_first() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");

    press(&mut rt, UPDATE_BUTTON_KEY);
    assert_eq!(
        answer_update_catalog(&mut rt, &mut replies, opencode_quarantined()),
        [],
        "nothing is updated before the reader says so"
    );
    settled(&mut rt);
    assert!(find(&rt, UPDATE_BUTTON_KEY).is_none());
    let question = text_of(&rt, UPDATE_KEY);
    assert!(
        question.contains("Update it anyway?")
            && question.contains("The ACP registry quarantined v1.5.0: Ships an unsigned updater."),
        "{question:?}"
    );
    let confirm = element(&rt, UPDATE_CONFIRM_KEY);
    assert_eq!(confirm.label.as_deref(), Some("Update anyway"));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(UPDATE_CANCEL_KEY),
        "focus is on Cancel, so a press meant for the button it replaced updates nothing"
    );

    press(&mut rt, UPDATE_CANCEL_KEY);
    settled(&mut rt);
    assert!(
        find(&rt, UPDATE_CONFIRM_KEY).is_none(),
        "cancel takes it back"
    );
    assert!(find(&rt, UPDATE_BUTTON_KEY).is_some());

    press(&mut rt, UPDATE_BUTTON_KEY);
    answer_update_catalog(&mut rt, &mut replies, opencode_quarantined());
    settled(&mut rt);
    press(&mut rt, UPDATE_CONFIRM_KEY);
    match providers_requests(&asked(&mut replies)).as_slice() {
        [
            ProvidersRequest::Update {
                provider,
                channel: None,
                ..
            },
        ] if provider.as_str() == "opencode" => {}
        other => panic!("the reader's word updates it: {other:?}"),
    }
    settled(&mut rt);
    assert!(find(&rt, UPDATE_CONFIRM_KEY).is_none());
}

#[test]
fn an_update_whose_catalog_cannot_be_read_says_so_on_the_provider() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");

    rt.update(|window, tx| {
        assert!(window.run_settings_command(SemanticCommandId::SettingsProviderUpdate, tx));
    });
    rt.frame(0.0);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::ReadRegistry { request_id, .. }] => *request_id,
        other => panic!("the shared command reads the catalog first: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::RegistryRead {
            request_id,
            result: Err(ProviderFailure {
                kind: None,
                message: "The ACP registry could not be reached.".to_owned(),
            }),
        }),
    );
    assert!(providers_requests(&asked(&mut replies)).is_empty());
    assert_eq!(
        text_of(&rt, NOTICE_KEY),
        "Couldn't update it. The ACP registry could not be reached."
    );
}

/// The key of the element focus stands on.
fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.focused && !element.exiting)
        .and_then(|element| element.key)
}

#[test]
fn an_update_judged_by_a_registry_read_offline_says_so_and_asks_first() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");

    press(&mut rt, UPDATE_BUTTON_KEY);
    assert_eq!(
        answer_update_catalog(&mut rt, &mut replies, fixtures::registry_catalog(true)),
        [],
        "what was read before is not taken as fresh"
    );
    settled(&mut rt);
    let question = text_of(&rt, UPDATE_KEY);
    assert!(
        question.contains(
            "Offline: whether v1.5.0 is quarantined is judged by what the ACP registry said when \
             last read."
        ) && question.contains("Update to it only if you trust this release."),
        "{question:?}"
    );
    assert_eq!(focused(&rt).as_deref(), Some(UPDATE_CANCEL_KEY));
    press(&mut rt, UPDATE_CONFIRM_KEY);
    assert!(matches!(
        providers_requests(&asked(&mut replies)).as_slice(),
        [ProvidersRequest::Update { channel: None, .. }]
    ));
}

#[test]
fn a_question_goes_once_the_update_it_asks_about_is_withdrawn() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "opencode");
    press(&mut rt, UPDATE_BUTTON_KEY);
    answer_update_catalog(&mut rt, &mut replies, opencode_quarantined());
    settled(&mut rt);
    assert!(find(&rt, UPDATE_CONFIRM_KEY).is_some());

    let mut inventory = fixtures::provider_inventory();
    for entry in &mut inventory.providers {
        if let Some(install) = entry.registry.as_mut() {
            install.update_available = None;
        }
    }
    rt.update(|window, _| window.read_providers());
    let read = read_asked(&mut replies);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: read,
            result: Ok(inventory),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, UPDATE_KEY).is_none(), "nothing is offered now");
    assert!(
        rt.state
            .settings
            .providers
            .updates
            .question(
                &fixtures::provider_inventory()
                    .entry(&ProviderId::new("opencode"))
                    .unwrap()
                    .clone()
            )
            .is_none(),
        "and the question is forgotten, not merely hidden"
    );
}
