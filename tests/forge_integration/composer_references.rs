//! Composer suggestions through the session API and a fake GitHub.
use super::{fixture::access_to, server::Started};
use crate::{
    github::issues::{is, repository},
    support::fake_github::{FakeGithub, FakeResponse, Flavor},
};
use reqwest::Method;
use serde_json::{Value, json};

async fn suggestions(fake: &FakeGithub, token: &str) -> Value {
    search_series(fake, &[token]).await.pop().unwrap()
}

async fn search_series(fake: &FakeGithub, tokens: &[&str]) -> Vec<Value> {
    let directory = tempfile::tempdir().unwrap();
    repository(
        directory.path(),
        "app",
        &[
            ("origin", "https://github.com/me/app.git"),
            ("upstream", "git@github.com:Acme/App.git"),
        ],
    );
    let started = Started::new("references", access_to(fake, &[("GH_TOKEN", "ghp_test")])).await;
    let workspace: Value = started
        .ask(
            Method::POST,
            "/v1/workspaces/resolve",
            Some(json!({"path":directory.path()})),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut results = Vec::new();
    for token in tokens {
        let result = started
            .ask(
                Method::POST,
                "/v1/composer/references",
                Some(json!({"workspace_id":workspace["workspace"]["id"],"token":token})),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        results.push(result);
    }
    started.shutdown().await;
    results
}

#[tokio::test]
async fn a_recent_suggestion_already_identifies_its_exact_target() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql_request(|request| {
        let nodes = if is(request, "ComposerSearch")
            && request.variables["query"].as_str()?.contains("is:open")
        {
            json!([{"__typename":"Issue", "title":"Fix wheels", "number":7,
                    "state":"OPEN", "repository":{"nameWithOwner":"acme/app"}}])
        } else {
            json!([])
        };
        Some(FakeResponse::graphql_data(
            json!({"search":{"nodes":nodes}}),
        ))
    });
    let results = search_series(&fake, &["#", "#7"]).await;
    assert_eq!(results[1]["entries"][0]["title"], "Fix wheels");
    assert!(
        fake.graphql_requests()
            .iter()
            .all(|r| !is(r, "ComposerReference"))
    );
}

#[tokio::test]
async fn the_composer_learns_its_scope_before_searching_without_a_github_query() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let result = suggestions(&fake, "").await;
    assert_eq!(result["repository"], "acme/app");
    assert!(
        result["hosts"]
            .as_array()
            .unwrap()
            .contains(&json!("github.com"))
    );
    assert_eq!(result["entries"], json!([]));
    assert!(fake.graphql_requests().is_empty());
}

#[tokio::test]
async fn recent_open_issues_and_prs_share_the_upstream_scope() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql(FakeResponse::graphql_data(json!({"search": {"nodes": [
        {
            "__typename": "PullRequest", "title": "Update", "number": 12,
            "prState": "OPEN", "repository": {"nameWithOwner": "Acme/App"}
        },
        {
            "__typename": "Issue", "title": "Bug", "number": 7,
            "state": "OPEN", "repository": {"nameWithOwner": "Acme/App"}
        }
    ]}})));
    let result = suggestions(&fake, "#").await;
    assert_eq!(result["repository"], "acme/app");
    assert_eq!(
        result["entries"][0]["url"],
        "https://github.com/acme/app/pull/12"
    );
    assert_eq!(
        result["entries"][1]["url"],
        "https://github.com/acme/app/issues/7"
    );
    let requests = fake.graphql_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].variables["query"],
        "repo:acme/app is:open sort:updated-desc"
    );
}

#[tokio::test]
async fn a_search_suggests_every_result_github_was_asked_for() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let nodes: Vec<_> = (1..=30)
        .map(|number| {
            json!({
                "__typename": "Issue", "title": "Bug", "number": number,
                "state": "OPEN", "repository": {"nameWithOwner": "acme/app"}
            })
        })
        .collect();
    fake.on_graphql(FakeResponse::graphql_data(
        json!({"search": {"nodes": nodes}}),
    ));
    let result = suggestions(&fake, "#").await;
    assert_eq!(result["entries"].as_array().unwrap().len(), 30);
    let requests = fake.graphql_requests();
    assert_eq!(requests.len(), 1, "one search answers them all");
    assert_eq!(requests[0].variables["first"], 30);
}

#[tokio::test]
async fn a_qualified_exact_number_precedes_open_then_closed_title_matches() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql_request(|request| {
        if is(request, "ComposerReference") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": {"issueOrPullRequest": {
                    "__typename": "PullRequest", "title": "Ship",
                    "number": 9, "prState": "MERGED"
                }}
            })));
        }
        let nodes = json!([
            {
                "__typename": "Issue", "title": "9 crashes", "number": 1,
                "state": "CLOSED", "repository": {"nameWithOwner": "other/tools"}
            },
            {
                "__typename": "Issue", "title": "9 bugs", "number": 2,
                "state": "OPEN", "repository": {"nameWithOwner": "other/tools"}
            }
        ]);
        is(request, "ComposerSearch")
            .then(|| FakeResponse::graphql_data(json!({"search": {"nodes": nodes}})))
    });
    let result = suggestions(&fake, "other/tools#9").await;
    assert_eq!(result["repository"], "acme/app");
    assert_eq!(
        result["entries"][0]["url"],
        "https://github.com/other/tools/pull/9"
    );
    assert_eq!(result["entries"][0]["state"], "merged");
    assert_eq!(result["entries"][0]["item"]["pull_request"]["number"], 9);
    assert_eq!(result["entries"][1]["item"]["issue"]["key"], "2");
    assert_eq!(result["entries"][1]["display_key"], "#2");
    assert_eq!(result["entries"][2]["item"]["issue"]["key"], "1");
    let requests = fake.graphql_requests();
    let exact = requests
        .iter()
        .find(|r| is(r, "ComposerReference"))
        .unwrap();
    assert_eq!(
        exact.variables,
        json!({"owner":"other","name":"tools","number":9})
    );
}

#[tokio::test]
async fn title_search_inherits_the_owner_and_cannot_add_repositories() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql(FakeResponse::graphql_data(json!({"search":{"nodes":[]}})));
    let result = suggestions(&fake, "tools#auth repo:other/app").await;
    assert_eq!(result["entries"], json!([]));
    assert_eq!(
        fake.graphql_requests()[0].variables["query"],
        "repo:acme/tools in:title \"auth\" \"repo:other/app\""
    );
}
