//! Reads kept in memory: the last good answer stands in, for ten minutes,
//! for a read the host refuses for its rate limit, and never for one it
//! refuses for want of permission.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use shaman::{
    forge::{ApiRequest, Cached, ForgeHost, Priority, ReadCache, cache::ttl},
    protocol::ForgeErrorKind,
    server::ServerClock,
};

use super::fixture::{Fixture, access_to};
use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor};

#[tokio::test]
async fn the_last_good_read_answers_while_the_host_is_rate_limited() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let pull = json!({ "number": 1, "state": "open" });
    fake.on(
        Method::GET,
        "/repos/o/r/pulls/1",
        FakeResponse::json(pull.clone()),
    )
    .on(
        Method::GET,
        "/repos/o/r/pulls/1",
        FakeResponse::too_many_requests(30),
    );
    let (clock, hand) = ServerClock::manual();
    let fixture = Fixture::on_clock(
        access_to(&fake, &[("GH_TOKEN", "ghp_token")]),
        clock.clone(),
    );
    let cache: ReadCache<String, Value> = ReadCache::new(clock, 128, ttl::LAST_GOOD);
    let read = |fixture: &Fixture| {
        let forge = fixture.forge.clone();
        move || async move {
            forge
                .call(
                    ApiRequest::get(ForgeHost::github(), "/repos/o/r/pulls/1")
                        .priority(Priority::Background),
                )
                .await?
                .json::<Value>()
        }
    };
    let key = "github.com o/r#1".to_owned();
    let fresh_for = |_: &Value| ttl::OPEN_DETAIL;

    let first = cache
        .get(key.clone(), fresh_for, read(&fixture))
        .await
        .unwrap();
    assert_eq!(first, Cached::Fresh(pull.clone()));
    // Within its time the read is not asked again.
    cache
        .get(key.clone(), fresh_for, read(&fixture))
        .await
        .unwrap();
    assert_eq!(fake.rest_calls_to(Method::GET, "/repos/o/r/pulls/1"), 1);

    hand.advance(ttl::OPEN_DETAIL);
    let stale = cache
        .get(key.clone(), fresh_for, read(&fixture))
        .await
        .unwrap();
    match stale {
        Cached::Stale { value, because } => {
            assert_eq!(value, pull);
            assert!(matches!(because.kind, ForgeErrorKind::RateLimited { .. }));
        }
        fresh => panic!("expected the last good read, got {fresh:?}"),
    }
    // The host is paused now: answered without asking it.
    let paused = cache
        .get(key.clone(), fresh_for, read(&fixture))
        .await
        .unwrap();
    assert!(matches!(paused, Cached::Stale { .. }));
    assert_eq!(fake.rest_calls_to(Method::GET, "/repos/o/r/pulls/1"), 2);

    // Past ten minutes, it stands in no more.
    hand.advance(ttl::LAST_GOOD + Duration::from_secs(1));
    fake.on(
        Method::GET,
        "/repos/o/r/pulls/1",
        FakeResponse::too_many_requests(30),
    );
    let gone = cache.get(key, fresh_for, read(&fixture)).await.unwrap_err();
    assert!(matches!(gone.kind, ForgeErrorKind::RateLimited { .. }));
}
