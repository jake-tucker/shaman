//! Which Issue Scopes a Workspace derives: its `upstream` first, a distinct
//! `origin` on the same host beside it, remotes on hosts turned off or
//! unknown left out, and a fork that takes no issues marked so and listed
//! no issues of.

use serde_json::json;
use shaman::{
    forge::Priority,
    issues::IssueTrackerService,
    protocol::{ForgeHostConfig, IssueListRequest},
};

use super::fixture::{Fixture, argument, detail_answer, is, issue, issue_node, repository, scope};

/// Has the fake say every repository takes issues but those owned by `me`.
fn forks_take_no_issues(fixture: &Fixture) {
    fixture
        .fake
        .on_graphql_field("repository", |field, variables| {
            let owner = argument(field, variables, "owner");
            json!({ "hasIssuesEnabled": owner != "me" })
        });
}

#[tokio::test]
async fn upstream_is_primary_and_a_same_host_origin_secondary() {
    let fixture = Fixture::new().await;
    forks_take_no_issues(&fixture);
    let directory = tempfile::tempdir().unwrap();
    let repositories = vec![
        repository(
            &directory.path().join("fork"),
            "fork",
            &[
                ("origin", "https://github.com/me/Widgets.git"),
                ("upstream", "git@github.com:Acme/Widgets.git"),
            ],
        ),
        // An `origin` on another host than its `upstream` is no scope of it.
        repository(
            &directory.path().join("elsewhere"),
            "elsewhere",
            &[
                ("upstream", "https://github.com/acme/gadgets"),
                ("origin", "https://gitlab.com/me/gadgets.git"),
            ],
        ),
        // `origin` is primary where there is no `upstream`.
        repository(
            &directory.path().join("plain"),
            "plain",
            &[
                ("origin", "git@github-work:acme/tools.git"),
                ("mirror", "https://github.com/acme/mirror.git"),
            ],
        ),
        // A remote on a host Shaman does not reach as GitHub is none.
        repository(
            &directory.path().join("gitlab"),
            "gitlab",
            &[("origin", "https://gitlab.com/acme/other.git")],
        ),
    ];
    let scopes = fixture
        .issues
        .scopes(&repositories, Priority::Interactive)
        .await;
    let derived = scopes
        .iter()
        .map(|entry| {
            (
                entry.workspace_id.0.as_str(),
                entry.scope.scope.as_str(),
                entry.primary,
                entry.remote.as_deref(),
                entry.issues_enabled,
                entry.writable,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        derived,
        [
            (
                "fork",
                "acme/widgets",
                true,
                Some("upstream"),
                Some(true),
                true
            ),
            (
                "fork",
                "me/widgets",
                false,
                Some("origin"),
                Some(false),
                true
            ),
            (
                "elsewhere",
                "acme/gadgets",
                true,
                Some("upstream"),
                Some(true),
                true
            ),
            (
                "plain",
                "acme/tools",
                true,
                Some("origin"),
                Some(true),
                true
            ),
        ]
    );
    // Each repository's issues were asked of GitHub at once, batched.
    assert_eq!(fixture.fake.graphql_batch_sizes(), [4]);
}

#[tokio::test]
async fn a_host_turned_off_derives_no_scopes() {
    let fixture = Fixture::new().await;
    forks_take_no_issues(&fixture);
    fixture.configure(
        "github.com",
        ForgeHostConfig {
            enabled: false,
            ..ForgeHostConfig::default()
        },
    );
    let directory = tempfile::tempdir().unwrap();
    let repositories = vec![repository(
        directory.path(),
        "w",
        &[("upstream", "https://github.com/acme/widgets")],
    )];
    let trackers = fixture.trackers(repositories);
    assert!(trackers.scopes().await.scopes.is_empty());
    assert!(fixture.fake.requests().is_empty());
}

#[tokio::test]
async fn a_fork_that_takes_no_issues_is_listed_none() {
    let fixture = Fixture::new().await;
    forks_take_no_issues(&fixture);
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[("origin", "https://github.com/me/widgets")],
    )]);
    let scopes = trackers.scopes().await;
    assert_eq!(scopes.scopes.len(), 1);
    assert_eq!(scopes.scopes[0].issues_enabled, Some(false));
    assert!(
        scopes
            .url_patterns
            .iter()
            .any(|pattern| pattern.pattern == "https://github.com/{scope}/issues/{key}")
    );
    let listing = trackers
        .list(&IssueListRequest::default(), Priority::Interactive)
        .await;
    assert!(listing.entries.is_empty() && listing.errors.is_empty());
    assert!(
        fixture
            .fake
            .graphql_requests()
            .iter()
            .all(|request| !request.query.contains("search(")),
        "a fork without issues is never searched"
    );
}

#[tokio::test]
async fn a_renamed_repositorys_scope_is_the_one_it_goes_by_now() {
    let fixture = Fixture::new().await;
    // Both remotes were added before the repository was renamed, or moved to
    // another owner: GitHub answers to either name, as it does to Git.
    fixture
        .fake
        .on_graphql_field(
            "repository",
            |_, _| json!({ "nameWithOwner": "Acme-Corp/Gadgets", "hasIssuesEnabled": true }),
        )
        .on_graphql_request(|request| {
            is(request, "IssueDetail")
                .then(|| detail_answer(issue_node("acme-corp/gadgets", 7, "OPEN", None), "WRITE"))
        });
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[
            ("upstream", "https://github.com/acme/widgets"),
            ("origin", "https://github.com/acme/gadgets"),
        ],
    )]);
    let scopes = trackers.scopes().await.scopes;
    assert_eq!(scopes.len(), 1, "one repository is one scope: {scopes:?}");
    assert_eq!(scopes[0].scope, scope("acme-corp/gadgets"));
    assert!(scopes[0].primary);
    // Asked for by its old name, the issue says where it is, and is the
    // Workspace's still.
    let detail = trackers
        .detail(&issue("acme/widgets", 7), false, Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(detail.summary.issue, issue("acme-corp/gadgets", 7));
    assert!(detail.summary.writable);
}
