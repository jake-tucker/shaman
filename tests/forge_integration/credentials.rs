//! Which credential speaks for the user on a Forge Host: a pinned one, then
//! a token saved in Settings, then the environment, then `gh` — and none at
//! all for a host turned off or one nothing recognises.

use reqwest::Method;
use serde_json::json;
use shaman::{
    forge::{ApiRequest, ForgeHost},
    protocol::{ForgeAuthSource, ForgeErrorKind, ForgeHostConfig},
};
use zeroize::Zeroizing;

use super::fixture::{Fixture, access_to, host};
use crate::support::{
    fake_github::{FakeGithub, FakeResponse, Flavor},
    test_stub::FakeGh,
};

fn token(text: &str) -> Zeroizing<String> {
    Zeroizing::new(text.to_owned())
}

/// The token the fake's last request was made with.
fn last_token(fake: &FakeGithub) -> Option<String> {
    fake.authorizations()
        .last()
        .cloned()
        .flatten()
        .map(|authorization| authorization.trim_start_matches("Bearer ").to_owned())
}

async fn ask_user(fixture: &Fixture) {
    fixture
        .forge
        .call(ApiRequest::get(ForgeHost::github(), "/user"))
        .await
        .expect("the host answers");
}

#[tokio::test]
async fn a_saved_token_outranks_the_environment_which_outranks_gh() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    let gh = FakeGh::new().with_account("github.com", "octocat", "gho_from_gh");
    let access = access_to(&fake, &[("GH_TOKEN", "ghp_from_env")]).with_gh_program(gh.program());
    let fixture = Fixture::new(access);

    let saved = fixture
        .forge
        .save_token(&ForgeHost::github(), token("ghp_saved_in_settings"))
        .await
        .expect("the host takes the token");
    assert_eq!(saved.auth_source, Some(ForgeAuthSource::Settings));
    ask_user(&fixture).await;
    assert_eq!(last_token(&fake).as_deref(), Some("ghp_saved_in_settings"));

    fixture
        .forge
        .remove_token(&ForgeHost::github())
        .await
        .unwrap();
    let credential = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_eq!(credential.source(), ForgeAuthSource::Environment);
    assert_eq!(credential.environment_variable(), Some("GH_TOKEN"));
    ask_user(&fixture).await;
    assert_eq!(last_token(&fake).as_deref(), Some("ghp_from_env"));
    assert!(gh.calls().is_empty(), "gh was asked: {:?}", gh.calls());

    // Without the environment's token, `gh`'s.
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(gh.program()));
    let credential = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_eq!(credential.source(), ForgeAuthSource::GhCli);
    ask_user(&fixture).await;
    assert_eq!(last_token(&fake).as_deref(), Some("gho_from_gh"));
}

#[tokio::test]
async fn github_token_stands_in_for_an_unset_gh_token_on_github_s_own_hosts() {
    for flavor in [Flavor::DotCom, Flavor::GheCom] {
        let fake = FakeGithub::start(flavor).await;
        let fixture = Fixture::new(access_to(
            &fake,
            &[("GH_TOKEN", " "), ("GITHUB_TOKEN", "ghp_github_token")],
        ));
        let (name, _) = super::fixture::host_of(flavor);
        let credential = fixture.forge.credential(&host(name), None).await.unwrap();
        assert_eq!(
            credential.source(),
            ForgeAuthSource::Environment,
            "{flavor:?}"
        );
        assert_eq!(
            credential.environment_variable(),
            Some("GITHUB_TOKEN"),
            "{flavor:?}"
        );
        fixture
            .forge
            .call(ApiRequest::get(host(name), "/user"))
            .await
            .ok();
        assert_eq!(last_token(&fake).as_deref(), Some("ghp_github_token"));
    }
}

#[tokio::test]
async fn an_enterprise_token_reaches_only_the_host_gh_host_names() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "corp-me" })),
    );
    let fixture = Fixture::new(access_to(
        &fake,
        &[
            ("GH_HOST", "GHE.example.test"),
            ("GH_TOKEN", "ghp_dotcom_only"),
            ("GH_ENTERPRISE_TOKEN", "ghe_enterprise"),
        ],
    ));
    fixture.name_hosts(["other.example.test"]);
    let credential = fixture
        .forge
        .credential(&host("ghe.example.test"), None)
        .await
        .unwrap();
    assert_eq!(credential.source(), ForgeAuthSource::Environment);
    fixture
        .forge
        .call(ApiRequest::get(host("ghe.example.test"), "/user"))
        .await
        .unwrap();
    assert_eq!(last_token(&fake).as_deref(), Some("ghe_enterprise"));

    // Another enterprise host, named in Settings but not `GH_HOST`, is given
    // neither the enterprise token nor `github.com`'s.
    let refused = fixture
        .forge
        .credential(&host("other.example.test"), None)
        .await
        .unwrap_err();
    assert_eq!(refused.kind, ForgeErrorKind::NotConfigured);

    let fixture = Fixture::new(access_to(
        &fake,
        &[
            ("GH_HOST", "ghe.example.test"),
            ("GITHUB_ENTERPRISE_TOKEN", "ghe_github_enterprise"),
        ],
    ));
    let credential = fixture
        .forge
        .credential(&host("ghe.example.test"), None)
        .await
        .unwrap();
    assert_eq!(credential.source(), ForgeAuthSource::Environment);
    assert_eq!(
        credential.environment_variable(),
        Some("GITHUB_ENTERPRISE_TOKEN")
    );
    fixture
        .forge
        .call(ApiRequest::get(host("ghe.example.test"), "/user"))
        .await
        .unwrap();
    assert_eq!(last_token(&fake).as_deref(), Some("ghe_github_enterprise"));
}

#[tokio::test]
async fn a_pinned_credential_is_held_to_across_steps_and_to_its_own_host() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_first")]));
    let pinned = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    // The user saves another token between two steps of one operation.
    fixture
        .forge
        .save_token(&ForgeHost::github(), token("ghp_second"))
        .await
        .unwrap();
    fixture
        .forge
        .call(ApiRequest::get(ForgeHost::github(), "/user").pinned(pinned.clone()))
        .await
        .unwrap();
    assert_eq!(last_token(&fake).as_deref(), Some("ghp_first"));
    assert!(pinned.fingerprint().starts_with("github.com:"));
    assert!(!format!("{pinned:?}").contains("ghp_first"));

    let elsewhere = fixture
        .forge
        .call(ApiRequest::get(host("acme.ghe.com"), "/user").pinned(pinned))
        .await
        .unwrap_err();
    assert_eq!(elsewhere.kind, ForgeErrorKind::Unauthenticated);
}

#[tokio::test]
async fn a_host_turned_off_or_unrecognised_is_never_sent_a_credential() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    let gh = FakeGh::new()
        .with_account("ghe.example.test", "me", "gho_corp")
        .with_account("github.com", "me", "gho_dotcom");
    let fixture =
        Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_env")]).with_gh_program(gh.program()));
    // Nothing names this host, and `gh` is logged in to none of that name:
    // no remote's host draws a token, and `gh` is asked for none.
    let unknown = fixture
        .forge
        .call(ApiRequest::get(host("unknown.example.test"), "/user"))
        .await
        .unwrap_err();
    assert_eq!(unknown.kind, ForgeErrorKind::NotConfigured);
    fake.assert_no_authorization();
    assert!(fake.requests().is_empty());
    let asked = gh
        .calls()
        .into_iter()
        .map(|call| call.args.join(" "))
        .collect::<Vec<_>>();
    assert_eq!(asked, ["auth status --json hosts"]);

    // Turned off, even `github.com` is asked nothing.
    fixture.configure(
        "github.com",
        ForgeHostConfig {
            enabled: false,
            ..ForgeHostConfig::default()
        },
    );
    let off = fixture
        .forge
        .call(ApiRequest::get(ForgeHost::github(), "/user"))
        .await
        .unwrap_err();
    assert_eq!(off.kind, ForgeErrorKind::HostDisabled);
    assert_eq!(gh.calls().len(), 1);
}

/// A host `gh` alone is logged in to is reached with no configuration at
/// all, from the first request made of it: `gh`'s list of hosts is read on
/// demand, not only by a status sweep.
#[tokio::test]
async fn a_host_only_gh_knows_is_reached_with_no_configuration() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "corp-me" })),
    );
    let gh = FakeGh::new().with_account("ghe.example.test", "corp-me", "gho_corp");
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(gh.program()));
    let user = fixture
        .forge
        .call(ApiRequest::get(host("ghe.example.test"), "/user"))
        .await
        .expect("a host gh is logged in to is reached");
    assert_eq!(user.credential.source(), ForgeAuthSource::GhCli);
    assert_eq!(last_token(&fake).as_deref(), Some("gho_corp"));
    // `gh`'s list is remembered as its tokens are.
    fixture
        .forge
        .call(ApiRequest::get(host("ghe.example.test"), "/user"))
        .await
        .unwrap();
    let asked = gh
        .calls()
        .into_iter()
        .map(|call| call.args.join(" "))
        .collect::<Vec<_>>();
    assert_eq!(
        asked,
        [
            "auth status --json hosts",
            "auth token --hostname ghe.example.test"
        ]
    );
}
