use shaman_protocol::{
    ForgeAdministration, ForgeAuthSource, ForgeErrorKind, ForgeHostConfig, ForgeHostDiagnostics,
    ForgeHostStatus, ForgeKind, ForgeSavedToken, ForgeStatus, ForgeStorageTier, ForgeTokenCheck,
    GhDiagnostics, Outlook, SessionTimestamp,
};

use super::*;

fn host(name: &str) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        status: ForgeHostStatus {
            kind: ForgeKind::GitHub,
            host: name.to_owned(),
            enabled: true,
            authenticated: false,
            viewer_login: None,
            rate_limited_until: None,
        },
        configured: false,
        // Shaman found it for itself, as it does github.com and a host gh
        // is signed in to.
        discovered: true,
        config: ForgeHostConfig::default(),
        auth_source: None,
        environment_variable: None,
        saved_token: None,
        problem: Some(ForgeErrorKind::NotConfigured),
    }
}

fn signed_in(name: &str, login: &str, source: ForgeAuthSource) -> ForgeHostDiagnostics {
    let mut diagnostics = host(name);
    diagnostics.status.authenticated = true;
    diagnostics.status.viewer_login = Some(login.to_owned());
    diagnostics.auth_source = Some(source);
    diagnostics.problem = None;
    diagnostics
}

fn custom(name: &str) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        configured: true,
        discovered: false,
        ..host(name)
    }
}

fn saved(mut diagnostics: ForgeHostDiagnostics, tier: ForgeStorageTier) -> ForgeHostDiagnostics {
    diagnostics.saved_token = Some(ForgeSavedToken {
        hint: "ghp_…6789".to_owned(),
        storage_tier: tier,
        login: diagnostics.status.viewer_login.clone(),
    });
    diagnostics
}

fn administration(hosts: Vec<ForgeHostDiagnostics>) -> ForgeAdministration {
    ForgeAdministration {
        hosts,
        gh: GhDiagnostics {
            installed: true,
            version: Some("2.81.0".to_owned()),
            upgrade_suggested: false,
        },
    }
}

/// A tab arrived on, whose read answered `hosts`.
fn read(hosts: Vec<ForgeHostDiagnostics>) -> IntegrationsSettings {
    let mut settings = IntegrationsSettings::default();
    settings.arrive();
    assert_eq!(settings.take_asks(), [ForgeAsk::Administration]);
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        hosts,
    )))));
    settings
}

fn names(settings: &IntegrationsSettings) -> Vec<String> {
    settings
        .entries()
        .into_iter()
        .map(|entry| match entry {
            IntegrationsEntry::Heading(heading) => format!("# {heading}"),
            IntegrationsEntry::Host(host) => host.host,
            IntegrationsEntry::AddHost => ADD_GITHUB_HOST.to_owned(),
        })
        .collect()
}

fn reading(settings: &IntegrationsSettings, name: &str) -> HostReading {
    settings
        .entries()
        .into_iter()
        .find_map(|entry| match entry {
            IntegrationsEntry::Host(host) if host.host == name => Some(*host),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{name} is listed"))
}

fn focus_host(settings: &mut IntegrationsSettings, name: &str) {
    assert!(settings.select(IntegrationsRow::Host(name.to_owned())));
    settings.open_selected();
}

fn answered_host(ask: ForgeAsk, diagnostics: ForgeHostDiagnostics) -> ForgeAnswer {
    host_answer(&ask, Ok(Box::new(diagnostics)))
}

/// The answer the runtime gives `ask`, which carries no token.
fn host_answer(
    ask: &ForgeAsk,
    result: Result<Box<ForgeHostDiagnostics>, ForgeFailure>,
) -> ForgeAnswer {
    let (host, act) = match ask {
        ForgeAsk::Recheck { host } => (host, HostAct::Recheck),
        ForgeAsk::PutHost { host, .. } => (host, HostAct::Put),
        ForgeAsk::SaveToken { host, .. } => (host, HostAct::SaveToken),
        other => panic!("{other:?} is answered with no host"),
    };
    ForgeAnswer::Host {
        host: host.clone(),
        act,
        result,
    }
}

fn check_answer(ask: &ForgeAsk, result: Result<ForgeTokenCheck, ForgeFailure>) -> ForgeAnswer {
    let ForgeAsk::CheckToken { host, check, .. } = ask else {
        panic!("{ask:?} checks no token");
    };
    ForgeAnswer::TokenChecked {
        host: host.clone(),
        check: *check,
        result,
    }
}

fn removed_answer(ask: &ForgeAsk, result: Result<(), ForgeFailure>) -> ForgeAnswer {
    let (host, removal) = match ask {
        ForgeAsk::RemoveHost { host } => (host, Removal::Host),
        ForgeAsk::RemoveToken { host } => (host, Removal::Token),
        other => panic!("{other:?} removes nothing"),
    };
    ForgeAnswer::Removed {
        host: host.clone(),
        removal,
        result,
    }
}

fn token_sheet(settings: &IntegrationsSettings) -> TokenSheet {
    match settings.sheet() {
        Some(IntegrationsSheet::Token(sheet)) => sheet.clone(),
        other => panic!("the token subview is open, not {other:?}"),
    }
}

#[test]
fn github_com_heads_the_hosts_whatever_order_they_are_read_in() {
    let settings = read(vec![
        custom("ghe.example.com"),
        host("acme.ghe.com"),
        host("github.com"),
    ]);
    assert_eq!(
        names(&settings),
        [
            "# GitHub hosts",
            "github.com",
            "acme.ghe.com",
            "ghe.example.com",
            "+ Add GitHub host…",
        ]
    );
    assert_eq!(
        settings.selection(),
        IntegrationsRow::Host("github.com".to_owned()),
        "focus starts on github.com"
    );
}

#[test]
fn github_com_is_listed_before_anything_is_read_and_reads_as_checking() {
    let mut settings = IntegrationsSettings::default();
    settings.arrive();
    assert!(settings.is_reading());
    assert_eq!(names(&settings)[1], "github.com");
    assert_eq!(
        reading(&settings, "github.com").standing,
        HostStanding::Checking
    );

    // Arriving again while the read is under way asks nothing more.
    settings.arrive();
    assert_eq!(settings.take_asks(), [ForgeAsk::Administration]);

    // A Server that left it out still lists it, unsigned.
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![custom("ghe.example.com")],
    )))));
    assert_eq!(names(&settings)[1..3], ["github.com", "ghe.example.com"]);
    assert_eq!(
        reading(&settings, "github.com").standing,
        HostStanding::NotSignedIn
    );
}

#[test]
fn a_failed_read_says_why_and_arriving_again_reads_again() {
    let mut settings = IntegrationsSettings::default();
    settings.arrive();
    settings.take_asks();
    settings.take_answer(ForgeAnswer::Administration(Err(ForgeFailure::new(
        None,
        "the server did not answer",
    ))));
    assert_eq!(
        settings.read_failure().as_deref(),
        Some("Couldn't read GitHub hosts: the server did not answer")
    );
    settings.arrive();
    assert_eq!(settings.take_asks(), [ForgeAsk::Administration]);
}

#[test]
fn selection_walks_the_hosts_and_the_add_row_wrapping_at_either_end() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    settings.select_next();
    assert_eq!(
        settings.selection(),
        IntegrationsRow::Host("ghe.example.com".to_owned())
    );
    settings.select_next();
    assert_eq!(settings.selection(), IntegrationsRow::AddHost);
    assert_eq!(settings.selected_host(), None);
    settings.select_next();
    assert_eq!(
        settings.selection(),
        IntegrationsRow::Host("github.com".to_owned())
    );
    settings.select_previous();
    assert_eq!(settings.selection(), IntegrationsRow::AddHost);
    assert!(!settings.select(IntegrationsRow::Host("elsewhere.example".to_owned())));
}

#[test]
fn a_host_steps_in_onto_its_items_and_only_a_custom_host_offers_removal() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    assert_eq!(settings.level(), IntegrationsLevel::Hosts);
    settings.open_selected();
    assert_eq!(settings.level(), IntegrationsLevel::Host);
    let items = |settings: &IntegrationsSettings| {
        settings
            .items()
            .into_iter()
            .map(|item| item.item)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        items(&settings),
        [
            HostItem::Enabled,
            HostItem::Recheck,
            HostItem::Token,
            HostItem::PreferredUser,
            HostItem::SshAliases,
        ]
    );
    assert_eq!(settings.focused_item(), Some(HostItem::Enabled));
    settings.leave_host();
    assert_eq!(settings.level(), IntegrationsLevel::Hosts);

    focus_host(&mut settings, "ghe.example.com");
    assert_eq!(items(&settings).last(), Some(&HostItem::RemoveHost));
    settings.item_previous();
    assert_eq!(settings.focused_item(), Some(HostItem::RemoveHost));
    settings.item_next();
    assert_eq!(settings.focused_item(), Some(HostItem::Enabled));
}

#[test]
fn the_items_read_as_the_host_stands() {
    let mut diagnostics = saved(
        signed_in("github.com", "octocat", ForgeAuthSource::Settings),
        ForgeStorageTier::Keychain,
    );
    diagnostics.config = ForgeHostConfig {
        enabled: true,
        preferred_user: Some("octocat".to_owned()),
        ssh_aliases: vec!["gh-work".to_owned(), "gh-home".to_owned()],
    };
    let mut settings = read(vec![diagnostics]);
    settings.open_selected();
    let values = settings
        .items()
        .into_iter()
        .map(|item| (item.label, item.value))
        .collect::<Vec<_>>();
    assert_eq!(
        values,
        [
            ("Enabled", Some(ItemValue::Held("on".to_owned()))),
            ("Re-check", None),
            (
                "Replace token…",
                Some(ItemValue::Held("ghp_…6789".to_owned()))
            ),
            (
                "Preferred gh user",
                Some(ItemValue::Held("octocat".to_owned()))
            ),
            (
                "SSH aliases",
                Some(ItemValue::Held("gh-work, gh-home".to_owned()))
            ),
        ]
    );
    let host = settings.selected_host().unwrap();
    assert_eq!(host.identity.as_deref(), Some("@octocat"));
    assert_eq!(host.standing, HostStanding::SignedIn);

    let settings = read(vec![host_named_unsigned()]);
    let values = settings.items();
    assert_eq!(values[2].label, "Set token…");
    assert_eq!(values[3].value, Some(ItemValue::Unset(NO_PREFERRED_USER)));
    assert_eq!(values[4].value, Some(ItemValue::Empty));
}

fn host_named_unsigned() -> ForgeHostDiagnostics {
    host("github.com")
}

#[test]
fn every_auth_source_has_its_badge() {
    let mut environment = signed_in("acme.ghe.com", "me", ForgeAuthSource::Environment);
    environment.environment_variable = Some("GITHUB_TOKEN".to_owned());
    let settings = read(vec![
        saved(
            signed_in("github.com", "octocat", ForgeAuthSource::Settings),
            ForgeStorageTier::Keychain,
        ),
        saved(
            signed_in("ghe.example.com", "corp", ForgeAuthSource::Settings),
            ForgeStorageTier::PrivateFile,
        ),
        environment,
        signed_in("gh.example.org", "cli", ForgeAuthSource::GhCli),
        host("none.example.org"),
    ]);
    let badge = |name| reading(&settings, name).auth.label();
    assert_eq!(
        badge("github.com"),
        format!("Settings token ({CREDENTIAL_STORE})")
    );
    assert_eq!(badge("ghe.example.com"), "Settings token (Private file)");
    assert_eq!(badge("acme.ghe.com"), "Environment (GITHUB_TOKEN)");
    assert_eq!(badge("gh.example.org"), "gh CLI");
    assert_eq!(badge("none.example.org"), "Not signed in");
    assert_eq!(
        AuthBadge::Environment(Some("GH_TOKEN".to_owned())).label(),
        "Environment (GH_TOKEN)"
    );
}

#[test]
fn each_standing_reads_and_takes_its_role() {
    let mut off = signed_in("off.example.com", "me", ForgeAuthSource::GhCli);
    off.status.enabled = false;
    let mut limited = signed_in("limited.example.com", "me", ForgeAuthSource::GhCli);
    limited.status.rate_limited_until = Some(SessionTimestamp(5));
    let mut trouble = signed_in("trouble.example.com", "me", ForgeAuthSource::GhCli);
    trouble.problem = Some(ForgeErrorKind::UpstreamUnavailable);
    let settings = read(vec![
        signed_in("github.com", "me", ForgeAuthSource::GhCli),
        off,
        limited,
        trouble,
        host("unsigned.example.com"),
    ]);
    for (name, standing, role) in [
        (
            "github.com",
            HostStanding::SignedIn,
            Some(StatusRole::Success),
        ),
        ("off.example.com", HostStanding::Off, None),
        (
            "limited.example.com",
            HostStanding::RateLimited,
            Some(StatusRole::Warning),
        ),
        (
            "trouble.example.com",
            HostStanding::Trouble,
            Some(StatusRole::Error),
        ),
        (
            "unsigned.example.com",
            HostStanding::NotSignedIn,
            Some(StatusRole::Warning),
        ),
    ] {
        let host = reading(&settings, name);
        assert_eq!(host.standing, standing, "{name}");
        assert_eq!(host.standing.role(), role, "{name}");
    }
    assert_eq!(
        reading(&settings, "trouble.example.com").problem.as_deref(),
        Some("GitHub at trouble.example.com isn't answering — try again shortly")
    );
    assert_eq!(
        reading(&settings, "unsigned.example.com")
            .problem
            .as_deref(),
        Some("GitHub at unsigned.example.com isn't signed in on this machine")
    );
}

#[test]
fn an_old_gh_is_hinted_at_quietly_and_a_current_one_not() {
    let mut settings = read(vec![host("github.com")]);
    assert_eq!(settings.gh_hint(), None);
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(
        ForgeAdministration {
            hosts: vec![host("github.com")],
            gh: GhDiagnostics {
                installed: true,
                version: Some("2.40.1".to_owned()),
                upgrade_suggested: true,
            },
        },
    ))));
    assert_eq!(
        settings.gh_hint().as_deref(),
        Some(
            "gh 2.40.1 can't list every host it's signed in to — update gh to 2.81.0 or later so \
             Shaman finds them all"
        )
    );
}

#[test]
fn toggling_a_host_puts_its_config_with_enablement_flipped() {
    let mut diagnostics = custom("ghe.example.com");
    diagnostics.config.preferred_user = Some("corp".to_owned());
    let mut settings = read(vec![host("github.com"), diagnostics.clone()]);
    focus_host(&mut settings, "ghe.example.com");
    assert_eq!(settings.activate_item(), Activated::Nothing);
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: ForgeHostConfig {
                enabled: false,
                preferred_user: Some("corp".to_owned()),
                ssh_aliases: Vec::new(),
            },
        }]
    );
    assert_eq!(
        reading(&settings, "ghe.example.com").busy,
        Some(HostBusy::Saving)
    );
    // A second toggle waits on the first.
    settings.activate_item();
    assert!(settings.take_asks().is_empty());

    diagnostics.status.enabled = false;
    diagnostics.config.enabled = false;
    settings.take_answer(answered_host(asked[0].clone(), diagnostics));
    let host = reading(&settings, "ghe.example.com");
    assert_eq!(host.busy, None);
    assert_eq!(host.standing, HostStanding::Off);
    assert_eq!(
        settings.items()[0].value.as_ref().map(ItemValue::words),
        Some("off")
    );
}

#[test]
fn a_failed_change_is_said_in_the_pane() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.activate_item();
    let asked = settings.take_asks().remove(0);
    settings.take_answer(host_answer(
        &asked,
        Err(ForgeFailure::new(None, "the settings could not be written")),
    ));
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Couldn't change github.com: the settings could not be written")
    );
    assert_eq!(reading(&settings, "github.com").busy, None);
}

#[test]
fn a_recheck_reads_as_checking_until_answered() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.item_next();
    assert_eq!(settings.focused_item(), Some(HostItem::Recheck));
    settings.activate_item();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::Recheck {
            host: "github.com".to_owned()
        }]
    );
    assert_eq!(
        reading(&settings, "github.com").standing,
        HostStanding::Checking
    );
    assert_eq!(
        settings.items()[1].value.as_ref().map(ItemValue::words),
        Some("Checking…")
    );
    // A re-check under way is not asked again.
    settings.recheck("github.com");
    assert!(settings.take_asks().is_empty());

    settings.take_answer(answered_host(
        asked[0].clone(),
        signed_in("github.com", "octocat", ForgeAuthSource::GhCli),
    ));
    let host = reading(&settings, "github.com");
    assert_eq!(host.standing, HostStanding::SignedIn);
    assert_eq!(host.auth, AuthBadge::GhCli);
}

#[test]
fn the_token_subview_masks_the_token_and_checks_it_live_before_saving() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    assert!(settings.focus_item(HostItem::Token));
    settings.activate_item();
    assert_eq!(settings.level(), IntegrationsLevel::Sheet);
    assert_eq!(
        settings.sheet().unwrap().breadcrumb(),
        "← Integrations / github.com / Personal access token"
    );

    // Enter on nothing typed checks nothing.
    settings.submit();
    assert!(settings.take_asks().is_empty());

    settings.insert("ghp_secret\n");
    let sheet = token_sheet(&settings);
    assert_eq!(sheet.draft.masked(), "••••••••••");
    assert_eq!(sheet.submit_label(), "check");
    assert!(!format!("{sheet:?}").contains("ghp_secret"));

    settings.submit();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::CheckToken {
            host: "github.com".to_owned(),
            token: TokenText::new("ghp_secret"),
            check: 1,
        }]
    );
    assert!(!format!("{asked:?}").contains("ghp_secret"));
    assert_eq!(
        token_sheet(&settings).check,
        TokenCheck::Checking { check: 1 }
    );
    settings.take_answer(check_answer(
        &asked[0].clone(),
        Ok(ForgeTokenCheck {
            login: "octocat".to_owned(),
        }),
    ));
    let sheet = token_sheet(&settings);
    assert_eq!(
        sheet.check,
        TokenCheck::Valid {
            login: "octocat".to_owned()
        }
    );
    assert_eq!(sheet.submit_label(), "save");

    settings.submit();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::SaveToken {
            host: "github.com".to_owned(),
            token: TokenText::new("ghp_secret"),
        }]
    );
    assert!(token_sheet(&settings).saving);
    settings.take_answer(answered_host(
        asked[0].clone(),
        saved(
            signed_in("github.com", "octocat", ForgeAuthSource::Settings),
            ForgeStorageTier::PrivateFile,
        ),
    ));
    assert_eq!(
        settings.sheet(),
        None,
        "the subview closes, the token with it"
    );
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Saved a token for github.com — signed in as @octocat")
    );
    assert_eq!(
        reading(&settings, "github.com").auth.label(),
        "Settings token (Private file)"
    );
}

#[test]
fn typing_over_a_checked_token_checks_again_and_a_stale_check_is_ignored() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.insert("ghp_first");
    settings.submit();
    let first = settings.take_asks().remove(0);
    settings.insert("x");
    assert_eq!(token_sheet(&settings).check, TokenCheck::Unchecked);
    settings.take_answer(check_answer(
        &first,
        Ok(ForgeTokenCheck {
            login: "octocat".to_owned(),
        }),
    ));
    assert_eq!(
        token_sheet(&settings).check,
        TokenCheck::Unchecked,
        "a check of the token as it was says nothing of it now"
    );
    settings.delete_backward();
    assert_eq!(token_sheet(&settings).draft, TokenText::new("ghp_first"));
}

#[test]
fn a_refused_token_says_so_plainly_and_is_never_saved() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.insert("ghp_revoked");
    settings.submit();
    let asked = settings.take_asks().remove(0);
    settings.take_answer(check_answer(
        &asked,
        Err(ForgeFailure::new(
            Some(ForgeErrorKind::Unauthenticated),
            "Bad credentials",
        )),
    ));
    assert_eq!(
        token_sheet(&settings).check,
        TokenCheck::Invalid {
            message: "github.com didn't accept this token — check it was copied whole and hasn't \
                      expired"
                .to_owned()
        }
    );
    // Enter checks it again rather than saving what was refused.
    settings.submit();
    assert!(matches!(
        settings.take_asks().as_slice(),
        [ForgeAsk::CheckToken { .. }]
    ));
}

#[test]
fn a_saved_token_is_removed_from_the_subview_once_confirmed() {
    let mut settings = read(vec![saved(
        signed_in("github.com", "octocat", ForgeAuthSource::Settings),
        ForgeStorageTier::Keychain,
    )]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    assert!(settings.offers_token_removal());
    settings.sheet_focus_next();
    assert_eq!(token_sheet(&settings).focus, TokenFocus::Remove);
    // Typing lands nowhere while removal is focused.
    settings.insert("x");
    assert!(token_sheet(&settings).draft.is_empty());

    settings.submit();
    assert!(token_sheet(&settings).remove_armed);
    assert!(
        settings.take_asks().is_empty(),
        "asked once, nothing is done"
    );
    settings.submit();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::RemoveToken {
            host: "github.com".to_owned()
        }]
    );
    assert!(token_sheet(&settings).removing);
    settings.take_answer(removed_answer(&asked[0].clone(), Ok(())));
    assert_eq!(settings.sheet(), None);
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Removed the saved token for github.com")
    );
    assert_eq!(
        settings.take_asks(),
        [ForgeAsk::Administration],
        "what the sign-in falls back to is read afresh"
    );
}

#[test]
fn moving_off_removal_takes_back_its_confirmation_and_no_token_offers_none() {
    let mut settings = read(vec![saved(
        signed_in("github.com", "octocat", ForgeAuthSource::Settings),
        ForgeStorageTier::Keychain,
    )]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.sheet_focus_next();
    settings.submit();
    settings.sheet_focus_next();
    let sheet = token_sheet(&settings);
    assert_eq!(sheet.focus, TokenFocus::Input);
    assert!(!sheet.remove_armed);

    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    assert!(!settings.offers_token_removal());
    settings.sheet_focus_next();
    assert_eq!(token_sheet(&settings).focus, TokenFocus::Input);
}

#[test]
fn adding_a_host_judges_the_name_as_typed_and_selects_it_once_added() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    settings.select(IntegrationsRow::AddHost);
    settings.open_selected();
    assert_eq!(
        settings.sheet().unwrap().breadcrumb(),
        "← Integrations / Add GitHub host"
    );
    let refusal = |settings: &IntegrationsSettings| match settings.sheet() {
        Some(IntegrationsSheet::AddHost(sheet)) => sheet.refusal.clone(),
        other => panic!("{other:?}"),
    };
    settings.insert("https://");
    assert_eq!(
        refusal(&settings).as_deref(),
        Some("Enter a host name, like ghe.example.com, with no scheme or path")
    );
    settings.submit();
    assert!(settings.take_asks().is_empty());
    for _ in 0.."https://".len() {
        settings.delete_backward();
    }
    assert_eq!(refusal(&settings), None);
    settings.insert("GHE.example.com");
    assert_eq!(
        refusal(&settings).as_deref(),
        Some("ghe.example.com is already listed")
    );
    for _ in 0.."GHE.example.com".len() {
        settings.delete_backward();
    }
    settings.insert("github.com");
    assert_eq!(
        refusal(&settings).as_deref(),
        Some("github.com is already listed")
    );
    for _ in 0.."github.com".len() {
        settings.delete_backward();
    }

    settings.insert("Corp.Example:8443");
    assert_eq!(refusal(&settings), None);
    settings.submit();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::PutHost {
            host: "corp.example:8443".to_owned(),
            config: ForgeHostConfig::default(),
        }]
    );
    settings.take_answer(answered_host(asked[0].clone(), custom("corp.example:8443")));
    assert_eq!(settings.sheet(), None);
    assert_eq!(
        settings.selection(),
        IntegrationsRow::Host("corp.example:8443".to_owned())
    );
    assert_eq!(settings.level(), IntegrationsLevel::Host);
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Added corp.example:8443")
    );
}

#[test]
fn a_host_the_server_refuses_to_add_says_why() {
    let mut settings = read(vec![host("github.com")]);
    settings.select(IntegrationsRow::AddHost);
    settings.open_selected();
    settings.insert("corp.example");
    settings.submit();
    let asked = settings.take_asks().remove(0);
    settings.take_answer(host_answer(
        &asked,
        Err(ForgeFailure::new(None, "the settings could not be written")),
    ));
    match settings.sheet() {
        Some(IntegrationsSheet::AddHost(sheet)) => {
            assert_eq!(sheet.adding, None);
            assert_eq!(
                sheet.failure.as_deref(),
                Some("Couldn't add corp.example: the settings could not be written")
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn removing_a_custom_host_asks_twice_more_before_it_is_done() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    assert!(settings.focus_item(HostItem::RemoveHost));
    let confirming = |settings: &IntegrationsSettings| {
        settings
            .items()
            .into_iter()
            .find(|item| item.item == HostItem::RemoveHost)
            .and_then(|item| item.confirming)
    };
    assert_eq!(confirming(&settings), None);
    settings.activate_item();
    assert_eq!(
        confirming(&settings).as_deref(),
        Some("Remove ghe.example.com? Press again to confirm")
    );
    settings.activate_item();
    assert_eq!(
        confirming(&settings).as_deref(),
        Some(
            "This forgets ghe.example.com's settings and its saved token. Press once more to \
             remove it"
        )
    );
    assert!(settings.take_asks().is_empty(), "nothing is removed yet");
    settings.activate_item();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::RemoveHost {
            host: "ghe.example.com".to_owned()
        }]
    );
    assert_eq!(
        settings.items()[5].value.as_ref().map(ItemValue::words),
        Some("Removing…")
    );
    settings.take_answer(removed_answer(&asked[0].clone(), Ok(())));
    assert_eq!(names(&settings)[1..], ["github.com", "+ Add GitHub host…"]);
    assert_eq!(
        settings.selection(),
        IntegrationsRow::Host("github.com".to_owned())
    );
    assert_eq!(settings.level(), IntegrationsLevel::Hosts);
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Removed ghe.example.com")
    );
    assert_eq!(settings.take_asks(), [ForgeAsk::Administration]);
}

#[test]
fn moving_away_takes_back_a_removal_asked_but_not_confirmed() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::RemoveHost);
    settings.activate_item();
    settings.activate_item();
    settings.item_previous();
    settings.item_next();
    settings.activate_item();
    assert!(settings.take_asks().is_empty(), "asked afresh, once");
    assert!(settings.disarm());
    assert!(!settings.disarm());

    // github.com and a host Shaman found itself are never removed.
    let mut settings = read(vec![host("github.com"), host("acme.ghe.com")]);
    settings.remove_host("github.com");
    settings.remove_host("acme.ghe.com");
    settings.remove_host("github.com");
    settings.remove_host("github.com");
    assert!(settings.take_asks().is_empty());
}

#[test]
fn the_preferred_user_is_edited_in_a_subview_and_cleared_by_emptying_it() {
    let mut diagnostics = host("github.com");
    diagnostics.config.preferred_user = Some("octocat".to_owned());
    diagnostics.config.ssh_aliases = vec!["gh-work".to_owned()];
    let mut settings = read(vec![diagnostics]);
    settings.open_selected();
    settings.focus_item(HostItem::PreferredUser);
    settings.activate_item();
    assert_eq!(
        settings.sheet().unwrap().breadcrumb(),
        "← Integrations / github.com / Preferred gh user"
    );
    for _ in 0.."octocat".len() {
        settings.delete_backward();
    }
    settings.insert("  hubot ");
    settings.submit();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::PutHost {
            host: "github.com".to_owned(),
            config: ForgeHostConfig {
                enabled: true,
                preferred_user: Some("hubot".to_owned()),
                ssh_aliases: vec!["gh-work".to_owned()],
            },
        }]
    );
    let mut hubot = host("github.com");
    hubot.config.preferred_user = Some("hubot".to_owned());
    hubot.config.ssh_aliases = vec!["gh-work".to_owned()];
    settings.take_answer(answered_host(asked[0].clone(), hubot));
    assert_eq!(settings.sheet(), None, "a saved edit closes its subview");

    settings.activate_item();
    for _ in 0.."hubot".len() {
        settings.delete_backward();
    }
    settings.submit();
    let asked = settings.take_asks();
    assert!(matches!(
        asked.as_slice(),
        [ForgeAsk::PutHost {
            config: ForgeHostConfig {
                preferred_user: None,
                ..
            },
            ..
        }]
    ));
    settings.take_answer(answered_host(asked[0].clone(), host("github.com")));
    assert_eq!(settings.sheet(), None, "a saved edit closes its subview");
}

#[test]
fn ssh_aliases_are_judged_entry_by_entry_and_saved_whole() {
    let mut diagnostics = custom("ghe.example.com");
    diagnostics.config.ssh_aliases = vec!["corp".to_owned()];
    let mut settings = read(vec![host("github.com"), diagnostics]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::SshAliases);
    assert_eq!(
        settings.activate_item(),
        Activated::EditSshAliases(vec!["corp".to_owned()])
    );
    assert_eq!(
        settings.sheet().unwrap().breadcrumb(),
        "← Integrations / ghe.example.com / SSH aliases"
    );

    let entries = |list: &[&str]| {
        list.iter()
            .map(|entry| (*entry).to_owned())
            .collect::<Vec<_>>()
    };
    let Err(AliasesRefused::Entry(refused)) =
        settings.save_ssh_aliases(&entries(&["corp", "git@corp", ""]))
    else {
        panic!("the entry is refused");
    };
    assert_eq!(refused.index, 1);
    assert!(
        refused.reason.contains("isn't an SSH alias"),
        "{}",
        refused.reason
    );
    assert!(settings.take_asks().is_empty());
    let Err(AliasesRefused::Entry(refused)) = settings.save_ssh_aliases(&entries(&["corp:22"]))
    else {
        panic!("the entry is refused");
    };
    assert_eq!(refused.index, 0);

    settings
        .save_ssh_aliases(&entries(&["Corp", "", "gh-work", "corp"]))
        .unwrap();
    let asked = settings.take_asks();
    assert_eq!(
        asked,
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: ForgeHostConfig {
                enabled: true,
                preferred_user: None,
                ssh_aliases: vec!["corp".to_owned(), "gh-work".to_owned()],
            },
        }]
    );
    settings.take_answer(host_answer(
        &asked[0].clone(),
        Err(ForgeFailure::new(None, "refused")),
    ));
    match settings.sheet() {
        Some(IntegrationsSheet::SshAliases(sheet)) => {
            assert!(!sheet.saving);
            assert_eq!(sheet.refusal, None, "no entry was refused");
            assert_eq!(sheet.failure.as_deref(), Some("Couldn't save: refused"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn leaving_the_tab_drops_a_token_typed_and_never_sent() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.insert("ghp_unsent");
    settings.leave();
    assert_eq!(settings.sheet(), None);
    assert_eq!(settings.level(), IntegrationsLevel::Hosts);
    assert!(!format!("{settings:?}").contains("ghp_unsent"));
}

#[test]
fn a_remote_s_standing_is_read_once_at_a_time_and_says_what_is_wrong() {
    let studio = Outlook::Remote("studio".to_owned());
    let mut settings = IntegrationsSettings::default();
    settings.read_status(studio.clone());
    settings.read_status(studio.clone());
    assert_eq!(
        settings.take_asks(),
        [ForgeAsk::Status {
            origin: studio.clone()
        }]
    );
    assert_eq!(settings.status(&studio), Some(&RemoteForgeStatus::Reading));
    let standing = |name: &str, enabled, authenticated, until| ForgeHostStatus {
        kind: ForgeKind::GitHub,
        host: name.to_owned(),
        enabled,
        authenticated,
        viewer_login: None,
        rate_limited_until: until,
    };
    settings.take_answer(ForgeAnswer::Status {
        origin: studio.clone(),
        result: Ok(ForgeStatus {
            hosts: vec![
                standing("github.com", true, true, None),
                standing("off.example.com", false, true, None),
                standing("unsigned.example.com", true, false, None),
                standing(
                    "limited.example.com",
                    true,
                    true,
                    Some(SessionTimestamp(100)),
                ),
            ],
        }),
    });
    let now = SessionTimestamp(50);
    assert_eq!(settings.status_problem(&studio, "github.com", now), None);
    assert_eq!(
        settings.status_problem(&studio, "off.example.com", now),
        Some(ForgeErrorKind::HostDisabled)
    );
    assert_eq!(
        settings.status_problem(&studio, "unsigned.example.com", now),
        Some(ForgeErrorKind::NotConfigured)
    );
    assert_eq!(
        settings.status_problem(&studio, "limited.example.com", now),
        Some(ForgeErrorKind::RateLimited {
            retry_at: Some(SessionTimestamp(100)),
            secondary: false,
        })
    );
    assert_eq!(
        settings.status_problem(&studio, "limited.example.com", SessionTimestamp(100)),
        None,
        "a pause past is over"
    );
    assert_eq!(
        settings.status_problem(&studio, "unknown.example.com", now),
        Some(ForgeErrorKind::NotConfigured)
    );
    assert_eq!(
        settings.status_problem(&Outlook::Remote("lab".to_owned()), "github.com", now),
        None,
        "nothing read of a Remote says nothing of it"
    );

    settings.take_answer(ForgeAnswer::Status {
        origin: studio.clone(),
        result: Err(ForgeFailure::new(None, "studio did not answer")),
    });
    assert!(matches!(
        settings.status(&studio),
        Some(RemoteForgeStatus::Failed(_))
    ));
}

#[test]
fn a_rate_limited_failure_is_worded_with_its_countdown() {
    let mut settings = read(vec![host("github.com")]);
    settings.tick(SessionTimestamp(1_000));
    let failure = ForgeFailure::new(
        Some(ForgeErrorKind::RateLimited {
            retry_at: Some(SessionTimestamp(1_000 + 3 * 60_000)),
            secondary: false,
        }),
        "rate limited",
    );
    assert_eq!(
        failure.words(None, SessionTimestamp(1_000)),
        "GitHub rate limit reached — resuming in 3m"
    );
    settings.open_selected();
    settings.item_next();
    settings.activate_item();
    let asked = settings.take_asks().remove(0);
    settings.take_answer(host_answer(&asked, Err(failure)));
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Couldn't re-check github.com: GitHub rate limit reached — resuming in 3m")
    );
}

/// Everything the tab says reads as ordinary English: no capitalised
/// domain term mid-sentence.
#[test]
fn the_tab_s_words_are_sentence_case() {
    let mut texts = vec![
        GITHUB_HOSTS_HEADING.to_owned(),
        ADD_GITHUB_HOST.to_owned(),
        PERSONAL_ACCESS_TOKEN.to_owned(),
        TOKEN_SCOPES.to_owned(),
        NO_PREFERRED_USER.to_owned(),
        ADD_GITHUB_HOST_TITLE.to_owned(),
        ADD_GITHUB_HOST_ABOUT.to_owned(),
        PREFERRED_GH_USER_ABOUT.to_owned(),
        // `Host` here is the SSH config's own keyword.
        SSH_ALIASES_ABOUT.replace("Host entries", "entries"),
    ];
    for standing in [
        HostStanding::Checking,
        HostStanding::SignedIn,
        HostStanding::RateLimited,
        HostStanding::NotSignedIn,
        HostStanding::Off,
        HostStanding::Trouble,
    ] {
        texts.push(standing.label().to_owned());
    }
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    texts.extend(
        settings
            .items()
            .into_iter()
            .map(|item| item.label.to_owned()),
    );
    for text in texts {
        for term in [
            " Session",
            " Workspace",
            " Remote",
            " Forge",
            " Host",
            " Identity",
            " Server",
            " Token",
            " Settings",
        ] {
            assert!(!text.contains(term), "{term:?} in {text:?}");
        }
    }
}

#[test]
fn nothing_a_host_is_configured_by_changes_before_the_server_says_how_it_is() {
    // Ahead of any answer, and after a failed read, github.com is listed
    // with nothing read of it: toggling it would put a default
    // configuration over the one the Server keeps.
    let mut settings = IntegrationsSettings::default();
    settings.arrive();
    settings.take_asks();
    settings.take_answer(ForgeAnswer::Administration(Err(ForgeFailure::new(
        None,
        "unreachable",
    ))));
    let github = reading(&settings, "github.com");
    assert!(!github.read);
    assert!(!github.custom);
    settings.open_selected();
    let items = settings
        .items()
        .into_iter()
        .map(|item| item.item)
        .collect::<Vec<_>>();
    assert_eq!(items, [HostItem::Recheck, HostItem::Token]);
    settings.toggle_enabled("github.com");
    assert!(!settings.focus_item(HostItem::Enabled));
    assert!(!settings.focus_item(HostItem::PreferredUser));
    assert!(!settings.focus_item(HostItem::SshAliases));
    assert!(settings.take_asks().is_empty(), "no configuration is put");

    // A re-check reads it without writing anything.
    settings.recheck("github.com");
    assert_eq!(
        settings.take_asks(),
        [ForgeAsk::Recheck {
            host: "github.com".to_owned()
        }]
    );
}

#[test]
fn only_the_answer_to_the_host_being_added_closes_its_subview() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    settings.toggle_enabled("ghe.example.com");
    let toggled = settings.take_asks().remove(0);
    settings.select(IntegrationsRow::AddHost);
    settings.open_selected();
    settings.insert("corp.example");
    settings.submit();
    let added = settings.take_asks().remove(0);

    let mut off = custom("ghe.example.com");
    off.status.enabled = false;
    settings.take_answer(answered_host(toggled, off));
    assert!(
        matches!(settings.sheet(), Some(IntegrationsSheet::AddHost(_))),
        "the toggle's answer is not the addition's"
    );
    assert_eq!(settings.notice(), None);
    assert_eq!(
        reading(&settings, "ghe.example.com").standing,
        HostStanding::Off
    );

    settings.take_answer(answered_host(added, custom("corp.example")));
    assert_eq!(settings.sheet(), None);
    assert_eq!(
        settings.notice().map(|notice| notice.text.as_str()),
        Some("Added corp.example")
    );
}

#[test]
fn a_host_gone_before_its_edit_is_saved_leaves_nothing_saving() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::PreferredUser);
    settings.activate_item();
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![host("github.com")],
    )))));
    settings.insert("corp");
    settings.submit();
    assert!(settings.take_asks().is_empty());
    match settings.sheet() {
        Some(IntegrationsSheet::PreferredUser(sheet)) => assert!(!sheet.saving),
        other => panic!("{other:?}"),
    }

    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::SshAliases);
    settings.activate_item();
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![host("github.com")],
    )))));
    assert!(matches!(
        settings.save_ssh_aliases(&["corp".to_owned()]),
        Err(AliasesRefused::Unsaved(_))
    ));
    assert!(settings.take_asks().is_empty());
    match settings.sheet() {
        Some(IntegrationsSheet::SshAliases(sheet)) => assert!(!sheet.saving),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_host_shaman_finds_for_itself_is_never_removed_however_configured() {
    let mut found = signed_in("acme.ghe.com", "me", ForgeAuthSource::GhCli);
    found.configured = true;
    found.config.preferred_user = Some("me".to_owned());
    let mut settings = read(vec![host("github.com"), found]);
    focus_host(&mut settings, "acme.ghe.com");
    assert!(!reading(&settings, "acme.ghe.com").custom);
    assert!(!settings.focus_item(HostItem::RemoveHost));
    for _ in 0..3 {
        settings.remove_host("acme.ghe.com");
    }
    assert!(settings.take_asks().is_empty());
}

#[test]
fn a_rate_limit_counts_down_as_the_model_is_told_the_time() {
    let start = 1_000_000;
    let mut limited = signed_in("github.com", "octocat", ForgeAuthSource::GhCli);
    limited.problem = Some(ForgeErrorKind::RateLimited {
        retry_at: Some(SessionTimestamp(start + 4 * 60_000)),
        secondary: false,
    });
    let mut settings = read(vec![limited, host("acme.ghe.com")]);
    settings.tick(SessionTimestamp(start));
    assert_eq!(
        reading(&settings, "github.com").problem.as_deref(),
        Some("GitHub rate limit reached — resuming in 4m")
    );
    // It next reads differently once a whole minute has gone.
    assert_eq!(
        settings.countdown_changes_at(),
        Some(SessionTimestamp(start + 60_000))
    );
    settings.tick(SessionTimestamp(start + 3 * 60_000));
    assert_eq!(
        reading(&settings, "github.com").problem.as_deref(),
        Some("GitHub rate limit reached — resuming in 1m")
    );
    // With a minute left, at the second it reads "59s", then each second.
    assert_eq!(
        settings.countdown_changes_at(),
        Some(SessionTimestamp(start + 3 * 60_000 + 1_000))
    );
    settings.tick(SessionTimestamp(start + 3 * 60_000 + 1_500));
    assert_eq!(
        settings.countdown_changes_at(),
        Some(SessionTimestamp(start + 3 * 60_000 + 2_000))
    );
    settings.tick(SessionTimestamp(start + 5 * 60_000));
    assert_eq!(settings.countdown_changes_at(), None, "nothing is left");

    // Only the focused host's countdown is shown, and not behind a subview.
    settings.tick(SessionTimestamp(start));
    settings.select(IntegrationsRow::Host("acme.ghe.com".to_owned()));
    assert_eq!(settings.countdown_changes_at(), None);
    settings.select(IntegrationsRow::Host("github.com".to_owned()));
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    assert_eq!(settings.countdown_changes_at(), None);
}

#[test]
fn a_countdown_changes_when_its_words_do() {
    let mut limited = signed_in("github.com", "octocat", ForgeAuthSource::GhCli);
    let retry_at = 10_000_000;
    limited.problem = Some(ForgeErrorKind::RateLimited {
        retry_at: Some(SessionTimestamp(retry_at)),
        secondary: true,
    });
    let mut settings = read(vec![limited]);
    for left in [
        65 * 60_000,
        4 * 60_000 + 1,
        60_001,
        60_000,
        59_500,
        1_000,
        1,
    ] {
        let now = retry_at - left;
        settings.tick(SessionTimestamp(now));
        let before = reading(&settings, "github.com").problem;
        let changes_at = settings.countdown_changes_at().expect("a countdown").0;
        assert!(changes_at > now, "{left}");
        settings.tick(SessionTimestamp(changes_at - 1));
        assert_eq!(reading(&settings, "github.com").problem, before, "{left}");
        settings.tick(SessionTimestamp(changes_at));
        assert_ne!(reading(&settings, "github.com").problem, before, "{left}");
    }
}

#[test]
fn no_answer_carries_a_token() {
    let mut settings = read(vec![host("github.com")]);
    settings.open_selected();
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.insert("ghp_never_echoed");
    settings.submit();
    let asked = settings.take_asks().remove(0);
    let answer = check_answer(
        &asked,
        Ok(ForgeTokenCheck {
            login: "octocat".to_owned(),
        }),
    );
    assert!(!format!("{answer:?}").contains("ghp_never_echoed"));
    assert!(!format!("{asked:?}").contains("ghp_never_echoed"));
}

#[test]
fn a_change_waits_on_one_to_the_same_host_and_is_made_from_its_answer() {
    let mut diagnostics = custom("ghe.example.com");
    diagnostics.config.ssh_aliases = vec!["corp".to_owned()];
    let mut settings = read(vec![host("github.com"), diagnostics.clone()]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::PreferredUser);
    settings.activate_item();
    // Turned off from the list while the subview stands, which is not
    // answered yet.
    settings.toggle_enabled("ghe.example.com");
    let toggled = settings.take_asks().remove(0);

    settings.insert("corp-me");
    settings.submit();
    assert!(
        settings.take_asks().is_empty(),
        "a save made from the configuration before the toggle would undo it"
    );
    let sheet = |settings: &IntegrationsSettings| match settings.sheet() {
        Some(IntegrationsSheet::PreferredUser(sheet)) => sheet.clone(),
        other => panic!("{other:?}"),
    };
    assert!(!sheet(&settings).saving);
    assert_eq!(
        sheet(&settings).failure.as_deref(),
        Some("Another change to ghe.example.com isn't finished yet — try again once it is")
    );

    // The toggle's answer is not the subview's: it stays open.
    let mut off = diagnostics.clone();
    off.status.enabled = false;
    off.config.enabled = false;
    settings.take_answer(answered_host(toggled, off));
    assert!(matches!(
        settings.sheet(),
        Some(IntegrationsSheet::PreferredUser(_))
    ));
    settings.submit();
    assert_eq!(
        settings.take_asks(),
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: ForgeHostConfig {
                enabled: false,
                preferred_user: Some("corp-me".to_owned()),
                ssh_aliases: vec!["corp".to_owned()],
            },
        }],
        "made from what the toggle left"
    );
    // And a toggle waits on the save in turn.
    settings.toggle_enabled("ghe.example.com");
    assert!(settings.take_asks().is_empty());

    // SSH aliases are held to the same.
    let mut settings = read(vec![host("github.com"), diagnostics]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::SshAliases);
    settings.activate_item();
    settings.recheck("ghe.example.com");
    settings.take_asks();
    assert_eq!(
        settings.save_ssh_aliases(&["corp".to_owned()]),
        Err(AliasesRefused::Unsaved(
            "Another change to ghe.example.com isn't finished yet — try again once it is"
                .to_owned()
        ))
    );
    assert!(settings.take_asks().is_empty());
    match settings.sheet() {
        Some(IntegrationsSheet::SshAliases(sheet)) => assert!(!sheet.saving),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_read_begun_before_a_change_was_answered_keeps_the_change() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    settings.toggle_enabled("ghe.example.com");
    let toggled = settings.take_asks().remove(0);
    // A read begins before the toggle is answered: what it finds of the
    // host is from before it.
    settings.arrive();
    assert_eq!(settings.take_asks(), [ForgeAsk::Administration]);
    let mut off = custom("ghe.example.com");
    off.status.enabled = false;
    off.config.enabled = false;
    settings.take_answer(answered_host(toggled, off));
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![host("github.com"), custom("ghe.example.com")],
    )))));
    assert_eq!(
        reading(&settings, "ghe.example.com").standing,
        HostStanding::Off,
        "the older read does not put the toggle back"
    );
    settings.toggle_enabled("ghe.example.com");
    assert!(matches!(
        settings.take_asks().as_slice(),
        [ForgeAsk::PutHost { config, .. }] if config.enabled
    ));

    // A host removed while a read is under way stays removed, and a token
    // removed meanwhile is read again once that read is answered.
    let mut settings = read(vec![
        saved(
            signed_in("github.com", "octocat", ForgeAuthSource::Settings),
            ForgeStorageTier::Keychain,
        ),
        custom("ghe.example.com"),
    ]);
    settings.arrive();
    settings.take_asks();
    settings.take_answer(removed_answer(
        &ForgeAsk::RemoveHost {
            host: "ghe.example.com".to_owned(),
        },
        Ok(()),
    ));
    settings.take_answer(removed_answer(
        &ForgeAsk::RemoveToken {
            host: "github.com".to_owned(),
        },
        Ok(()),
    ));
    assert!(settings.take_asks().is_empty(), "one read at a time");
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![
            saved(
                signed_in("github.com", "octocat", ForgeAuthSource::Settings),
                ForgeStorageTier::Keychain,
            ),
            custom("ghe.example.com"),
        ],
    )))));
    assert!(
        !names(&settings).contains(&"ghe.example.com".to_owned()),
        "{:?}",
        names(&settings)
    );
    assert_eq!(
        settings.take_asks(),
        [ForgeAsk::Administration],
        "read again for what the read before could not know"
    );
}

#[test]
fn pointing_at_the_host_list_takes_back_a_removal_asked() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::RemoveHost);
    settings.activate_item();
    assert!(settings.removal_confirmation("ghe.example.com").is_some());
    assert!(settings.select(IntegrationsRow::Host("ghe.example.com".to_owned())));
    assert_eq!(settings.removal_confirmation("ghe.example.com"), None);
}

#[test]
fn aliases_for_a_host_gone_say_so_rather_than_nothing() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::SshAliases);
    settings.activate_item();
    settings.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![host("github.com")],
    )))));
    assert_eq!(
        settings.save_ssh_aliases(&["corp".to_owned()]),
        Err(AliasesRefused::Unsaved(
            "ghe.example.com is no longer listed, so this can't be saved".to_owned()
        ))
    );
}

#[test]
fn a_token_act_waits_on_another_change_to_its_host_and_settles_only_its_own() {
    let mut settings = read(vec![
        host("github.com"),
        saved(
            signed_in("ghe.example.com", "corp", ForgeAuthSource::Settings),
            ForgeStorageTier::Keychain,
        ),
    ]);
    // A toggle is under way when the saved token is asked to go.
    settings.toggle_enabled("ghe.example.com");
    let toggled = settings.take_asks().remove(0);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.sheet_focus_next();
    settings.submit();
    settings.submit();
    assert!(settings.take_asks().is_empty(), "the removal waits");
    assert_eq!(
        token_sheet(&settings).failure.as_deref(),
        Some("Another change to ghe.example.com isn't finished yet — try again once it is")
    );
    assert!(!token_sheet(&settings).removing);

    // Nor does a token checked as valid save while the toggle is out.
    settings.sheet_focus_next();
    settings.insert("ghp_new");
    settings.submit();
    let check = settings.take_asks().remove(0);
    settings.take_answer(check_answer(
        &check,
        Ok(ForgeTokenCheck {
            login: "corp".to_owned(),
        }),
    ));
    settings.submit();
    assert!(settings.take_asks().is_empty(), "the save waits");
    assert!(!token_sheet(&settings).saving);

    // An answer to some other act on the host never settles the toggle:
    // a stray removal answer leaves it under way, so no change is made
    // from the configuration before it.
    settings.take_answer(removed_answer(
        &ForgeAsk::RemoveToken {
            host: "ghe.example.com".to_owned(),
        },
        Ok(()),
    ));
    settings.take_asks();
    assert_eq!(
        reading(&settings, "ghe.example.com").busy,
        Some(HostBusy::Saving),
        "the toggle is still under way"
    );
    settings.toggle_enabled("ghe.example.com");
    assert!(settings.take_asks().is_empty());

    let mut off = saved(
        signed_in("ghe.example.com", "corp", ForgeAuthSource::Settings),
        ForgeStorageTier::Keychain,
    );
    off.configured = true;
    off.discovered = false;
    off.status.enabled = false;
    off.config.enabled = false;
    settings.take_answer(answered_host(toggled, off));
    assert_eq!(reading(&settings, "ghe.example.com").busy, None);
    settings.submit();
    assert!(matches!(
        settings.take_asks().as_slice(),
        [ForgeAsk::SaveToken { host, .. }] if host == "ghe.example.com"
    ));
}

#[test]
fn a_refused_alias_save_clears_what_the_last_one_said() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.focus_item(HostItem::SshAliases);
    settings.activate_item();
    settings.save_ssh_aliases(&["corp".to_owned()]).unwrap();
    let asked = settings.take_asks().remove(0);
    settings.take_answer(host_answer(
        &asked,
        Err(ForgeFailure::new(None, "the settings could not be written")),
    ));
    settings.recheck("ghe.example.com");
    assert!(settings.save_ssh_aliases(&["corp".to_owned()]).is_err());
    match settings.sheet() {
        Some(IntegrationsSheet::SshAliases(sheet)) => {
            assert_eq!(
                sheet.failure, None,
                "the last save's failure is not this one's"
            )
        }
        other => panic!("{other:?}"),
    }
}

/// A Client whose field edits its text itself hands the whole of it over on
/// each edit, which is typing over it; the same text again is no edit.
#[test]
fn a_field_s_whole_text_is_taken_as_typed_over_it() {
    let mut settings = read(vec![host("github.com")]);
    focus_host(&mut settings, "github.com");
    settings.focus_item(HostItem::Token);
    settings.activate_item();

    settings.set_draft("ghp_abc\n");
    assert_eq!(token_sheet(&settings).draft, TokenText::new("ghp_abc"));
    settings.submit();
    let asks = settings.take_asks();
    settings.take_answer(check_answer(
        &asks[0],
        Ok(ForgeTokenCheck {
            login: "octocat".to_owned(),
        }),
    ));

    settings.set_draft("ghp_abc");
    assert_eq!(
        token_sheet(&settings).check,
        TokenCheck::Valid {
            login: "octocat".to_owned()
        },
        "nothing was typed"
    );
    settings.set_draft("ghp_ab");
    assert_eq!(token_sheet(&settings).check, TokenCheck::Unchecked);

    settings.close_sheet();
    settings.open_add_host();
    settings.set_draft("https://ghe.example.com");
    assert!(
        matches!(settings.sheet(), Some(IntegrationsSheet::AddHost(sheet)) if sheet.refusal.is_some())
    );
    settings.set_draft("ghe.example.com");
    assert!(
        matches!(settings.sheet(), Some(IntegrationsSheet::AddHost(sheet)) if sheet.refusal.is_none())
    );
}

#[test]
fn adding_a_host_by_pointing_leaves_focus_on_the_host_it_stood_on() {
    let mut settings = read(vec![host("github.com"), custom("ghe.example.com")]);
    focus_host(&mut settings, "ghe.example.com");
    settings.remove_host("ghe.example.com");
    settings.open_add_host();
    assert_eq!(
        settings.removal_confirmation("ghe.example.com"),
        None,
        "a removal asked is taken back"
    );
    assert_eq!(
        settings.sheet().map(|sheet| (sheet.host(), sheet.title())),
        Some((None, ADD_GITHUB_HOST_TITLE))
    );
    settings.close_sheet();
    assert_eq!(
        settings.selection(),
        IntegrationsRow::Host("ghe.example.com".to_owned())
    );
}

#[test]
fn pointing_at_the_token_s_field_takes_back_a_removal_asked() {
    let mut settings = read(vec![saved(
        signed_in("github.com", "octocat", ForgeAuthSource::Settings),
        ForgeStorageTier::Keychain,
    )]);
    focus_host(&mut settings, "github.com");
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.focus_token(TokenFocus::Remove);
    settings.submit();
    assert!(token_sheet(&settings).remove_armed);
    settings.focus_token(TokenFocus::Remove);
    assert!(token_sheet(&settings).remove_armed, "focus never moved");
    settings.focus_token(TokenFocus::Input);
    assert!(!token_sheet(&settings).remove_armed);
    assert_eq!(settings.take_asks(), []);

    // With no token saved there is none to remove.
    let mut settings = read(vec![host("github.com")]);
    focus_host(&mut settings, "github.com");
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.focus_token(TokenFocus::Remove);
    assert_eq!(token_sheet(&settings).focus, TokenFocus::Input);
}

/// Whatever a run ended owing is never answered, so the next arrival asks
/// afresh rather than waiting on it.
#[test]
fn a_run_that_ended_leaves_nothing_waiting_on_its_answers() {
    let mut settings = read(vec![host("github.com")]);
    settings.recheck("github.com");
    settings.read();
    settings.read_status(Outlook::Remote("studio".into()));
    focus_host(&mut settings, "github.com");
    settings.focus_item(HostItem::Token);
    settings.activate_item();
    settings.set_draft("ghp_abc");

    settings.note_run_ended();

    assert_eq!(settings.sheet(), None);
    assert_eq!(settings.take_asks(), []);
    assert_eq!(reading(&settings, "github.com").busy, None);
    assert_eq!(settings.status(&Outlook::Remote("studio".into())), None);
    settings.arrive();
    assert_eq!(settings.take_asks(), [ForgeAsk::Administration]);
}

/// What the user named reads as they named it, told apart from there being nothing named.
#[test]
fn an_alias_named_none_is_held_and_no_alias_is_not() {
    let aliases = |names: &[&str]| {
        let mut named = host("github.com");
        named.config.ssh_aliases = names.iter().map(|name| (*name).to_owned()).collect();
        let settings = read(vec![named]);
        settings
            .items()
            .into_iter()
            .find(|item| item.item == HostItem::SshAliases)
            .and_then(|item| item.value)
    };
    assert_eq!(aliases(&[]), Some(ItemValue::Empty));
    assert_eq!(aliases(&["none"]), Some(ItemValue::Held("none".to_owned())));
}
