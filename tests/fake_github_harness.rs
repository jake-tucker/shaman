//! The fake GitHub (`support::fake_github`) answers as `github.com`,
//! `*.ghe.com` and GitHub Enterprise Server do, so the Forge suites can lean
//! on it: routing, rate-limit headers and refusals, `ETag`s, aliased GraphQL
//! batches, and the media fixtures, read back through its request log.

use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};

use crate::support::{
    fake_github::{
        FakeGithub, FakeResponse, Flavor, GraphqlField, PNG, RateLimit, top_level_fields,
    },
    loopback_client,
};

const TOKEN: &str = "Bearer ghp_fake_token";

/// GraphQL `query`, posted to `fake` with the test's token.
async fn graphql(fake: &FakeGithub, query: &str) -> reqwest::Response {
    loopback_client()
        .post(fake.graphql_url())
        .header(header::AUTHORIZATION, TOKEN)
        .json(&json!({ "query": query, "variables": { "first": 10 } }))
        .send()
        .await
        .unwrap()
}

/// GET of the REST path `path` on `fake`, with the test's token.
async fn get(fake: &FakeGithub, path: &str) -> reqwest::Response {
    loopback_client()
        .get(fake.rest_url(path))
        .header(header::AUTHORIZATION, TOKEN)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn each_flavor_serves_rest_and_graphql_where_github_does() {
    for (flavor, rest, graphql_path) in [
        (Flavor::DotCom, "/user", "/graphql"),
        (Flavor::GheCom, "/user", "/graphql"),
        (Flavor::Enterprise, "/api/v3/user", "/api/graphql"),
    ] {
        let fake = FakeGithub::start(flavor).await;
        fake.on(
            Method::GET,
            "/user",
            FakeResponse::json(json!({ "login": "octocat" })),
        );
        fake.on_graphql(FakeResponse::graphql_data(
            json!({ "viewer": { "login": "octocat" } }),
        ));
        assert_eq!(fake.rest_url("/user"), fake.url(rest));
        assert_eq!(fake.graphql_url(), fake.url(graphql_path));

        let user: Value = get(&fake, "/user").await.json().await.unwrap();
        assert_eq!(user["login"], "octocat", "{flavor:?}");
        let viewer: Value = graphql(&fake, "{ viewer { login } }")
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(viewer["data"]["viewer"]["login"], "octocat", "{flavor:?}");

        // Nothing answers outside where the flavor serves its API.
        let elsewhere = loopback_client()
            .get(fake.url(if flavor == Flavor::Enterprise {
                "/user"
            } else {
                "/api/v3/user"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(elsewhere.status(), StatusCode::NOT_FOUND, "{flavor:?}");

        assert_eq!(fake.rest_calls_to(Method::GET, "/user"), 1);
        assert_eq!(fake.requests_to_path(graphql_path).len(), 1);
        assert_eq!(
            fake.authorizations(),
            [Some(TOKEN.to_owned()), Some(TOKEN.to_owned()), None]
        );
    }
}

#[tokio::test]
async fn queued_answers_are_given_in_turn_and_the_last_again() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(Method::GET, "/repos/o/r", FakeResponse::status(502))
        .on(
            Method::GET,
            "/repos/o/r",
            FakeResponse::json(json!({ "id": 1 })),
        );
    assert_eq!(
        get(&fake, "/repos/o/r").await.status(),
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(get(&fake, "/repos/o/r").await.status(), StatusCode::OK);
    assert_eq!(get(&fake, "/repos/o/r").await.status(), StatusCode::OK);
    let statuses = fake
        .requests()
        .iter()
        .map(|request| request.status.as_u16())
        .collect::<Vec<_>>();
    assert_eq!(statuses, [502, 200, 200]);
}

#[tokio::test]
async fn every_answer_reports_its_rate_limit_and_a_304_spends_none() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let reset = fake_reset();
    fake.set_rate_limit(
        "core",
        RateLimit {
            limit: 5000,
            remaining: 10,
            reset,
        },
    );
    fake.on(
        Method::GET,
        "/repos/o/r/commits/main/check-runs",
        FakeResponse::json(json!({ "total_count": 0 })).with_etag("\"abc\""),
    );

    let first = get(&fake, "/repos/o/r/commits/main/check-runs").await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["etag"], "\"abc\"");
    assert_eq!(first.headers()["x-ratelimit-resource"], "core");
    assert_eq!(first.headers()["x-ratelimit-limit"], "5000");
    assert_eq!(first.headers()["x-ratelimit-remaining"], "9");
    assert_eq!(first.headers()["x-ratelimit-reset"], reset.to_string());

    let revalidated = loopback_client()
        .get(fake.rest_url("/repos/o/r/commits/main/check-runs"))
        .header(header::IF_NONE_MATCH, "\"abc\"")
        .send()
        .await
        .unwrap();
    assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(revalidated.headers()["etag"], "\"abc\"");
    assert_eq!(revalidated.headers()["x-ratelimit-remaining"], "9");
    assert!(revalidated.bytes().await.unwrap().is_empty());

    let stale = loopback_client()
        .get(fake.rest_url("/repos/o/r/commits/main/check-runs"))
        .header(header::IF_NONE_MATCH, "\"old\"")
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::OK);
    assert_eq!(fake.rate_limit("core").remaining, 8);

    let searched = get(&fake, "/search/issues").await;
    assert_eq!(searched.headers()["x-ratelimit-resource"], "search");
    let queried = graphql(&fake, "{ viewer { login } }").await;
    assert_eq!(queried.headers()["x-ratelimit-resource"], "graphql");
}

/// A reset an hour from now, as GitHub reports one.
fn fake_reset() -> u64 {
    crate::support::fake_github::now() + 3600
}

#[tokio::test]
async fn rate_limit_refusals_are_told_apart_from_permission_refusals() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let reset = fake_reset();
    fake.on(Method::GET, "/a", FakeResponse::too_many_requests(30))
        .on(Method::GET, "/b", FakeResponse::secondary_rate_limit(60))
        .on(
            Method::GET,
            "/c",
            FakeResponse::primary_rate_limit("core", 5000, reset),
        )
        .on(Method::GET, "/d", FakeResponse::forbidden())
        .on(Method::GET, "/e", FakeResponse::bad_credentials())
        .on_graphql(FakeResponse::graphql_rate_limited());

    let too_many = get(&fake, "/a").await;
    assert_eq!(too_many.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(too_many.headers()["retry-after"], "30");

    let secondary = get(&fake, "/b").await;
    assert_eq!(secondary.status(), StatusCode::FORBIDDEN);
    assert_eq!(secondary.headers()["retry-after"], "60");
    let said: Value = secondary.json().await.unwrap();
    assert!(
        said["message"]
            .as_str()
            .unwrap()
            .contains("secondary rate limit")
    );

    let primary = get(&fake, "/c").await;
    assert_eq!(primary.status(), StatusCode::FORBIDDEN);
    assert_eq!(primary.headers()["x-ratelimit-remaining"], "0");
    assert_eq!(primary.headers()["x-ratelimit-reset"], reset.to_string());
    assert!(primary.headers().get("retry-after").is_none());

    let forbidden = get(&fake, "/d").await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    assert!(forbidden.headers().get("retry-after").is_none());
    assert_ne!(forbidden.headers()["x-ratelimit-remaining"], "0");

    assert_eq!(get(&fake, "/e").await.status(), StatusCode::UNAUTHORIZED);

    let limited = graphql(&fake, "{ viewer { login } }").await;
    assert_eq!(limited.status(), StatusCode::OK);
    let limited: Value = limited.json().await.unwrap();
    assert_eq!(limited["errors"][0]["type"], "RATE_LIMITED");
}

#[tokio::test]
async fn an_aliased_graphql_batch_is_answered_node_by_node_and_recorded() {
    let fake = FakeGithub::start(Flavor::Enterprise).await;
    fake.on_graphql_field("repository", |field: &GraphqlField, variables: &Value| {
        json!({ "asked": field.arguments, "first": variables["first"] })
    });
    let query = r#"query Batch($first: Int) {
        pr0: repository(owner: "o", name: "a") { pullRequest(number: 1) { title } }
        pr1: repository(owner: "o", name: "b") { pullRequest(number: 2) { title } }
        # a comment, then a third node
        pr2: repository(owner: "o", name: "c") { issues(first: $first) { nodes { title } } }
    }"#;
    let answered: Value = graphql(&fake, query).await.json().await.unwrap();
    assert_eq!(answered["data"]["pr0"]["asked"], r#"owner: "o", name: "a""#);
    assert_eq!(answered["data"]["pr2"]["first"], 10);
    assert_eq!(answered["data"].as_object().unwrap().len(), 3);

    graphql(
        &fake,
        r#"{ one: repository(owner: "o", name: "a") { id } }"#,
    )
    .await;
    assert_eq!(fake.graphql_batch_sizes(), [3, 1]);
    let recorded = &fake.graphql_requests()[0];
    assert_eq!(recorded.variables["first"], 10);
    assert_eq!(
        recorded
            .fields
            .iter()
            .map(GraphqlField::key)
            .collect::<Vec<_>>(),
        ["pr0", "pr1", "pr2"]
    );
}

#[test]
fn top_level_fields_are_read_past_strings_fragments_and_directives() {
    let fields = top_level_fields(
        r#"query { a: node(id: "x { }") { id } ... on Query { b } viewer @include(if: true) { login } rateLimit }"#,
    );
    assert_eq!(
        fields,
        [
            GraphqlField {
                alias: Some("a".to_owned()),
                name: "node".to_owned(),
                arguments: r#"id: "x { }""#.to_owned(),
            },
            GraphqlField {
                alias: None,
                name: "viewer".to_owned(),
                arguments: String::new(),
            },
            GraphqlField {
                alias: None,
                name: "rateLimit".to_owned(),
                arguments: String::new(),
            },
        ]
    );
}

#[tokio::test]
async fn planning_statuses_are_refused_while_the_host_lacks_them() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql(FakeResponse::graphql_data(
        json!({ "node": { "id": "I_1" } }),
    ));
    fake.reject_planning_statuses();
    let refused: Value = graphql(
        &fake,
        "{ node(id: \"I_1\") { ... on Issue { planningStatuses { name } } } }",
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(refused["errors"][0]["extensions"]["code"], "undefinedField");
    assert_eq!(
        refused["errors"][0]["extensions"]["fieldName"],
        "planningStatuses"
    );

    let plain: Value = graphql(&fake, "{ node(id: \"I_1\") { id } }")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(plain["data"]["node"]["id"], "I_1");

    fake.accept_planning_statuses();
    let accepted: Value = graphql(
        &fake,
        "{ node(id: \"I_1\") { ... on Issue { planningStatuses { name } } } }",
    )
    .await
    .json()
    .await
    .unwrap();
    assert!(accepted.get("errors").is_none());
}

/// A redirect leaving the credentialed host reaches the next without the
/// token, as the log of each fake shows.
#[tokio::test]
async fn media_redirects_off_the_host_lose_their_credentials() {
    let github = FakeGithub::start(Flavor::DotCom).await;
    let media = FakeGithub::start(Flavor::DotCom).await;
    media.on_path(
        Method::GET,
        "/user-attachments/assets/1",
        FakeResponse::png(),
    );
    github.on_path(
        Method::GET,
        "/user-attachments/files/1",
        FakeResponse::redirect(&media.url("/user-attachments/assets/1")),
    );

    let fetched = loopback_client()
        .get(github.url("/user-attachments/files/1"))
        .header(header::AUTHORIZATION, TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(fetched.headers()["content-type"], "image/png");
    assert_eq!(fetched.bytes().await.unwrap().as_ref(), PNG);
    assert_eq!(github.authorizations(), [Some(TOKEN.to_owned())]);
    assert_eq!(media.requests().len(), 1);
    media.assert_no_authorization();
}

#[tokio::test]
async fn lfs_pointers_and_saml_pages_stand_in_for_images() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_path(
        Method::GET,
        "/o/r/main/image.png",
        FakeResponse::lfs_pointer(PNG),
    )
    .on_path(
        Method::GET,
        "/o/r/main/sso.png",
        FakeResponse::saml_sso_page(),
    )
    .on(
        Method::POST,
        "/markdown",
        FakeResponse::markdown_with_image(&fake.url("/signed/1?jwt=signed")),
    )
    .on_path(Method::GET, "/signed/1", FakeResponse::png());

    let pointer = loopback_client()
        .get(fake.url("/o/r/main/image.png"))
        .send()
        .await
        .unwrap();
    assert!(
        pointer.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    let pointer = pointer.text().await.unwrap();
    assert!(pointer.starts_with("version https://git-lfs.github.com/spec/v1\noid sha256:"));
    assert!(pointer.ends_with(&format!("\nsize {}\n", PNG.len())));

    let sso = loopback_client()
        .get(fake.url("/o/r/main/sso.png"))
        .send()
        .await
        .unwrap();
    assert!(sso.text().await.unwrap().contains("Single sign-on"));

    let rendered = loopback_client()
        .post(fake.rest_url("/markdown"))
        .header(header::AUTHORIZATION, TOKEN)
        .json(&json!({ "text": "![image](https://github.com/o/r/assets/1)", "mode": "gfm", "context": "o/r" }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let signed = fake.url("/signed/1?jwt=signed");
    assert!(
        rendered.contains(&format!("src=\"{signed}\"")),
        "{rendered}"
    );
    let image = loopback_client().get(&signed).send().await.unwrap();
    assert_eq!(image.bytes().await.unwrap().as_ref(), PNG);
    let markdown = &fake.requests_to_path("/markdown")[0];
    let asked: Value = serde_json::from_slice(&markdown.body).unwrap();
    assert_eq!(asked["context"], "o/r");
    assert_eq!(
        fake.requests_to_path("/signed/1")[0].query.as_deref(),
        Some("jwt=signed")
    );
}

/// A fake serving itself knows its loopback socket; one its test serves at a
/// DNS name — a GHES over TLS, say — knows none, and says so rather than
/// failing.
#[tokio::test]
async fn only_a_fake_serving_itself_has_a_socket() {
    let started = FakeGithub::start(Flavor::DotCom).await;
    let address = started.address().expect("it serves itself");
    assert_eq!(started.origin(), format!("http://{address}"));

    let unserved = FakeGithub::unserved(Flavor::Enterprise, "https://ghes.corp.example:8443/");
    assert_eq!(unserved.address(), None);
    assert_eq!(unserved.origin(), "https://ghes.corp.example:8443");
    assert_eq!(
        unserved.rest_url("/meta"),
        "https://ghes.corp.example:8443/api/v3/meta"
    );
}
