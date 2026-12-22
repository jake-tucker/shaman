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
use crate::settings::split::{LIST_PANE_WIDTH, TWO_COLUMN_FLOOR};
use crate::settings::{
    SETTINGS_CLOSE_KEY, SETTINGS_FOOT_KEY, SETTINGS_HEADER_KEY, SETTINGS_RAIL_KEY,
    SETTINGS_SHEET_KEY, SETTINGS_TITLE_KEY, SHEET_MAX_HEIGHT, SHEET_MAX_WIDTH, nav_count_key,
    nav_dot_key, nav_key, row_copy_key, row_custom_badge_key, row_diagnostic_key,
    row_disclosure_key, row_dot_key, row_info_key, row_key as setting_row_key, row_reset_key,
    row_segment_key,
};
use crate::testing::{
    Opening, a11y_node, a11y_states, absolute_root, answered_with_onboarding, asked, element, find,
    hand, hand_own, land, pose, press, rect, running, server, settings_as, settings_snapshot_as,
    text_of, within,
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

/// A headless window attached to a Server whose Settings are the fixtures' for its Providers (including pinned
/// Config Document entries).
pub(super) fn attached() -> (Runtime<Window>, Replies<Desktop>) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_snapshot_as(fixtures::provider_settings_snapshot),
    );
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
pub(super) fn press_in_detail(rt: &mut Runtime<Window>, key: &str) {
    let owned = key.to_owned();
    rt.update(move |_, tx| tx.scroll_into_view_in(DETAIL_KEY, owned));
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
    press(&mut rt, &row_reset_key("provider.codex.reasoningSummary"));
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
    assert_eq!(
        rect(&rt, removal::DIALOG_KEY).w,
        crate::settings::confirmation::DIALOG_WIDTH
    );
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
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        provider_management::updates_check_summary(Some(&fixtures::provider_inventory()), true)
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

#[test]
fn enablement_and_posture_show_pinned_to_default_resets_subdued_key_diagnostics_and_metadata() {
    use shaman_protocol::{
        SettingScope, SettingsDiagnostic, SettingsDiagnosticSeverity, settings::keys,
    };

    let open = Opening::new().open();
    let mut rt = open.rt;
    let recorded = open.recorded;
    let mut replies = running(&mut rt);
    let config_file = absolute_root().join("shaman.jsonc");
    let config_file_for_snap = config_file.clone();
    land(
        &mut rt,
        settings_snapshot_as(move |snapshot| {
            // Pin Codex enablement (`false` = built-in default), Copilot permissions (`auto` = built-in default),
            // and OpenCode enablement (`true` = registry default) + permissions (`ask` = ACP default) to prove
            // `is_pinned` drives dots and Reset even when values equal their defaults.
            snapshot.settings.provider.codex.enabled = false;
            snapshot.settings.provider.copilot.enabled = true;
            snapshot.settings.provider.claude.enabled = true;
            snapshot.pinned.insert(
                keys::PROVIDER_CODEX_ENABLED.to_owned(),
                config_file_for_snap.clone(),
            );
            snapshot.pinned.insert(
                keys::PROVIDER_COPILOT_PERMISSIONS.to_owned(),
                config_file_for_snap.clone(),
            );
            snapshot.pinned.insert(
                "provider.opencode.enabled".to_owned(),
                config_file_for_snap.clone(),
            );
            snapshot.pinned.insert(
                "provider.opencode.permissions".to_owned(),
                config_file_for_snap.clone(),
            );
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Warning,
                file: config_file_for_snap.clone(),
                key: Some(keys::PROVIDER_CODEX_ENABLED.to_owned()),
                message: "ignored invalid codex enabled value".to_owned(),
            });
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::AtNextStart,
                file: config_file_for_snap.clone(),
                key: Some(keys::PROVIDER_COPILOT_PERMISSIONS.to_owned()),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::AtNextStart,
                file: config_file_for_snap,
                key: Some("provider.opencode.permissions".to_owned()),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
        }),
    );
    settled(&mut rt);
    let _ = asked(&mut replies);

    on_providers(&mut rt, &mut replies);

    // Rail item for Providers shows both the diagnostic dot and the 4 pinned keys count.
    assert!(find(&rt, &nav_dot_key(SettingGroup::Providers)).is_some());
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::Providers)), "4");

    // Left Providers list shows diagnostic indicator dots on affected Providers (Codex Warning, Copilot & OpenCode
    // AtNextStart) and none on unaffected Providers (Claude).
    let codex_id = ProviderId::new("codex");
    let copilot_id = ProviderId::new("copilot");
    let opencode_id = ProviderId::new("opencode");
    let claude_id = ProviderId::new("claude");
    assert!(find(&rt, &diag_dot_key(&codex_id)).is_some());
    assert!(find(&rt, &diag_dot_key(&copilot_id)).is_some());
    assert!(find(&rt, &diag_dot_key(&opencode_id)).is_some());
    assert!(find(&rt, &diag_dot_key(&claude_id)).is_none());
    assert_ne!(
        element(&rt, &diag_dot_key(&codex_id)).fill,
        element(&rt, &diag_dot_key(&opencode_id)).fill,
        "Warning and AtNextStart diagnostic dots use distinct theme tones"
    );

    // Codex (selected by default): subdued enablement key beneath heading, pinned-to-default dot & Reset, Warning
    // inline strip, and `i` metadata disclosure with Copy.
    assert_eq!(
        text_of(&rt, &enable_key_el(&codex_id)),
        keys::PROVIDER_CODEX_ENABLED
    );
    assert!(find(&rt, &row_dot_key(keys::PROVIDER_CODEX_ENABLED)).is_some());
    let reset_el = element(&rt, &enable_reset_key(&codex_id));
    assert_eq!(reset_el.role, "button");
    assert_eq!(reset_el.label.as_deref(), Some("Reset"));
    let info_el = element(&rt, &row_info_key(keys::PROVIDER_CODEX_ENABLED));
    assert_eq!(info_el.role, "button");
    assert_eq!(info_el.label.as_deref(), Some("Details for Codex"));
    assert!(
        text_of(&rt, &row_diagnostic_key(keys::PROVIDER_CODEX_ENABLED, 0))
            .contains("ignored invalid codex enabled value")
    );
    let tree = rt.accessibility_json();
    let switch_node = a11y_node(&tree, ENABLE_KEY).expect("enablement switch in a11y tree");
    let switch_desc = switch_node["description"].as_str().unwrap_or_default();
    assert!(
        switch_desc.contains("pinned")
            && switch_desc.contains("ignored invalid codex enabled value"),
        "enablement switch speaks pinned state and active diagnostic on focus: {switch_desc:?}"
    );

    // Bare `i` on the focused enablement switch toggles the metadata disclosure.
    rt.update(|_, tx| tx.focus(ENABLE_KEY, true));
    settled(&mut rt);
    rt.key(KeyEvent {
        key: Key::Text("i".to_owned()),
        mods: BARE,
    });
    settled(&mut rt);
    let codex_disc = text_of(&rt, &row_disclosure_key(keys::PROVIDER_CODEX_ENABLED));
    assert!(
        codex_disc.contains(keys::PROVIDER_CODEX_ENABLED),
        "{codex_disc}"
    );
    assert!(codex_disc.contains("Pinned in "), "{codex_disc}");
    assert!(codex_disc.contains("Default: Off"), "{codex_disc}");
    assert!(
        codex_disc.contains(&format!(
            "Applies: {}",
            SettingScope::Server.applies_words()
        )),
        "{codex_disc}"
    );
    assert!(codex_disc.contains("Sidekicks: "), "{codex_disc}");
    let copy_el = element(&rt, &row_copy_key(keys::PROVIDER_CODEX_ENABLED));
    assert_eq!(copy_el.role, "button");
    assert_eq!(
        copy_el.label.as_deref(),
        Some("Copy provider.codex.enabled")
    );
    press(&mut rt, &row_copy_key(keys::PROVIDER_CODEX_ENABLED));
    assert_eq!(
        recorded.copied.borrow().clone(),
        vec![keys::PROVIDER_CODEX_ENABLED.to_owned()]
    );

    // Clicking Codex enablement Reset sends ProviderCodexEnabled { value: None }, optimistically decrements rail
    // count, and immediately updates the expanded disclosure's pin status to "Built-in default".
    press(&mut rt, &enable_reset_key(&codex_id));
    settled(&mut rt);
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCodexEnabled { value: None }]
    );
    assert!(find(&rt, &enable_reset_key(&codex_id)).is_none());
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::Providers)), "3");
    assert!(
        text_of(&rt, &row_disclosure_key(keys::PROVIDER_CODEX_ENABLED))
            .contains("Built-in default"),
        "optimistic reset must not leave stale 'Pinned in …' in expanded disclosure"
    );

    // Copilot: Approval Posture pinned to built-in default (`auto`) still shows dot, Reset, AtNextStart inline strip,
    // accessible radio description, and `i` + `⌘D`/`Ctrl+D` shortcuts.
    select(&mut rt, "copilot");
    assert!(find(&rt, &row_dot_key(keys::PROVIDER_COPILOT_PERMISSIONS)).is_some());
    let copilot_reset = element(&rt, &setting_reset_key(keys::PROVIDER_COPILOT_PERMISSIONS));
    assert_eq!(copilot_reset.role, "button");
    assert_eq!(copilot_reset.label.as_deref(), Some("Reset"));
    assert!(
        text_of(
            &rt,
            &row_diagnostic_key(keys::PROVIDER_COPILOT_PERMISSIONS, 0)
        )
        .contains("takes effect at the next start")
    );
    let tree = rt.accessibility_json();
    let radio_node = a11y_node(
        &tree,
        &setting_choice_key(keys::PROVIDER_COPILOT_PERMISSIONS, 1),
    )
    .expect("posture radio in a11y tree");
    let radio_desc = radio_node["description"].as_str().unwrap_or_default();
    assert!(
        radio_desc.contains("pinned") && radio_desc.contains("takes effect at the next start"),
        "posture radio speaks pinned state and active diagnostic on focus: {radio_desc:?}"
    );
    rt.update(|_, tx| {
        tx.focus(
            setting_choice_key(keys::PROVIDER_COPILOT_PERMISSIONS, 1),
            true,
        )
    });
    settled(&mut rt);
    rt.key(KeyEvent {
        key: Key::Text("i".to_owned()),
        mods: BARE,
    });
    settled(&mut rt);
    assert!(
        text_of(&rt, &row_disclosure_key(keys::PROVIDER_COPILOT_PERMISSIONS))
            .contains(keys::PROVIDER_COPILOT_PERMISSIONS)
    );
    let primary_d = Mods {
        cmd: rt.state.platform == crate::platform::Platform::Mac,
        ctrl: rt.state.platform != crate::platform::Platform::Mac,
        ..BARE
    };
    rt.key(KeyEvent {
        key: Key::Text("d".to_owned()),
        mods: primary_d,
    });
    settled(&mut rt);
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCopilotPermissions { value: None }]
    );
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::Providers)), "2");

    // OpenCode (ACP): subdued enablement key, pinned-to-default enablement Reset, pinned-to-default posture Reset,
    // inline posture diagnostic, and `i` metadata disclosure on both enablement and permissions.
    select(&mut rt, "opencode");
    assert_eq!(
        text_of(&rt, &enable_key_el(&opencode_id)),
        "provider.opencode.enabled"
    );
    assert!(find(&rt, &row_dot_key("provider.opencode.enabled")).is_some());
    assert!(find(&rt, &enable_reset_key(&opencode_id)).is_some());
    assert!(find(&rt, &row_dot_key("provider.opencode.permissions")).is_some());
    assert!(
        find(
            &rt,
            &setting_reset_key(AcpProviderSetting::Permissions.name())
        )
        .is_some()
    );
    assert!(
        text_of(&rt, &row_diagnostic_key("provider.opencode.permissions", 0))
            .contains("takes effect at the next start")
    );

    press(&mut rt, &row_info_key("provider.opencode.enabled"));
    settled(&mut rt);
    let acp_enable_disc = text_of(&rt, &row_disclosure_key("provider.opencode.enabled"));
    assert!(
        acp_enable_disc.contains("provider.opencode.enabled"),
        "{acp_enable_disc}"
    );
    assert!(acp_enable_disc.contains("Default: On"), "{acp_enable_disc}");

    press_in_detail(&mut rt, "settings-info-provider.opencode.permissions");
    settled(&mut rt);
    let acp_perm_disc = text_of(&rt, &row_disclosure_key("provider.opencode.permissions"));
    assert!(
        acp_perm_disc.contains("provider.opencode.permissions"),
        "{acp_perm_disc}"
    );
    assert!(acp_perm_disc.contains("Default: Ask"), "{acp_perm_disc}");
    assert!(
        acp_perm_disc.contains("Sidekicks: read only"),
        "{acp_perm_disc}"
    );

    // Resetting OpenCode enablement sends ProviderAcp { Enabled(None) } and decrements rail count.
    rt.update(|_, tx| tx.scroll_into_view_in(DETAIL_KEY, enable_reset_key(&opencode_id)));
    settled(&mut rt);
    press(&mut rt, &enable_reset_key(&opencode_id));
    settled(&mut rt);
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderAcp {
            provider: opencode_id,
            pin: AcpProviderPin::Enabled(None),
        }]
    );
    assert_eq!(text_of(&rt, &nav_count_key(SettingGroup::Providers)), "1");
}

#[test]
fn other_provider_settings_use_shared_setting_row_without_fixed_only_filter() {
    use shaman_protocol::{
        ReasoningSummaryDetail, SettingScope, SettingsDiagnostic, SettingsDiagnosticSeverity,
        settings::{SettingChoice, SettingDescriptor, SettingValues, SidekickAccess, keys},
    };

    fn spell_open_test(_: &EffectiveSettings) -> String {
        "custom-42".to_owned()
    }
    fn open_named_mutation() -> SettingMutation {
        SettingMutation::ProviderCodexReasoningSummary {
            value: Some(ReasoningSummaryDetail::Auto),
        }
    }

    static OPEN_NAMED: &[SettingChoice] = &[SettingChoice {
        value: "auto",
        plain: None,
        needs_remote: false,
        build_mutation: open_named_mutation,
    }];
    static SYNTHETIC_SCHEMA: &[SettingDescriptor] = &[SettingDescriptor {
        key: "provider.codex.testOpen",
        label: "Open provider setting",
        description: "Synthetic open provider setting proving no Fixed-only filter exists",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: OPEN_NAMED,
            accepts: "a custom value",
            spell: spell_open_test,
            chosen_at: None,
        },
        reset: SettingMutation::ProviderCodexReasoningSummary { value: None },
    }];

    // 1. Default SCHEMA: Codex's `provider.codex.reasoningSummary` renders through the shared `setting_row`.
    let (mut rt, mut replies) = attached();
    let config_file = absolute_root().join("shaman.jsonc");
    land(
        &mut rt,
        settings_snapshot_as(move |snapshot| {
            fixtures::provider_settings_snapshot(snapshot);
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Warning,
                file: config_file,
                key: Some(keys::PROVIDER_CODEX_REASONING_SUMMARY.to_owned()),
                message: "ignored unknown reasoning summary".to_owned(),
            });
        }),
    );
    settled(&mut rt);
    let _ = asked(&mut replies);

    on_providers(&mut rt, &mut replies);
    select(&mut rt, "codex");

    assert!(
        find(
            &rt,
            &setting_row_key(keys::PROVIDER_CODEX_REASONING_SUMMARY)
        )
        .is_some()
    );
    assert!(find(&rt, &row_dot_key(keys::PROVIDER_CODEX_REASONING_SUMMARY)).is_some());
    assert!(find(&rt, &row_reset_key(keys::PROVIDER_CODEX_REASONING_SUMMARY)).is_some());
    assert!(
        find(
            &rt,
            &row_segment_key(keys::PROVIDER_CODEX_REASONING_SUMMARY, 0)
        )
        .is_some()
    );
    // Provider detail is always narrower than `STACK_THRESHOLD`, so `other_settings` stack controls beneath the
    // full-width description rather than squeezing the description into a narrow column.
    let rs_desc = rect(
        &rt,
        &crate::settings::row_description_key(keys::PROVIDER_CODEX_REASONING_SUMMARY),
    );
    let rs_ctrl = rect(
        &rt,
        &crate::settings::row_control_key(keys::PROVIDER_CODEX_REASONING_SUMMARY),
    );
    assert!(
        rs_ctrl.y >= rs_desc.bottom() - 0.5,
        "provider detail other_settings control {rs_ctrl:?} should stack beneath description {rs_desc:?}"
    );
    assert!(
        rs_desc.w > 200.0,
        "provider detail description should span detail width instead of wrapping into a narrow column: {rs_desc:?}"
    );
    assert!(
        text_of(
            &rt,
            &row_diagnostic_key(keys::PROVIDER_CODEX_REASONING_SUMMARY, 0)
        )
        .contains("ignored unknown reasoning summary")
    );
    press_in_detail(&mut rt, "settings-info-provider.codex.reasoningSummary");
    settled(&mut rt);
    assert!(
        text_of(
            &rt,
            &row_disclosure_key(keys::PROVIDER_CODEX_REASONING_SUMMARY)
        )
        .contains(keys::PROVIDER_CODEX_REASONING_SUMMARY)
    );

    // 2. Synthetic Open Provider Setting in `window.settings.schema`: renders through `setting_row` with its spelled
    // custom badge, pinned Reset, inline diagnostic, and `i` metadata disclosure (zero Fixed-only filter).
    let open_key = "provider.codex.testOpen";
    let config_file = absolute_root().join("shaman.jsonc");
    rt.update(|window, _| window.settings.set_schema(SYNTHETIC_SCHEMA));
    land(
        &mut rt,
        settings_snapshot_as(move |snapshot| {
            fixtures::provider_settings_snapshot(snapshot);
            snapshot
                .pinned
                .insert(open_key.to_owned(), config_file.clone());
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::AtNextStart,
                file: config_file,
                key: Some(open_key.to_owned()),
                message: "changed outside Shaman; takes effect at the next start".to_owned(),
            });
        }),
    );
    settled(&mut rt);
    let _ = asked(&mut replies);
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "codex");

    assert!(find(&rt, &setting_row_key(open_key)).is_some());
    assert_eq!(
        text_of(&rt, &row_custom_badge_key(open_key)),
        "custom-42 · from config"
    );
    assert!(find(&rt, &row_dot_key(open_key)).is_some());
    assert!(find(&rt, &row_reset_key(open_key)).is_some());
    assert!(
        text_of(&rt, &row_diagnostic_key(open_key, 0)).contains("takes effect at the next start")
    );
    press_in_detail(&mut rt, "settings-info-provider.codex.testOpen");
    settled(&mut rt);
    assert!(text_of(&rt, &row_disclosure_key(open_key)).contains(open_key));
}

#[test]
fn check_for_updates_reports_post_read_summary_in_footer_live_region_and_waits_for_owed_read() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);

    // 1. Fresh check where OpenCode has an update available.
    press(&mut rt, CHECK_UPDATES_KEY);
    let check_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::CheckForUpdates { request_id }] => *request_id,
        other => panic!("expected CheckForUpdates: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::UpdatesChecked {
            request_id: check_id,
            result: Ok(CatalogRead::Fresh),
        }),
    );
    assert!(
        find(&rt, FOOT_NOTICE_KEY).is_none(),
        "fresh summary waits until the post-check inventory read completes"
    );
    let read_id = read_asked(&mut replies);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: read_id,
            result: Ok(fixtures::provider_inventory()),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        "Updates available: OpenCode v1.5.0."
    );
    let tree = rt.accessibility_json();
    let notice = a11y_node(&tree, FOOT_NOTICE_KEY).expect("footer notice in a11y tree");
    assert_eq!(notice["role"], "status");
    assert!(
        a11y_states(notice).contains(&"live-polite"),
        "footer summary is announced politely via its live region: {:?}",
        a11y_states(notice)
    );

    // 2. Fresh check where every installed provider is up to date, with an earlier Read already in flight so the
    // summary waits for the owed post-check Read rather than reading the stale pre-check Read.
    rt.update(|window, _| window.read_providers());
    let pre_check_read = read_asked(&mut replies);

    press(&mut rt, CHECK_UPDATES_KEY);
    let check_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::CheckForUpdates { request_id }] => *request_id,
        other => panic!("expected CheckForUpdates: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::UpdatesChecked {
            request_id: check_id,
            result: Ok(CatalogRead::Fresh),
        }),
    );
    assert!(
        providers_requests(&asked(&mut replies)).is_empty(),
        "post-check read is owed behind the in-flight pre-check read"
    );

    // Pre-check read lands with old update_available -> must NOT post the summary yet!
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: pre_check_read,
            result: Ok(fixtures::provider_inventory()),
        }),
    );
    assert!(
        find(&rt, FOOT_NOTICE_KEY).is_none(),
        "must not summarize from the pre-check inventory read"
    );
    let post_check_read = read_asked(&mut replies);

    // Post-check read lands with all providers up to date -> posts "Every installed provider is up to date."
    let mut up_to_date = fixtures::provider_inventory();
    for entry in &mut up_to_date.providers {
        if let Some(install) = entry.registry.as_mut() {
            install.update_available = None;
        }
    }
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: post_check_read,
            result: Ok(up_to_date.clone()),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        "Every installed provider is up to date."
    );

    // 3. Starting "Re-check availability" while a post-check inventory read is in flight must not discard the pending
    // update summary, and a succeeding recheck must not clear the posted update summary.
    press(&mut rt, CHECK_UPDATES_KEY);
    let check_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::CheckForUpdates { request_id }] => *request_id,
        other => panic!("expected CheckForUpdates: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::UpdatesChecked {
            request_id: check_id,
            result: Ok(CatalogRead::Fresh),
        }),
    );
    let summary_read = read_asked(&mut replies);

    press(&mut rt, RECHECK_ALL_KEY);
    let recheck_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::RecheckAvailability { request_id }] => *request_id,
        other => panic!("expected RecheckAvailability: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: summary_read,
            result: Ok(fixtures::provider_inventory()),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        "Updates available: OpenCode v1.5.0."
    );
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::AvailabilityRechecked {
            request_id: recheck_id,
            result: Ok(()),
        }),
    );
    let _ = read_asked(&mut replies);
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, FOOT_NOTICE_KEY),
        "Updates available: OpenCode v1.5.0.",
        "a succeeding availability recheck preserves the update check summary"
    );
}

#[test]
fn native_providers_show_immediately_before_initial_inventory_loads_and_on_initial_failure() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        settings_snapshot_as(|snapshot| {
            snapshot.settings.provider.codex.enabled = true;
            snapshot.settings.provider.copilot.enabled = false;
            snapshot.settings.provider.claude.enabled = true;
        }),
    );
    settled(&mut rt);
    let _ = asked(&mut replies);

    rt.update(|window, tx| window.open_settings(tx));
    rt.frame(0.0);
    press(&mut rt, &nav_key(SettingGroup::Providers));
    settled(&mut rt);
    let initial_read = read_asked(&mut replies);

    // 1. Initial read in flight (`inventory: None`): Native Providers appear immediately under Configured providers
    // beside the quiet inline `"Reading providers…"` indicator.
    for id in ["codex", "copilot", "claude"] {
        assert!(
            find(&rt, &row_key(&ProviderId::new(id))).is_some(),
            "native provider {id} is visible before initial inventory arrives"
        );
    }
    assert_eq!(text_of(&rt, LOADING_INLINE_KEY), "Reading providers…");
    // Enabled Native provider (Codex) shows "Checking availability…", NEVER "Off".
    let codex_avail = text_of(&rt, AVAILABILITY_KEY);
    assert!(
        codex_avail.contains("Checking availability…") && !codex_avail.contains("Off"),
        "enabled native provider while loading must read checking, not off: {codex_avail:?}"
    );
    // Disabled Native provider (Copilot) honestly shows "Off, so Shaman leaves it alone".
    select(&mut rt, "copilot");
    assert!(text_of(&rt, AVAILABILITY_KEY).contains("Off, so Shaman leaves it alone"));

    // Toggling a Native Provider works even before initial inventory lands.
    press(&mut rt, ENABLE_KEY);
    assert_eq!(
        mutations(&asked(&mut replies))
            .into_iter()
            .map(|(_, m)| m)
            .collect::<Vec<_>>(),
        [SettingMutation::ProviderCopilotEnabled { value: Some(true) }]
    );

    // 2. Initial read fails: Native Providers remain visible, enabled ones show "Couldn't check availability" (never
    // "Off"), and the quiet inline strip shows the failure message + "Try again".
    select(&mut rt, "codex");
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: initial_read,
            result: Err(ProviderFailure {
                kind: None,
                message: crate::run::own::NOT_ANSWERING.to_owned(),
            }),
        }),
    );
    settled(&mut rt);
    for id in ["codex", "copilot", "claude"] {
        assert!(find(&rt, &row_key(&ProviderId::new(id))).is_some());
    }
    let failed_avail = text_of(&rt, AVAILABILITY_KEY);
    assert!(
        failed_avail.contains("Couldn't check availability") && !failed_avail.contains("Off"),
        "enabled native provider after failed initial read must read failed, not off: {failed_avail:?}"
    );
    assert!(text_of(&rt, LOADING_INLINE_KEY).contains("Couldn't read providers."));
    let retry_el = element(&rt, LIST_RETRY_KEY);
    assert_eq!(retry_el.role, "button");
    assert_eq!(retry_el.label.as_deref(), Some("Try again"));

    // 3. Pressing "Try again" returns to "Checking availability…" + "Reading providers…", then lands ACP providers.
    press(&mut rt, LIST_RETRY_KEY);
    settled(&mut rt);
    let retry_read = read_asked(&mut replies);
    assert!(text_of(&rt, AVAILABILITY_KEY).contains("Checking availability…"));
    assert_eq!(text_of(&rt, LOADING_INLINE_KEY), "Reading providers…");

    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: retry_read,
            result: Ok(fixtures::provider_inventory()),
        }),
    );
    settled(&mut rt);
    assert!(find(&rt, LOADING_INLINE_KEY).is_none());
    assert!(find(&rt, &row_key(&ProviderId::new("opencode"))).is_some());
}

#[test]
fn providers_diagnostics_and_loading_scenes_render_expected_states() {
    let mut rt = Opening::new().open().rt;

    pose(&mut rt, "settings-providers-diagnostics");
    settled(&mut rt);
    let codex = ProviderId::new("codex");
    let opencode = ProviderId::new("opencode");
    assert!(find(&rt, &diag_dot_key(&codex)).is_some());
    assert!(find(&rt, &diag_dot_key(&opencode)).is_some());
    assert_eq!(
        text_of(&rt, &enable_key_el(&codex)),
        shaman_protocol::settings::keys::PROVIDER_CODEX_ENABLED
    );
    assert!(find(&rt, &enable_reset_key(&codex)).is_some());
    assert!(
        find(
            &rt,
            &row_diagnostic_key(shaman_protocol::settings::keys::PROVIDER_CODEX_ENABLED, 0)
        )
        .is_some()
    );
    assert!(find(&rt, &nav_dot_key(SettingGroup::Providers)).is_some());

    pose(&mut rt, "settings-providers-loading");
    settled(&mut rt);
    assert!(find(&rt, &row_key(&codex)).is_some());
    assert!(find(&rt, &row_key(&ProviderId::new("copilot"))).is_some());
    assert!(find(&rt, &row_key(&ProviderId::new("claude"))).is_some());
    assert_eq!(text_of(&rt, LOADING_INLINE_KEY), "Reading providers…");
    let loading_avail = text_of(&rt, AVAILABILITY_KEY);
    assert!(
        loading_avail.contains("Checking availability…") && !loading_avail.contains("Off"),
        "{loading_avail:?}"
    );
}

#[test]
fn other_provider_settings_render_synthetic_numeric_text_list_and_agent_selection_open_settings() {
    use rune::{Key, KeyEvent, Mods};
    use shaman_protocol::{
        AgentSelection, ApprovalPosture, ClaudePermissionMode, DerivationErrand, ModelAvailability,
        ModelCatalog, ModelDescriptor, ModelDetails, ModelId, PenaltyThreshold,
        ProviderCatalogStatus, ProviderId, ProviderKind, ProviderModelCatalog, SettingScope,
        SettingsDiagnostic, SettingsDiagnosticSeverity,
        settings::{
            NumericSettingChoice, PlainWords, SettingChoice, SettingChoiceSurface,
            SettingDescriptor, SettingValues, SidekickAccess, TextListSettingChoice,
        },
    };

    fn seed_numeric(s: &EffectiveSettings) -> u64 {
        s.compaction.scheduled.minimum_penalty.cents()
    }
    fn validate_numeric(input: &str) -> Result<u64, &'static str> {
        let parsed: u64 = input.trim().parse().map_err(|_| "Enter whole cents")?;
        if (10..=10_000).contains(&parsed) {
            Ok(parsed)
        } else {
            Err("Enter between 10 and 10000 cents")
        }
    }
    fn spell_numeric_val(v: u64) -> String {
        format!("${}.{:02}", v / 100, v % 100)
    }
    fn spell_numeric_effective(s: &EffectiveSettings) -> String {
        spell_numeric_val(s.compaction.scheduled.minimum_penalty.cents())
    }
    fn pin_numeric(v: u64) -> SettingMutation {
        SettingMutation::CompactionScheduledMinimumPenalty {
            value: Some(PenaltyThreshold::from_cents(v).expect("valid synthetic penalty")),
        }
    }

    fn admits_tag(entry: &str) -> bool {
        let trimmed = entry.trim();
        !trimmed.is_empty() && !trimmed.contains(' ')
    }
    fn seed_tags(s: &EffectiveSettings) -> Vec<String> {
        s.serving.relays.clone()
    }
    fn spell_tags(s: &EffectiveSettings) -> String {
        if s.serving.relays.is_empty() {
            "none".to_owned()
        } else {
            s.serving.relays.join(", ")
        }
    }
    fn pin_tags(entries: Vec<String>) -> SettingMutation {
        SettingMutation::ServingRelays {
            value: Some(entries),
        }
    }

    fn spell_helper(s: &EffectiveSettings) -> String {
        match &s.derivation.errand {
            DerivationErrand::FollowSession => "auto".to_owned(),
            DerivationErrand::Off => "off".to_owned(),
            DerivationErrand::Pinned(sel) => {
                format!("{}/{}", sel.provider.as_str(), sel.model.as_str())
            }
        }
    }
    fn current_helper(s: &EffectiveSettings) -> Option<AgentSelection> {
        match &s.derivation.errand {
            DerivationErrand::Pinned(sel) => Some(sel.clone()),
            _ => None,
        }
    }
    fn pin_helper(sel: AgentSelection) -> SettingMutation {
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(sel)),
        }
    }
    fn helper_auto() -> SettingMutation {
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::FollowSession),
        }
    }
    fn helper_off() -> SettingMutation {
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Off),
        }
    }

    static HELPER_NAMED: &[SettingChoice] = &[
        SettingChoice {
            value: "auto",
            plain: None,
            needs_remote: false,
            build_mutation: helper_auto,
        },
        SettingChoice {
            value: "off",
            plain: Some(PlainWords {
                words: "Disabled",
                meaning: "Never run helper",
            }),
            needs_remote: false,
            build_mutation: helper_off,
        },
    ];
    static EMPTY_NAMED: &[SettingChoice] = &[];
    static SYNTHETIC_PROVIDER_OPEN_SCHEMA: &[SettingDescriptor] = &[
        SettingDescriptor {
            key: "provider.codex.testNumeric",
            label: "Synthetic numeric budget",
            description: "Synthetic pure numeric provider setting with live dollar preview",
            group: SettingGroup::Providers,
            scope: SettingScope::Server,
            sidekick: SidekickAccess::ReadAndChange,
            values: SettingValues::Open {
                named: EMPTY_NAMED,
                accepts: "cents",
                spell: spell_numeric_effective,
                chosen_at: Some(SettingChoiceSurface::Numeric(NumericSettingChoice::new(
                    "cents",
                    seed_numeric,
                    validate_numeric,
                    spell_numeric_val,
                    pin_numeric,
                ))),
            },
            reset: SettingMutation::CompactionScheduledMinimumPenalty { value: None },
        },
        SettingDescriptor {
            key: "provider.codex.testTextList",
            label: "Synthetic relay tags",
            description: "Synthetic plain TextList provider setting",
            group: SettingGroup::Providers,
            scope: SettingScope::Server,
            sidekick: SidekickAccess::ReadAndChange,
            values: SettingValues::Open {
                named: EMPTY_NAMED,
                accepts: "tag strings",
                spell: spell_tags,
                chosen_at: Some(SettingChoiceSurface::TextList(TextListSettingChoice::new(
                    "tag",
                    "Add a tag",
                    "a tag without spaces",
                    admits_tag,
                    seed_tags,
                    pin_tags,
                ))),
            },
            reset: SettingMutation::ServingRelays { value: None },
        },
        SettingDescriptor {
            key: "provider.codex.testAgentSelection",
            label: "Synthetic helper model",
            description: "Synthetic AgentSelection provider setting",
            group: SettingGroup::Providers,
            scope: SettingScope::Server,
            sidekick: SidekickAccess::ReadAndChange,
            values: SettingValues::Open {
                named: HELPER_NAMED,
                accepts: "an agent selection",
                spell: spell_helper,
                chosen_at: Some(SettingChoiceSurface::AgentSelection {
                    current: current_helper,
                    pin: pin_helper,
                }),
            },
            reset: SettingMutation::DerivationErrand { value: None },
        },
    ];

    let catalog = ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("claude"),
            display_name: "Claude".to_owned(),
            models: vec![ModelDescriptor {
                id: ModelId::new("claude-haiku-4-5"),
                provider: ProviderId::new("claude"),
                display_name: "Haiku 4.5".to_owned(),
                description: "Fast model".to_owned(),
                is_default: true,
                availability: ModelAvailability::Available,
                options: Vec::new(),
                details: ModelDetails::default(),
            }],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::Default,
            }),
            kind: Some(ProviderKind::Native),
            capabilities: None,
        }],
    };

    let num_key = "provider.codex.testNumeric";
    let list_key = "provider.codex.testTextList";
    let agent_key = "provider.codex.testAgentSelection";
    let config_file = absolute_root().join("shaman.jsonc");

    let (mut rt, mut replies) = attached();
    rt.update(move |window, _| {
        window
            .model
            .model_picker_mut()
            .adopt_catalog(shaman_protocol::Origin::Local, catalog);
        window.settings.set_schema(SYNTHETIC_PROVIDER_OPEN_SCHEMA);
    });
    land(
        &mut rt,
        settings_snapshot_as(move |snapshot| {
            fixtures::provider_settings_snapshot(snapshot);
            snapshot.settings.compaction.scheduled.minimum_penalty =
                PenaltyThreshold::from_cents(250).expect("250 cents");
            snapshot.settings.serving.relays = vec!["alpha".to_owned()];
            for key in [num_key, list_key, agent_key] {
                snapshot.pinned.insert(key.to_owned(), config_file.clone());
            }
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Warning,
                file: config_file.clone(),
                key: Some(num_key.to_owned()),
                message: "numeric diagnostic on provider".to_owned(),
            });
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::AtNextStart,
                file: config_file.clone(),
                key: Some(list_key.to_owned()),
                message: "list diagnostic on provider".to_owned(),
            });
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Warning,
                file: config_file,
                key: Some(agent_key.to_owned()),
                message: "agent diagnostic on provider".to_owned(),
            });
        }),
    );
    settled(&mut rt);
    let _ = asked(&mut replies);

    on_providers(&mut rt, &mut replies);
    select(&mut rt, "codex");

    // 1. Synthetic Numeric Open Setting renders with live preview, diagnostic, disclosure, and commits edits.
    assert!(find(&rt, &setting_row_key(num_key)).is_some());
    assert_eq!(
        text_of(&rt, &crate::settings::row_numeric_preview_key(num_key)),
        "$2.50"
    );
    assert!(
        text_of(&rt, &row_diagnostic_key(num_key, 0)).contains("numeric diagnostic on provider")
    );
    press_in_detail(&mut rt, &crate::settings::row_info_key(num_key));
    settled(&mut rt);
    assert!(text_of(&rt, &row_disclosure_key(num_key)).contains(num_key));

    rt.update(move |w, tx| {
        let input_key = crate::settings::row_numeric_input_key(num_key);
        let edit = w.settings.numeric_draft_mut(num_key, "250");
        crate::pickers::sync_edit(edit, "425");
        edit.focused = true;
        tx.focus(input_key, true);
    });
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, &crate::settings::row_numeric_preview_key(num_key)),
        "$4.25"
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settled(&mut rt);
    let num_edits = mutations(&asked(&mut replies));
    assert_eq!(num_edits.len(), 1);
    assert_eq!(
        num_edits[0].1,
        SettingMutation::CompactionScheduledMinimumPenalty {
            value: Some(PenaltyThreshold::from_cents(425).unwrap()),
        }
    );

    // 2. Synthetic TextList Open Setting renders entries, add bar, diagnostic, disclosure, commits add, and 2-step Esc.
    assert!(find(&rt, &setting_row_key(list_key)).is_some());
    assert!(text_of(&rt, &crate::settings::row_list_entry_key(list_key, 0)).contains("alpha"));
    assert!(text_of(&rt, &row_diagnostic_key(list_key, 0)).contains("list diagnostic on provider"));
    press_in_detail(&mut rt, &crate::settings::row_info_key(list_key));
    settled(&mut rt);
    assert!(text_of(&rt, &row_disclosure_key(list_key)).contains(list_key));

    rt.update(move |w, tx| {
        let input_key = crate::settings::row_list_input_key(list_key);
        let edit = w.settings.list_input_mut(list_key);
        crate::pickers::sync_edit(edit, "beta");
        edit.focused = true;
        tx.focus(input_key, true);
    });
    settled(&mut rt);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settled(&mut rt);
    let list_edits = mutations(&asked(&mut replies));
    assert_eq!(list_edits.len(), 1);
    assert_eq!(
        list_edits[0].1,
        SettingMutation::ServingRelays {
            value: Some(vec!["alpha".to_owned(), "beta".to_owned()]),
        }
    );
    // 2-step Escape inside provider detail TextList input returns focus to the parent row without closing Settings.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settled(&mut rt);
    assert!(rt.state.settings.open);
    assert_eq!(
        focused(&rt).as_deref(),
        Some(setting_row_key(list_key).as_str())
    );

    // 3. Synthetic AgentSelection Open Setting opens Setting-mode ModelPicker, commits Use, and restores focus.
    assert!(find(&rt, &setting_row_key(agent_key)).is_some());
    assert!(
        text_of(&rt, &row_diagnostic_key(agent_key, 0)).contains("agent diagnostic on provider")
    );
    press_in_detail(&mut rt, &crate::settings::row_info_key(agent_key));
    settled(&mut rt);
    assert!(text_of(&rt, &row_disclosure_key(agent_key)).contains(agent_key));

    press_in_detail(&mut rt, &row_segment_key(agent_key, 2));
    settled(&mut rt);
    assert!(rt.state.model.model_picker().is_open());
    assert!(find(&rt, "model-picker-posture").is_none());
    let _ = asked(&mut replies);

    press(&mut rt, "model-picker-model-claude-claude-haiku-4-5");
    press(&mut rt, "model-picker-use");
    settled(&mut rt);

    let agent_edits = mutations(&asked(&mut replies));
    assert_eq!(agent_edits.len(), 1);
    assert_eq!(
        agent_edits[0].1,
        SettingMutation::DerivationErrand {
            value: Some(DerivationErrand::Pinned(AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("claude-haiku-4-5"),
                options: Vec::new(),
            })),
        }
    );
    assert!(text_of(&rt, &crate::settings::row_agent_strip_key(agent_key)).contains("Haiku 4.5"));
    assert_eq!(
        focused(&rt).as_deref(),
        Some(setting_row_key(agent_key).as_str())
    );
}
