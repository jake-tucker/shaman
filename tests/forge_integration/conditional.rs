//! Polling with `If-None-Match`: a read the host answers `304` is answered
//! from what was kept, spending none of the host's quota, and only a token's
//! own kept answers are revalidated with it.

use reqwest::Method;
use serde_json::{Value, json};
use shaman::forge::{ApiRequest, ForgeHost, Priority};

use super::fixture::{Fixture, access_to};
use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor};

const CHECKS: &str = "/repos/o/r/commits/abc/check-runs";

fn poll() -> ApiRequest {
    ApiRequest::get(ForgeHost::github(), CHECKS)
        .priority(Priority::Background)
        .conditional()
}

#[tokio::test]
async fn a_poll_the_host_answers_not_modified_spends_nothing_and_reads_what_was_kept() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let runs = json!({ "total_count": 1, "check_runs": [{ "name": "ci", "status": "completed" }] });
    fake.on(
        Method::GET,
        CHECKS,
        FakeResponse::json(runs.clone()).with_etag("\"v1\""),
    );
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_token")]));

    let first = fixture.forge.call(poll()).await.unwrap();
    assert!(!first.not_modified);
    let read_at = first.read_at;
    let spent = fake.rate_limit("core").remaining;
    for _ in 0..3 {
        let again = fixture.forge.call(poll()).await.unwrap();
        assert!(again.not_modified);
        assert_eq!(again.json::<Value>().unwrap(), runs);
        // Read whole when it was first read, however often revalidated.
        assert_eq!(again.read_at, read_at);
    }
    assert_eq!(
        fake.rate_limit("core").remaining,
        spent,
        "a 304 spent quota"
    );
    let requests = fake.requests_to_path(CHECKS);
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].header("if-none-match"), None);
    for request in &requests[1..] {
        assert_eq!(request.header("if-none-match"), Some("\"v1\""));
        assert_eq!(request.status, 304);
    }

    // A read not asked to revalidate reads afresh.
    fixture
        .forge
        .call(ApiRequest::get(ForgeHost::github(), CHECKS))
        .await
        .unwrap();
    assert_eq!(
        fake.requests_to_path(CHECKS)
            .last()
            .unwrap()
            .header("if-none-match"),
        None
    );

    // Once what it reads changes, it is read whole and kept anew.
    let changed = json!({ "total_count": 2, "check_runs": [] });
    fake.on(
        Method::GET,
        CHECKS,
        FakeResponse::json(changed.clone()).with_etag("\"v2\""),
    );
    // The queue answers v1 once more before v2 for good.
    let mut read = fixture.forge.call(poll()).await.unwrap();
    if read.not_modified {
        read = fixture.forge.call(poll()).await.unwrap();
    }
    assert!(!read.not_modified);
    assert_eq!(read.json::<Value>().unwrap(), changed);
    let kept = fixture.forge.call(poll()).await.unwrap();
    assert!(kept.not_modified);
    assert_eq!(kept.json::<Value>().unwrap(), changed);
}

#[tokio::test]
async fn another_token_revalidates_nothing_kept_for_this_one() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        CHECKS,
        FakeResponse::json(json!({ "total_count": 0 })).with_etag("\"v1\""),
    );
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_first")]));
    fixture.forge.call(poll()).await.unwrap();
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "other" })),
    );
    fixture
        .forge
        .save_token(
            &ForgeHost::github(),
            zeroize::Zeroizing::new("ghp_second".to_owned()),
        )
        .await
        .unwrap();
    let read = fixture.forge.call(poll()).await.unwrap();
    assert!(!read.not_modified);
    assert_eq!(
        fake.requests_to_path(CHECKS)
            .last()
            .unwrap()
            .header("if-none-match"),
        None
    );
}
