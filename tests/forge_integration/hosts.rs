//! Forge Hosts by name: each kind reached where GitHub serves its API, only
//! bare host names taken, and an SSH alias rewritten to the host it stands
//! for while nothing else is.

use reqwest::Method;
use serde_json::json;
use shaman::{
    forge::{ApiRequest, ForgeHost, remote_forge_host},
    protocol::ForgeHostConfig,
};

use super::fixture::{Fixture, access_to, host, host_of};
use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor};

#[tokio::test]
async fn each_kind_of_host_is_reached_where_github_serves_its_api() {
    for flavor in [Flavor::DotCom, Flavor::GheCom, Flavor::Enterprise] {
        let fake = FakeGithub::start(flavor).await;
        fake.on(
            Method::GET,
            "/user",
            FakeResponse::json(json!({ "login": "octocat" })),
        );
        fake.on_graphql(FakeResponse::graphql_data(
            json!({ "viewer": { "login": "octocat" } }),
        ));
        let (name, _) = host_of(flavor);
        let fixture = Fixture::new(access_to(
            &fake,
            &[
                ("GH_TOKEN", "ghp_cloud"),
                ("GH_HOST", "ghe.example.test"),
                ("GH_ENTERPRISE_TOKEN", "ghe_server"),
            ],
        ));
        let user = fixture
            .forge
            .call(ApiRequest::get(host(name), "/user"))
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .unwrap();
        assert_eq!(user["login"], "octocat", "{flavor:?}");
        let viewer = fixture
            .forge
            .graphql(ApiRequest::graphql(
                host(name),
                "{ viewer { login } }",
                json!({}),
            ))
            .await
            .unwrap();
        assert_eq!(viewer["viewer"]["login"], "octocat", "{flavor:?}");
        let paths = fake
            .requests()
            .iter()
            .map(|request| request.path.clone())
            .collect::<Vec<_>>();
        let expected = match flavor {
            Flavor::DotCom | Flavor::GheCom => ["/user", "/graphql"],
            Flavor::Enterprise => ["/api/v3/user", "/api/graphql"],
        };
        assert_eq!(paths, expected, "{flavor:?}");
    }
}

#[test]
fn only_a_bare_host_name_is_ever_a_forge_host() {
    for refused in [
        "https://github.com",
        "github.com/owner/repo",
        "token@github.com",
        "evil.example?github.com",
        "evil.example#github.com",
        "github .com",
        "-github.com",
        "",
    ] {
        assert_eq!(ForgeHost::parse(refused), None, "{refused:?}");
    }
    assert_eq!(
        ForgeHost::parse(" GitHub.com ").map(|host| host.to_string()),
        Some("github.com".to_owned())
    );
}

#[test]
fn an_ssh_alias_names_its_host_and_an_https_or_dotted_host_names_itself() {
    let corp = ForgeHostConfig {
        ssh_aliases: vec!["corp-gh".to_owned()],
        ..ForgeHostConfig::default()
    };
    let configured = [("ghe.example.test".to_owned(), corp)];
    let of = |remote: &str| {
        remote_forge_host(
            remote,
            configured
                .iter()
                .map(|(host, config)| (host.as_str(), config)),
        )
        .map(|host| host.to_string())
    };
    assert_eq!(of("git@github-work:o/r.git").as_deref(), Some("github.com"));
    assert_eq!(
        of("git@github.com-personal:o/r").as_deref(),
        Some("github.com")
    );
    assert_eq!(
        of("git@corp-gh:o/r.git").as_deref(),
        Some("ghe.example.test")
    );
    assert_eq!(
        of("https://github-work/o/r").as_deref(),
        Some("github-work")
    );
    assert_eq!(of("https://corp-gh/o/r").as_deref(), Some("corp-gh"));
    assert_eq!(
        of("git@github.evil.example:o/r").as_deref(),
        Some("github.evil.example")
    );
    assert_eq!(of("/srv/git/r.git"), None);
}

/// A remote naming a host by an HTTPS URL that only looks like an alias
/// draws no credential of `github.com`'s.
#[tokio::test]
async fn an_https_lookalike_of_an_alias_draws_no_credential() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_dotcom")]));
    let named = remote_forge_host("https://github-work/o/r", std::iter::empty()).unwrap();
    let refused = fixture.forge.credential(&named, None).await.unwrap_err();
    assert_eq!(
        refused.kind,
        shaman::protocol::ForgeErrorKind::NotConfigured
    );
}

/// A host Shaman finds for itself — `github.com`, or the one `GH_HOST` names
/// — is told apart from one only Settings name, which is all removing it
/// from them takes away.
#[tokio::test]
async fn a_host_found_for_itself_is_told_apart_from_one_settings_alone_name() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    let fixture = Fixture::new(access_to(&fake, &[("GH_HOST", "ghe.example.test")]));
    fixture.name_hosts(["ghe.example.test", "corp.example.test"]);
    for (name, discovered) in [
        ("github.com", true),
        ("ghe.example.test", true),
        ("corp.example.test", false),
    ] {
        let diagnostics = fixture.forge.diagnostics(&host(name)).await;
        assert_eq!(diagnostics.discovered, discovered, "{name}");
    }
}
