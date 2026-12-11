//! `gh`, as a Server runs it: only once a credential is wanted from it, at
//! most four at once, sandboxed, asked again for an account it is not
//! logged in as without it, understood when too old to list its accounts as
//! JSON, and its token used until the host refuses it.

use std::time::{Duration, Instant};

use reqwest::Method;
use serde_json::json;
use shaman::{
    forge::{ApiRequest, Forge, ForgeHost, GH_PROCESS_CONCURRENCY},
    protocol::{ForgeAuthSource, ForgeErrorKind, ForgeHostConfig},
};

use super::fixture::{Fixture, access_to, host};
use crate::support::{
    PROGRESS_DEADLINE,
    fake_github::{FakeGithub, FakeResponse, Flavor},
    test_stub::{FakeGh, SessionBus},
};

#[tokio::test]
async fn gh_is_run_only_once_wanted_and_in_its_sandbox() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let gh = FakeGh::new().with_account("github.com", "octocat", "gho_token");
    let runtime = tempfile::tempdir().unwrap();
    let access = access_to(
        &fake,
        &[
            ("GH_DEBUG", "api"),
            ("GH_ENTERPRISE_TOKEN", "ghe_not_for_gh"),
            ("GITHUB_ENTERPRISE_TOKEN", "ghe_not_for_gh_either"),
        ],
    )
    .with_gh_program(gh.program())
    .with_user_runtime_dir(runtime.path());
    let fixture = Fixture::new(access);
    assert!(gh.calls().is_empty(), "gh ran before anything wanted it");

    let credential = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_eq!(credential.source(), ForgeAuthSource::GhCli);
    let calls = gh.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].args, ["auth", "token", "--hostname", "github.com"]);
    // The session has no bus of its own: on Linux, `gh` is given none.
    assert_eq!(
        calls[0].sandbox_violations(SessionBus::Guarded),
        Vec::<String>::new()
    );
    if cfg!(not(target_os = "linux")) {
        assert_eq!(calls[0].env("DBUS_SESSION_BUS_ADDRESS"), None);
    }
}

/// Where the session has a bus of its own, `gh` reaches its keyring over
/// it, as it would run by itself.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn gh_keeps_a_session_bus_the_session_has() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let gh = FakeGh::new().with_account("github.com", "octocat", "gho_token");
    let runtime = tempfile::tempdir().unwrap();
    std::fs::write(runtime.path().join("bus"), "").unwrap();
    let fixture = Fixture::new(
        access_to(&fake, &[])
            .with_gh_program(gh.program())
            .with_user_runtime_dir(runtime.path()),
    );
    fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_ne!(
        gh.calls()[0].env("DBUS_SESSION_BUS_ADDRESS"),
        Some("disabled:")
    );

    let named = Fixture::new(
        access_to(
            &fake,
            &[("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1/bus")],
        )
        .with_gh_program(gh.program())
        .with_user_runtime_dir(tempfile::tempdir().unwrap().path()),
    );
    named
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_eq!(
        gh.calls().last().unwrap().env("DBUS_SESSION_BUS_ADDRESS"),
        Some("unix:path=/run/user/1/bus")
    );
}

#[tokio::test]
async fn no_more_than_four_gh_processes_run_at_once() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    let hosts = (1..=8)
        .map(|at| format!("ghe{at}.example.test"))
        .collect::<Vec<_>>();
    let mut gh = FakeGh::new();
    for name in &hosts {
        gh = gh.with_account(name, "me", "gho_corp");
    }
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(gh.program()));
    fixture.name_hosts(hosts.iter().map(String::as_str));
    let held = gh.hold();
    let lookups = hosts
        .iter()
        .map(|name| {
            let forge: Forge = fixture.forge.clone();
            let name = host(name);
            tokio::spawn(async move { forge.credential(&name, None).await })
        })
        .collect::<Vec<_>>();

    let deadline = Instant::now() + Duration::from_secs(20);
    while gh.running() < GH_PROCESS_CONCURRENCY {
        assert!(Instant::now() < deadline, "gh never ran four at once");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(gh.running(), GH_PROCESS_CONCURRENCY);
    drop(held);
    for lookup in lookups {
        let credential = lookup.await.unwrap().expect("gh gives each host's token");
        assert_eq!(credential.source(), ForgeAuthSource::GhCli);
    }
    assert_eq!(gh.calls().len(), 8);
    assert_eq!(gh.peak_concurrency(), GH_PROCESS_CONCURRENCY);
}

#[tokio::test]
async fn an_account_gh_is_not_logged_in_as_is_asked_again_without_it() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let gh = FakeGh::new().with_account("github.com", "personal", "gho_personal");
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(gh.program()));
    fixture.configure(
        "github.com",
        ForgeHostConfig {
            preferred_user: Some("work".to_owned()),
            ..ForgeHostConfig::default()
        },
    );
    let credential = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_eq!(credential.source(), ForgeAuthSource::GhCli);
    let asked = gh
        .calls()
        .into_iter()
        .map(|call| call.args.join(" "))
        .collect::<Vec<_>>();
    assert_eq!(
        asked,
        [
            "auth token --hostname github.com --user work",
            "auth token --hostname github.com",
        ]
    );
}

#[tokio::test]
async fn a_gh_too_old_to_list_its_accounts_still_gives_tokens_and_is_suggested_an_update() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    let gh =
        FakeGh::new()
            .with_version("2.80.0")
            .with_account("github.com", "octocat", "gho_old_gh");
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(gh.program()));

    let administration = fixture.forge.administration().await;
    assert!(administration.gh.installed);
    assert_eq!(administration.gh.version.as_deref(), Some("2.80.0"));
    assert!(administration.gh.upgrade_suggested);
    let dotcom = &administration.hosts[0];
    assert_eq!(dotcom.status.host, "github.com");
    assert!(dotcom.status.authenticated, "{dotcom:?}");
    assert_eq!(dotcom.status.viewer_login.as_deref(), Some("octocat"));
    assert_eq!(dotcom.auth_source, Some(ForgeAuthSource::GhCli));
    let asked = gh
        .calls()
        .into_iter()
        .map(|call| call.args.join(" "))
        .collect::<Vec<_>>();
    assert!(
        asked.contains(&"auth status --json hosts".to_owned()),
        "{asked:?}"
    );
    assert!(asked.contains(&"--version".to_owned()), "{asked:?}");
    assert!(
        asked.contains(&"auth token --hostname github.com".to_owned()),
        "{asked:?}"
    );

    // A current `gh` lists the hosts it is logged in to, which become known.
    let current = FakeGh::new()
        .with_account("github.com", "octocat", "gho_current")
        .with_account("ghe.example.test", "corp-me", "gho_corp");
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(current.program()));
    let administration = fixture.forge.administration().await;
    assert!(!administration.gh.upgrade_suggested);
    assert!(
        administration
            .hosts
            .iter()
            .any(|listed| listed.status.host == "ghe.example.test"),
        "{administration:?}"
    );
}

#[tokio::test]
async fn a_token_from_gh_is_used_until_the_host_refuses_it() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let user = FakeResponse::json(json!({ "login": "octocat" }));
    fake.on(Method::GET, "/user", user.clone())
        .on(Method::GET, "/user", user.clone())
        .on(Method::GET, "/user", FakeResponse::bad_credentials())
        .on(Method::GET, "/user", user);
    let gh = FakeGh::new().with_account("github.com", "octocat", "gho_token");
    let fixture = Fixture::new(access_to(&fake, &[]).with_gh_program(gh.program()));
    let ask = || {
        fixture
            .forge
            .call(ApiRequest::get(ForgeHost::github(), "/user"))
    };
    ask().await.unwrap();
    ask().await.unwrap();
    assert_eq!(gh.calls().len(), 1, "gh's token was not remembered");
    let refused = ask().await.unwrap_err();
    assert_eq!(refused.kind, ForgeErrorKind::Unauthenticated);
    assert!(!refused.message.contains("gho_token"));
    ask().await.unwrap();
    assert_eq!(gh.calls().len(), 2, "gh was not asked again once refused");
}

#[tokio::test]
async fn a_missing_gh_is_said_plainly_and_believed_for_a_while() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let fixture = Fixture::new(access_to(&fake, &[]));
    let missing = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap_err();
    assert_eq!(missing.kind, ForgeErrorKind::NotConfigured);
    assert!(missing.message.contains("not installed"), "{missing}");
    let administration = fixture.forge.administration().await;
    assert!(!administration.gh.installed);
    assert!(!administration.hosts[0].status.authenticated);
    assert_eq!(
        administration.hosts[0].problem,
        Some(ForgeErrorKind::NotConfigured)
    );
}

/// A `gh` that hangs listing its hosts is given up on, and not run again
/// for each host nothing else recognises until ten seconds after it was
/// given up on: however long it hung, the ten seconds start then.
#[tokio::test]
async fn a_hanging_host_listing_is_not_run_again_for_every_lookup() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    let gh = FakeGh::new().with_account("ghe.example.test", "me", "gho_corp");
    // Run once first, so the first run of the program a test copied is not
    // what the timeout below waits on.
    std::process::Command::new(gh.program())
        .arg("--version")
        .output()
        .unwrap();
    let hung = gh.hold();
    let (clock, hand) = shaman::server::ServerClock::manual();
    let access = access_to(&fake, &[])
        .with_gh_program(gh.program())
        .with_timings(shaman::forge::ForgeTimings {
            gh_timeout: Duration::from_millis(300),
            gh_missing_ttl: Duration::from_secs(10),
            ..super::fixture::quick()
        });
    let fixture = Fixture::on_clock(access, clock);
    let listings = || {
        gh.calls()
            .into_iter()
            .filter(|call| call.args.join(" ") == "auth status --json hosts")
            .count()
    };
    let enterprise = host("ghe.example.test");
    let lookup = || fixture.forge.credential(&enterprise, None);

    // Looks the host up, more time passing as `gh` hangs than it is believed
    // for, until a run of it was given up on that had begun: on a busy machine
    // one may be given up on before it says it was run at all, and is then run
    // again once it is believed no longer.
    let hangs_listing = async |times: usize| {
        let deadline = Instant::now() + PROGRESS_DEADLINE;
        while listings() < times {
            assert!(Instant::now() < deadline, "gh never ran");
            hand.advance(Duration::from_secs(11));
            let hanging = async {
                while listings() < times {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                hand.advance(Duration::from_secs(11));
                std::future::pending().await
            };
            let refused = tokio::select! {
                refused = lookup() => refused,
                () = hanging => unreachable!("it waits for the lookup"),
            };
            assert_eq!(refused.unwrap_err().kind, ForgeErrorKind::NotConfigured);
        }
    };
    hangs_listing(1).await;
    for _ in 0..2 {
        assert_eq!(
            lookup().await.unwrap_err().kind,
            ForgeErrorKind::NotConfigured
        );
    }
    assert_eq!(listings(), 1, "a failed listing was not remembered");
    hangs_listing(2).await;
    assert_eq!(listings(), 2);
    drop(hung);
}
