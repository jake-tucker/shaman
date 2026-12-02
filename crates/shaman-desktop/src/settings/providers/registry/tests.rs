use rune::{Key, KeyEvent, Runtime};
use shaman_client_runtime::Replies;
use shaman_managed_client::ProviderRefusalKind;
use shaman_protocol::{AcpChannel, ProviderId, RegistryCatalog, RegistryInstall};

use super::*;
use crate::fixtures;
use crate::run::Desktop;
use crate::run::own::{OwnAnswer, ProvidersAnswer};
use crate::settings::SETTINGS_TITLE_KEY;
use crate::settings::providers::tests::{
    BARE, attached, on_providers, providers_requests, settled,
};
use crate::settings::providers::{BROWSE_KEY, ProvidersSubject, ProvidersSubview};
use crate::testing::{asked, element, find, hand_own, press, text_of, within};

/// The ACP Registry browser opened from the Providers tab, `catalog` answering the read it asks.
fn on_registry(rt: &mut Runtime<Window>, replies: &mut Replies<Desktop>, catalog: RegistryCatalog) {
    on_providers(rt, replies);
    press(rt, BROWSE_KEY);
    let request_id = match providers_requests(&asked(replies)).as_slice() {
        [
            ProvidersRequest::ReadRegistry {
                request_id,
                refresh: false,
            },
        ] => *request_id,
        other => panic!("the ACP registry is read as the browser opens: {other:?}"),
    };
    hand_own(
        rt,
        OwnAnswer::Providers(ProvidersAnswer::RegistryRead {
            request_id,
            result: Ok(catalog),
        }),
    );
    settled(rt);
}

fn choose(rt: &mut Runtime<Window>, provider: &str) {
    press(rt, &row_key(&ProviderId::new(provider)));
    settled(rt);
}

/// The IDs of the rows listed, in order.
fn listed_ids(rt: &Runtime<Window>) -> Vec<String> {
    within(rt, ROWS_KEY)
        .into_iter()
        .filter_map(|element| element.key)
        .filter_map(|key| {
            key.strip_prefix("settings-registry-row-")
                .map(str::to_owned)
        })
        .collect()
}

/// The search field's clear button, where it is drawn.
fn clear_button(rt: &Runtime<Window>) -> Option<crate::testing::Rect> {
    within(rt, SEARCH_KEY)
        .iter()
        .any(|element| element.key.as_deref() == Some("action"))
        .then(|| crate::testing::rect(rt, SEARCH_KEY))
}

fn esc(rt: &mut Runtime<Window>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: BARE,
    });
    settled(rt);
}

#[test]
fn the_browser_drills_in_under_a_breadcrumb_and_esc_steps_back_before_shutting_the_sheet() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));

    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Registry
    );
    assert_eq!(text_of(&rt, SETTINGS_TITLE_KEY), "ACP registry");
    assert!(find(&rt, REGISTRY_KEY).is_some());
    assert!(
        find(&rt, crate::settings::providers::removal::DIALOG_KEY).is_none(),
        "no dialog stands over the sheet"
    );
    assert!(
        find(&rt, crate::settings::providers::LIST_KEY).is_none(),
        "the browser takes the Providers' place in the sheet"
    );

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
fn the_list_puts_what_runs_here_first_badges_each_entry_and_searches_live() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));

    assert_eq!(
        listed_ids(&rt),
        [
            "opencode",
            "qwen-code",
            "kimi-code",
            "cline",
            "auggie",
            "vtcode"
        ]
    );
    let badges = |rt: &Runtime<Window>, id: &str| text_of(rt, &badges_key(&ProviderId::new(id)));
    assert_eq!(badges(&rt, "opencode"), "Update available");
    assert_eq!(badges(&rt, "qwen-code"), "Installed");
    assert_eq!(badges(&rt, "cline"), QUARANTINED);
    assert_eq!(badges(&rt, "vtcode"), "Unsupported");
    assert!(
        element(&rt, &row_key(&ProviderId::new("vtcode"))).opacity < 1.0,
        "what cannot run here is dimmed"
    );
    assert!(
        clear_button(&rt).is_none(),
        "no clear button while there is nothing to clear"
    );

    rt.update(|window, _| window.settings.providers.registry.search = TextEdit::new("KIMI"));
    settled(&mut rt);
    assert_eq!(listed_ids(&rt), ["kimi-code"]);
    assert_eq!(text_of(&rt, TITLE_KEY), "Kimi Code");
    assert!(clear_button(&rt).is_some());

    press(&mut rt, &format!("{SEARCH_KEY}/action"));
    settled(&mut rt);
    assert_eq!(rt.state.settings.providers.registry.search.text, "");
    assert_eq!(listed_ids(&rt).len(), 6);

    rt.update(|window, _| {
        window.settings.providers.registry.search = TextEdit::new("nothing like it");
    });
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, STATUS_KEY),
        "Nothing in the ACP registry matches."
    );
}

#[test]
fn a_quarantined_entry_asks_in_the_install_buttons_place_before_it_installs() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "cline");
    assert!(text_of(&rt, QUARANTINE_KEY).contains("sends telemetry"));

    press(&mut rt, INSTALL_KEY);
    settled(&mut rt);
    assert!(
        providers_requests(&asked(&mut replies)).is_empty(),
        "nothing is installed before the reader answers"
    );
    assert!(
        find(&rt, INSTALL_KEY).is_none(),
        "the question stands in the button's place"
    );
    assert!(text_of(&rt, CONFIRM_KEY).contains(InstallKind::Install.confirm_title()));

    press(&mut rt, CONFIRM_CANCEL_KEY);
    settled(&mut rt);
    assert!(find(&rt, CONFIRM_KEY).is_none());
    assert!(find(&rt, INSTALL_KEY).is_some());

    press(&mut rt, INSTALL_KEY);
    settled(&mut rt);
    press(&mut rt, CONFIRM_INSTALL_KEY);
    settled(&mut rt);
    assert_eq!(
        providers_requests(&asked(&mut replies)),
        [ProvidersRequest::Install {
            request_id: rt.state.settings.providers.registry.installing[&ProviderId::new("cline")]
                .request_id,
            provider: ProviderId::new("cline"),
            channel: Some(AcpChannel::Npx),
        }]
    );
    assert!(find(&rt, INSTALLING_KEY).is_some());
    assert!(
        within(&rt, &badges_key(&ProviderId::new("cline")))
            .iter()
            .any(|element| element.label.as_deref() == Some("Installing")),
        "its row spins while it installs"
    );
}

#[test]
fn the_channel_chosen_is_installed_through_and_a_binary_without_a_checksum_says_so() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "kimi-code");

    assert_eq!(text_of(&rt, INSTALL_KEY), "Install via binary");
    assert_eq!(text_of(&rt, UNVERIFIED_KEY), "Unverified checksum");

    press(&mut rt, &channel_key(AcpChannel::Npx));
    settled(&mut rt);
    assert_eq!(text_of(&rt, INSTALL_KEY), "Install via npx");
    assert!(
        find(&rt, UNVERIFIED_KEY).is_none(),
        "a toolchain's package is not Shaman's download"
    );

    rt.update(|window, tx| {
        assert!(window.run_settings_command(SemanticCommandId::RegistryBrowserChannelCycle, tx));
    });
    settled(&mut rt);
    assert_eq!(text_of(&rt, INSTALL_KEY), "Install via uvx");

    press(&mut rt, INSTALL_KEY);
    match providers_requests(&asked(&mut replies)).as_slice() {
        [
            ProvidersRequest::Install {
                provider,
                channel: Some(AcpChannel::Uvx),
                ..
            },
        ] if provider.as_str() == "kimi-code" => {}
        other => panic!("kimi-code is installed through uvx: {other:?}"),
    }
}

#[test]
fn installs_run_side_by_side_go_on_as_the_reader_steps_back_and_read_both_lists_again() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "kimi-code");
    press(&mut rt, INSTALL_KEY);
    choose(&mut rt, "auggie");
    press(&mut rt, INSTALL_KEY);
    let ids = providers_requests(&asked(&mut replies))
        .into_iter()
        .map(|request| match request {
            ProvidersRequest::Install {
                request_id,
                provider,
                ..
            } => (request_id, provider),
            other => panic!("only installs are asked: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2, "the second install waits on nothing");

    esc(&mut rt);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Detail
    );
    let (request_id, provider) = ids[0].clone();
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Installed {
            request_id,
            provider: provider.clone(),
            result: Ok(RegistryInstall {
                id: provider,
                name: "Kimi Code".to_owned(),
                version: "2.1.0".to_owned(),
                channel: AcpChannel::Binary,
                checksum_verified: Some(false),
                update_available: None,
            }),
        }),
    );
    settled(&mut rt);
    let asks = providers_requests(&asked(&mut replies));
    assert!(
        asks.iter().any(|request| matches!(
            request,
            ProvidersRequest::ReadRegistry { refresh: false, .. }
        )),
        "the ACP registry is read again: {asks:?}"
    );
    let read = asks
        .iter()
        .find_map(|request| match request {
            ProvidersRequest::Read { request_id } => Some(*request_id),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the providers are read again: {asks:?}"));
    let mut inventory = fixtures::provider_inventory();
    let mut kimi = inventory
        .providers
        .iter()
        .find(|entry| entry.id.as_str() == "qwen-code")
        .unwrap()
        .clone();
    kimi.id = ProviderId::new("kimi-code");
    kimi.display_name = "Kimi Code".to_owned();
    inventory.providers.push(kimi);
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Read {
            request_id: read,
            result: Ok(inventory),
        }),
    );
    settled(&mut rt);

    rt.update(|window, tx| window.open_registry_browser(tx));
    settled(&mut rt);
    choose(&mut rt, "kimi-code");
    assert_eq!(
        text_of(&rt, OUTCOME_KEY),
        "Installed v2.1.0 via binary. Its checksum wasn't published, so the download wasn't checked.\nShow in providers"
    );
    choose(&mut rt, "auggie");
    assert!(
        find(&rt, INSTALLING_KEY).is_some(),
        "the other install still spins"
    );

    choose(&mut rt, "kimi-code");
    press(&mut rt, SHOW_INSTALLED_KEY);
    settled(&mut rt);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Detail
    );
    assert_eq!(
        rt.state.settings.providers.selected,
        Some(ProviderId::new("kimi-code"))
    );
}

#[test]
fn an_update_keeps_to_the_channel_installed_from_and_a_conflict_is_said_on_the_entry() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "opencode");
    assert_eq!(text_of(&rt, INSTALL_KEY), "Update to v1.5.0");
    assert!(
        element(&rt, &channel_key(AcpChannel::Npx)).fill
            != element(&rt, &channel_key(AcpChannel::Binary)).fill,
        "the channel it is installed from is the one shown chosen"
    );

    press(&mut rt, INSTALL_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [
            ProvidersRequest::Update {
                request_id,
                provider,
                channel: None,
            },
        ] if provider.as_str() == "opencode" => *request_id,
        other => panic!("opencode is updated on its own channel: {other:?}"),
    };
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::Updated {
            request_id,
            provider: ProviderId::new("opencode"),
            result: Err(ProviderFailure {
                kind: Some(ProviderRefusalKind::Conflict),
                message: "An update of opencode is under way already.".to_owned(),
            }),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, OUTCOME_KEY),
        "Couldn't update it now. An update of opencode is under way already."
    );
    assert!(find(&rt, INSTALL_KEY).is_some(), "it may be asked again");
}

#[test]
fn offline_shows_what_was_read_last_under_a_banner_whose_refresh_reads_afresh() {
    let (mut rt, mut replies) = attached();
    rt.update(|window, _| {
        window
            .settings
            .providers
            .registry
            .pose_clock(|| 3 * 3_600_000 + 59_000);
    });
    let mut catalog = fixtures::registry_catalog(true);
    catalog.fetched_at_millis = 0;
    on_registry(&mut rt, &mut replies, catalog);

    assert_eq!(
        text_of(&rt, OFFLINE_KEY),
        "Offline — showing the ACP registry as read 3 hours ago.\nRefresh"
    );
    assert!(
        find(&rt, REFRESH_KEY).is_none(),
        "the banner's Refresh is the one offered"
    );
    press(&mut rt, OFFLINE_REFRESH_KEY);
    match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::ReadRegistry { refresh: true, .. }] => {}
        other => panic!("the ACP registry is read afresh: {other:?}"),
    }
}

#[test]
fn a_registry_never_read_offers_try_again_where_it_cannot_be_reached() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, BROWSE_KEY);
    let request_id = match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::ReadRegistry { request_id, .. }] => *request_id,
        other => panic!("{other:?}"),
    };
    settled(&mut rt);
    assert_eq!(text_of(&rt, STATUS_KEY), "Reading the ACP registry…");
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::RegistryRead {
            request_id,
            result: Err(ProviderFailure {
                kind: Some(ProviderRefusalKind::AcpRegistry),
                message: "The ACP registry can't be reached; try again once online.".to_owned(),
            }),
        }),
    );
    settled(&mut rt);
    assert!(text_of(&rt, STATUS_KEY).starts_with(
        "Couldn't read the ACP registry. The ACP registry can't be reached; try again once online."
    ));
    press(&mut rt, RETRY_KEY);
    match providers_requests(&asked(&mut replies)).as_slice() {
        [ProvidersRequest::ReadRegistry { refresh: true, .. }] => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_browsers_scenes_draw_their_states() {
    use crate::testing::{Opening, pose};
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-registry-quarantine");
    assert!(find(&rt, CONFIRM_KEY).is_some());
    pose(&mut rt, "settings-registry-offline");
    assert!(find(&rt, OFFLINE_KEY).is_some());
    pose(&mut rt, "settings-registry-narrow");
    let list = element(&rt, LIST_KEY).rect;
    let detail = element(&rt, DETAIL_KEY).rect;
    assert!(
        list[1] + list[3] <= detail[1] + 1.0,
        "the list stands over the details"
    );
    assert!(
        list[3] > 0.0,
        "the list's grown viewport has a height of its own"
    );
}

/// The install requests among `asks`, by the entry each is of.
fn installs(asks: &[ProvidersRequest]) -> Vec<(u64, ProviderId)> {
    asks.iter()
        .filter_map(|request| match request {
            ProvidersRequest::Install {
                request_id,
                provider,
                ..
            } => Some((*request_id, provider.clone())),
            _ => None,
        })
        .collect()
}

/// `provider` installed at `version`, as an install answers.
fn installed(rt: &mut Runtime<Window>, request_id: u64, provider: &str, version: &str) {
    hand_own(
        rt,
        OwnAnswer::Providers(ProvidersAnswer::Installed {
            request_id,
            provider: ProviderId::new(provider),
            result: Ok(RegistryInstall {
                id: ProviderId::new(provider),
                name: provider.to_owned(),
                version: version.to_owned(),
                channel: AcpChannel::Npx,
                checksum_verified: None,
                update_available: None,
            }),
        }),
    );
    settled(rt);
}

/// The fixtures' catalog with each of `installed` installed at the version it offers.
fn catalog_with(installed: &[&str]) -> RegistryCatalog {
    let mut catalog = fixtures::registry_catalog(false);
    for entry in &mut catalog.entries {
        if installed.contains(&entry.id.as_str()) {
            entry.installed_version = Some(entry.version.clone());
        }
    }
    catalog
}

/// The one read of the ACP Registry among `asks`.
fn registry_read(asks: &[ProvidersRequest]) -> Option<u64> {
    let reads = asks
        .iter()
        .filter_map(|request| match request {
            ProvidersRequest::ReadRegistry { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(reads.len() <= 1, "one read at a time: {asks:?}");
    reads.first().copied()
}

#[test]
fn two_installs_landing_together_read_the_registry_once_more_so_both_end_installed() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "kimi-code");
    press(&mut rt, INSTALL_KEY);
    choose(&mut rt, "auggie");
    press(&mut rt, INSTALL_KEY);
    let asked_installs = installs(&providers_requests(&asked(&mut replies)));
    let (kimi, auggie) = (asked_installs[0].0, asked_installs[1].0);

    installed(&mut rt, kimi, "kimi-code", "2.1.0");
    let first = registry_read(&providers_requests(&asked(&mut replies)))
        .expect("the first install reads the ACP registry again");
    installed(&mut rt, auggie, "auggie", "0.6.3");
    assert_eq!(
        registry_read(&providers_requests(&asked(&mut replies))),
        None,
        "the second owes a read behind the one in flight"
    );

    // The read in flight was answered before the second install landed on the Server's side.
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::RegistryRead {
            request_id: first,
            result: Ok(catalog_with(&["kimi-code"])),
        }),
    );
    settled(&mut rt);
    let owed = registry_read(&providers_requests(&asked(&mut replies)))
        .expect("the read owed is asked as the first answers");
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::RegistryRead {
            request_id: owed,
            result: Ok(catalog_with(&["kimi-code", "auggie"])),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, &badges_key(&ProviderId::new("auggie"))),
        "Installed"
    );
    assert_eq!(
        text_of(&rt, &badges_key(&ProviderId::new("kimi-code"))),
        "Installed"
    );
}

#[test]
fn installs_go_on_as_the_sheet_shuts_and_what_lands_meanwhile_is_taken() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "kimi-code");
    press(&mut rt, INSTALL_KEY);
    choose(&mut rt, "auggie");
    press(&mut rt, INSTALL_KEY);
    let asked_installs = installs(&providers_requests(&asked(&mut replies)));

    rt.update(|window, tx| window.close_settings(tx));
    settled(&mut rt);
    installed(&mut rt, asked_installs[0].0, "kimi-code", "2.1.0");
    assert!(
        providers_requests(&asked(&mut replies)).is_empty(),
        "nothing is read while nothing shows it"
    );

    on_registry(&mut rt, &mut replies, catalog_with(&["kimi-code"]));
    choose(&mut rt, "auggie");
    assert!(
        find(&rt, INSTALLING_KEY).is_some(),
        "the install still under way spins"
    );
    assert!(find(&rt, INSTALL_KEY).is_none(), "and is not offered again");
    choose(&mut rt, "kimi-code");
    assert!(text_of(&rt, OUTCOME_KEY).starts_with("Installed v2.1.0 via npx."));

    installed(&mut rt, asked_installs[1].0, "auggie", "0.6.3");
    choose(&mut rt, "auggie");
    assert!(text_of(&rt, OUTCOME_KEY).starts_with("Installed v0.6.3"));
}

#[test]
fn the_install_command_asks_once_and_confirms_on_the_second_and_cancel_takes_it_back() {
    let (mut rt, mut replies) = attached();
    on_registry(&mut rt, &mut replies, fixtures::registry_catalog(false));
    choose(&mut rt, "cline");
    let run = |rt: &mut Runtime<Window>, command| {
        rt.update(move |window, tx| assert!(window.run_settings_command(command, tx)));
        settled(rt);
    };
    run(&mut rt, SemanticCommandId::RegistryBrowserInstall);
    assert!(find(&rt, CONFIRM_KEY).is_some());
    run(&mut rt, SemanticCommandId::RegistryBrowserInstallCancel);
    assert!(find(&rt, CONFIRM_KEY).is_none());
    assert!(providers_requests(&asked(&mut replies)).is_empty());

    run(&mut rt, SemanticCommandId::RegistryBrowserInstall);
    run(&mut rt, SemanticCommandId::RegistryBrowserInstall);
    assert_eq!(installs(&providers_requests(&asked(&mut replies))).len(), 1);
}

#[test]
fn a_quarantined_update_asks_to_update_anyway() {
    let (mut rt, mut replies) = attached();
    let mut catalog = fixtures::registry_catalog(false);
    let cline = catalog
        .entries
        .iter_mut()
        .find(|entry| entry.id.as_str() == "cline")
        .unwrap();
    cline.installed_version = Some("3.1.0".to_owned());
    on_registry(&mut rt, &mut replies, catalog);
    choose(&mut rt, "cline");
    assert_eq!(text_of(&rt, INSTALL_KEY), "Update to v3.2.0");
    press(&mut rt, INSTALL_KEY);
    settled(&mut rt);
    assert!(text_of(&rt, CONFIRM_KEY).starts_with("Update it anyway?"));
    assert_eq!(text_of(&rt, CONFIRM_INSTALL_KEY), "Update anyway");
}

#[test]
fn a_channel_is_chosen_through_its_command_until_nothing_is_left_to_choose_it_for() {
    let (mut rt, mut replies) = attached();
    let mut catalog = fixtures::registry_catalog(false);
    let qwen = catalog
        .entries
        .iter_mut()
        .find(|entry| entry.id.as_str() == "qwen-code")
        .unwrap();
    qwen.available_channels = vec![AcpChannel::Binary, AcpChannel::Npx];
    on_registry(&mut rt, &mut replies, catalog);
    let choose_channel = |rt: &mut Runtime<Window>, channel| {
        rt.update(move |window, tx| {
            window.run_providers_command_on(
                SemanticCommandId::RegistryBrowserChannelChoose,
                ProvidersSubject::Channel(channel),
                tx,
            );
        });
        settled(rt);
    };
    choose(&mut rt, "kimi-code");
    choose_channel(&mut rt, AcpChannel::Npx);
    assert_eq!(text_of(&rt, INSTALL_KEY), "Install via npx");

    choose(&mut rt, "qwen-code");
    press(&mut rt, &channel_key(AcpChannel::Npx));
    choose_channel(&mut rt, AcpChannel::Npx);
    assert!(
        !rt.state
            .settings
            .providers
            .registry
            .channels
            .contains_key(&ProviderId::new("qwen-code")),
        "an entry up to date chooses no channel"
    );
}
