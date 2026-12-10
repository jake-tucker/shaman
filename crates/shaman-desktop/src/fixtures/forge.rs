//! This machine's GitHub hosts as its Server would say they stand, for the settings view's Integrations tab.

use shaman_client_model::integrations::{
    ForgeAnswer, ForgeAsk, HostItem, IntegrationsRow, IntegrationsSettings,
};
use shaman_protocol::{
    ForgeAdministration, ForgeAuthSource, ForgeErrorKind, ForgeHostConfig, ForgeHostDiagnostics,
    ForgeHostStatus, ForgeKind, ForgeSavedToken, ForgeStorageTier, ForgeTokenCheck, GhDiagnostics,
};

/// A host Shaman found for itself, with nothing to sign in to it by.
pub(crate) fn host(name: &str) -> ForgeHostDiagnostics {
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
        discovered: true,
        config: ForgeHostConfig::default(),
        auth_source: None,
        environment_variable: None,
        saved_token: None,
        problem: Some(ForgeErrorKind::NotConfigured),
    }
}

/// The same, added by hand.
pub(crate) fn custom(name: &str) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        configured: true,
        discovered: false,
        ..host(name)
    }
}

/// `host` signed in as `login` from `source`.
pub(crate) fn signed_in(
    mut host: ForgeHostDiagnostics,
    login: &str,
    source: ForgeAuthSource,
) -> ForgeHostDiagnostics {
    host.status.authenticated = true;
    host.status.viewer_login = Some(login.to_owned());
    host.auth_source = Some(source);
    host.problem = None;
    host
}

/// `host` signed in as `login` by a token saved in `tier`.
pub(crate) fn saved(
    host: ForgeHostDiagnostics,
    login: &str,
    tier: ForgeStorageTier,
) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        saved_token: Some(ForgeSavedToken {
            hint: "github_pat_…x7Qd".to_owned(),
            storage_tier: tier,
            login: Some(login.to_owned()),
        }),
        ..signed_in(host, login, ForgeAuthSource::Settings)
    }
}

/// `host` turned off in this machine's settings.
pub(crate) fn off(mut host: ForgeHostDiagnostics) -> ForgeHostDiagnostics {
    host.status.enabled = false;
    host.config.enabled = false;
    host.problem = Some(ForgeErrorKind::HostDisabled);
    host
}

/// What a Server with `hosts` answers, `gh` at `version`.
pub(crate) fn administration(
    hosts: Vec<ForgeHostDiagnostics>,
    version: &str,
    upgrade_suggested: bool,
) -> ForgeAdministration {
    ForgeAdministration {
        hosts,
        gh: GhDiagnostics {
            installed: true,
            version: Some(version.to_owned()),
            upgrade_suggested,
        },
    }
}

/// `tab` arrived on and read: `github.com` signed in by a saved token, a host `gh` is signed in to, one added by hand
/// and signed in nowhere, and one turned off, with a `gh` too old to list every host it knows; `selected` in focus.
pub(crate) fn read(tab: &mut IntegrationsSettings, selected: &str) {
    let mut added = custom("ghe.example.com");
    added.config.preferred_user = Some("octo-work".to_owned());
    added.config.ssh_aliases = vec!["github-work".to_owned(), "ghe".to_owned()];
    tab.arrive();
    tab.take_asks();
    tab.take_answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![
            saved(host("github.com"), "octocat", ForgeStorageTier::Keychain),
            signed_in(host("acme.ghe.com"), "octo-acme", ForgeAuthSource::GhCli),
            added,
            off(custom("git.lab.example")),
        ],
        "2.63.0",
        true,
    )))));
    tab.select(IntegrationsRow::Host(selected.to_owned()));
}

/// The selected host's token subview, holding `token`, which the host said is `login`'s.
pub(crate) fn token_checked(tab: &mut IntegrationsSettings, token: &str, login: &str) {
    tab.focus_item(HostItem::Token);
    tab.activate_item();
    tab.set_draft(token);
    tab.submit();
    for ask in tab.take_asks() {
        if let ForgeAsk::CheckToken { host, check, .. } = ask {
            tab.take_answer(ForgeAnswer::TokenChecked {
                host,
                check,
                result: Ok(ForgeTokenCheck {
                    login: login.to_owned(),
                }),
            });
        }
    }
}
