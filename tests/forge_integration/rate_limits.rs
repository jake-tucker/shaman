//! How a Server keeps within a Forge Host's rate limits: the last tenth of a
//! quota kept for people, a host paused across its resources once it refuses
//! for its limit — by `429`, a `403` for its limit or abuse detection, or
//! GraphQL's `200` — which only a person's own requests pass, and a `403` for
//! want of permission pausing nothing.

use std::time::Duration;

use reqwest::Method;
use serde_json::json;
use shaman::{
    forge::{ApiRequest, ForgeError, ForgeHost, Priority},
    protocol::{ForgeErrorKind, SessionTimestamp},
    server::ServerClock,
};

use super::fixture::{Fixture, access_to};
use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor, RateLimit, now};

fn get(priority: Priority) -> ApiRequest {
    ApiRequest::get(ForgeHost::github(), "/repos/o/r").priority(priority)
}

fn rate_limited(error: &ForgeError) -> Option<(Option<SessionTimestamp>, bool)> {
    match error.kind {
        ForgeErrorKind::RateLimited {
            retry_at,
            secondary,
        } => Some((retry_at, secondary)),
        _ => None,
    }
}

#[tokio::test]
async fn background_work_leaves_the_last_tenth_of_a_quota_to_people_and_agents() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        "/repos/o/r",
        FakeResponse::json(json!({ "id": 1 })),
    );
    fake.set_rate_limit(
        "core",
        RateLimit {
            limit: 100,
            remaining: 11,
            reset: now() + 3600,
        },
    );
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_token")]));
    let forge = &fixture.forge;
    // Each answer reports what is left: 10, then 9.
    forge.call(get(Priority::Background)).await.unwrap();
    forge.call(get(Priority::Background)).await.unwrap();
    assert_eq!(fake.rate_limit("core").remaining, 9);
    // Less than ten left of a hundred is the reserve: background work is
    // refused without asking.
    let refused = forge.call(get(Priority::Background)).await.unwrap_err();
    let (retry_at, secondary) = rate_limited(&refused).expect("refused for the limit");
    assert!(!secondary);
    assert!(retry_at.is_some());
    assert_eq!(fake.rest_calls_to(Method::GET, "/repos/o/r"), 2);
    // An Agent's and a person's requests spend it.
    forge.call(get(Priority::Broker)).await.unwrap();
    forge.call(get(Priority::Interactive)).await.unwrap();
    assert_eq!(fake.rest_calls_to(Method::GET, "/repos/o/r"), 4);
    // Another resource keeps a quota of its own.
    fake.on_graphql(FakeResponse::graphql_data(
        json!({ "viewer": { "login": "o" } }),
    ));
    forge
        .graphql(
            ApiRequest::graphql(ForgeHost::github(), "{ viewer { login } }", json!({}))
                .priority(Priority::Background),
        )
        .await
        .unwrap();
}

/// A refusal a host pauses for.
struct Refusal {
    name: &'static str,
    answer: FakeResponse,
    graphql: bool,
    secondary: bool,
    /// Whether it says the whole hourly limit is spent, which not even a
    /// person's request may go past.
    spent: bool,
}

fn refusals() -> Vec<Refusal> {
    let refusal = |name, answer, graphql, secondary, spent| Refusal {
        name,
        answer,
        graphql,
        secondary,
        spent,
    };
    vec![
        refusal(
            "429",
            FakeResponse::too_many_requests(60),
            false,
            true,
            false,
        ),
        refusal(
            "403 secondary",
            FakeResponse::secondary_rate_limit(60),
            false,
            true,
            false,
        ),
        refusal(
            "403 primary",
            FakeResponse::primary_rate_limit("core", 5000, now() + 60),
            false,
            false,
            true,
        ),
        refusal(
            "GraphQL 200",
            FakeResponse::graphql_rate_limited().with_header("retry-after", 60),
            true,
            false,
            false,
        ),
    ]
}

#[tokio::test]
async fn a_host_refusing_for_its_limit_is_paused_for_all_but_a_person() {
    for Refusal {
        name,
        answer: refusal,
        graphql,
        secondary,
        spent,
    } in refusals()
    {
        let fake = FakeGithub::start(Flavor::DotCom).await;
        let ok = FakeResponse::json(json!({ "id": 1 }));
        if graphql {
            fake.on_graphql(refusal);
        } else {
            fake.on(Method::GET, "/repos/o/r", refusal);
        }
        fake.on(Method::GET, "/repos/o/r", ok.clone());
        fake.on(
            Method::GET,
            "/user",
            FakeResponse::json(json!({ "login": "o" })),
        );
        let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_token")]));
        let forge = &fixture.forge;
        let refused = if graphql {
            forge
                .graphql(
                    ApiRequest::graphql(ForgeHost::github(), "{ viewer { login } }", json!({}))
                        .priority(Priority::Background),
                )
                .await
                .unwrap_err()
        } else {
            forge.call(get(Priority::Background)).await.unwrap_err()
        };
        let (retry_at, said_secondary) = rate_limited(&refused)
            .unwrap_or_else(|| panic!("{name} was not taken for a rate limit: {refused:?}"));
        assert_eq!(said_secondary, secondary, "{name}");
        let retry_at = retry_at.expect("the host said when");
        let in_a_minute = SessionTimestamp::now().0 + 60_000;
        assert!(
            retry_at.0 > in_a_minute - 5_000 && retry_at.0 <= in_a_minute + 1_000,
            "{name}: {retry_at:?}"
        );
        let asked = fake.requests().len();

        // The whole host is paused, every resource of it, for background
        // work and Agents alike, without asking it.
        for priority in [Priority::Background, Priority::Broker] {
            let paused = forge.call(get(priority)).await.unwrap_err();
            assert!(rate_limited(&paused).is_some(), "{name} {priority:?}");
        }
        assert_eq!(
            fake.requests().len(),
            asked,
            "{name}: a paused host was asked"
        );
        assert_eq!(
            forge.rate_limited_until(&ForgeHost::github()).await,
            Some(retry_at),
            "{name}"
        );
        // A person's own request goes ahead, where anything of the hourly
        // limit is left.
        let interactive = forge.call(get(Priority::Interactive)).await;
        if spent {
            assert!(rate_limited(&interactive.unwrap_err()).is_some(), "{name}");
            assert_eq!(fake.requests().len(), asked, "{name}");
        } else {
            interactive.unwrap();
            assert_eq!(fake.requests().len(), asked + 1, "{name}");
        }
    }
}

#[tokio::test]
async fn a_refusal_for_want_of_permission_pauses_nothing() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(Method::GET, "/repos/o/r", FakeResponse::forbidden())
        .on(
            Method::GET,
            "/repos/o/r",
            FakeResponse::json(json!({ "id": 1 })),
        );
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_token")]));
    let refused = fixture
        .forge
        .call(get(Priority::Background))
        .await
        .unwrap_err();
    assert_eq!(refused.kind, ForgeErrorKind::Forbidden);
    fixture.forge.call(get(Priority::Background)).await.unwrap();
    assert_eq!(
        fixture.forge.rate_limited_until(&ForgeHost::github()).await,
        None
    );
}

#[tokio::test]
async fn a_pause_lifts_once_it_ends_and_backs_off_where_the_host_says_nothing() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    // Saying nothing of when to ask again, nor of its hourly limit.
    let limited = FakeResponse::status(429)
        .with_json(json!({ "message": "You have exceeded a secondary rate limit." }))
        .with_header("x-ratelimit-used", 1);
    fake.on(Method::GET, "/repos/o/r", limited.clone())
        .on(
            Method::GET,
            "/repos/o/r",
            FakeResponse::json(json!({ "id": 1 })),
        )
        .on(Method::GET, "/repos/o/r", limited)
        .on(
            Method::GET,
            "/repos/o/r",
            FakeResponse::json(json!({ "id": 1 })),
        );
    let (clock, hand) = ServerClock::manual();
    let fixture = Fixture::on_clock(
        access_to(&fake, &[("GH_TOKEN", "ghp_token")]),
        clock.clone(),
    );
    let forge = &fixture.forge;

    let first = forge.call(get(Priority::Background)).await.unwrap_err();
    let (retry_at, _) = rate_limited(&first).unwrap();
    // Thirty seconds, the shortest pause, where the host said nothing.
    assert_eq!(retry_at.unwrap().0, clock.now().0 + 30_000);
    hand.advance(Duration::from_secs(31));
    forge.call(get(Priority::Background)).await.unwrap();
    assert_eq!(forge.rate_limited_until(&ForgeHost::github()).await, None);
    // The pause ended with a success, so the next starts from the shortest
    // again.
    let again = forge.call(get(Priority::Background)).await.unwrap_err();
    assert_eq!(
        rate_limited(&again).unwrap().0.unwrap().0,
        clock.now().0 + 30_000
    );
}

/// A host rate limited as its standing is read again still reads as
/// authenticated, as whom it last said, and says until when it is paused,
/// however long the host itself asked for: a good credential never reads as
/// refused for want of quota.
#[tokio::test]
async fn a_rate_limited_host_still_reads_as_authenticated_by_whom_it_last_said() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    // Its hourly limit spent for the hour, as the host says.
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    )
    .on(
        Method::GET,
        "/user",
        FakeResponse::primary_rate_limit("core", 5000, now() + 3600),
    );
    let (clock, hand) = ServerClock::manual();
    let access =
        access_to(&fake, &[("GH_TOKEN", "ghp_token")]).with_timings(shaman::forge::ForgeTimings {
            viewer_ttl: Duration::from_secs(60),
            ..super::fixture::quick()
        });
    let fixture = Fixture::on_clock(access, clock);
    let first = fixture.forge.status().await;
    assert!(first.hosts[0].authenticated);
    assert_eq!(first.hosts[0].rate_limited_until, None);

    for (advance, asked) in [(120, 2), (50 * 60, 2)] {
        hand.advance(Duration::from_secs(advance));
        let limited = fixture.forge.status().await;
        let dotcom = &limited.hosts[0];
        assert!(dotcom.authenticated, "{advance}s on: {dotcom:?}");
        assert_eq!(dotcom.viewer_login.as_deref(), Some("octocat"));
        assert!(dotcom.rate_limited_until.is_some(), "{dotcom:?}");
        // Paused, the host is not asked again.
        assert_eq!(fake.rest_calls_to(Method::GET, "/user"), asked);
    }
}
