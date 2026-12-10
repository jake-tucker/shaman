//! Listing issues: one Workspace's scopes searched one by one, many
//! Workspaces' fifty repositories to a search; each part going on from a
//! cursor of its own and failing alone; and typed words never read as
//! GitHub's search syntax.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use reqwest::Method;
use serde_json::{Value, json};
use shaman::{
    forge::Priority,
    issues::{IssueTrackerService, ListGrouping, ListQuery},
    protocol::{
        CommentOnIssueRequest, IssueErrorKind, IssueFilter, IssueListRequest, IssueScopeRef,
    },
};

use super::fixture::{Fixture, is, issue, issue_node, planning_status, repository, scope};
use crate::support::fake_github::{FakeResponse, GraphqlRequest};

/// The repositories a search names, by its `repo:` qualifiers.
fn searched(request: &GraphqlRequest) -> Vec<String> {
    request.variables["query"]
        .as_str()
        .unwrap_or_default()
        .split(' ')
        .filter_map(|term| term.strip_prefix("repo:"))
        .map(str::to_owned)
        .collect()
}

/// Answers every search with an issue of its first repository, numbered
/// by how many repositories it names, with a next page where `more` says.
fn answer_searches(
    fixture: &Fixture,
    more: impl Fn(&GraphqlRequest) -> Option<&'static str> + Send + Sync + 'static,
) {
    fixture.fake.on_graphql_request(move |request| {
        if !is(request, "IssueSearch") {
            return None;
        }
        let repositories = searched(request);
        if repositories.iter().any(|repository| repository == "broken/repo") {
            return Some(FakeResponse::json(json!({
                "data": null,
                "errors": [{ "type": "FORBIDDEN", "message": "Resource protected by organization SAML enforcement." }],
            })));
        }
        let first = repositories.first().cloned().unwrap_or_default();
        let next = more(request);
        Some(FakeResponse::graphql_data(json!({
            "viewer": { "login": "octocat" },
            "search": {
                "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
                "nodes": [
                    issue_node(&first, repositories.len() as u64, "OPEN", None),
                    { "__typename": "PullRequest" },
                ],
            },
        })))
    })
    .on_graphql_field("repository", |_, _| json!({ "hasIssuesEnabled": true }));
}

fn searches(fixture: &Fixture) -> Vec<GraphqlRequest> {
    fixture
        .fake
        .graphql_requests()
        .into_iter()
        .filter(|request| is(request, "IssueSearch"))
        .collect()
}

#[tokio::test]
async fn one_workspace_is_searched_scope_by_scope_and_each_fails_alone() {
    let fixture = Fixture::new().await;
    answer_searches(&fixture, |_| None);
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[
            ("upstream", "https://github.com/acme/widgets"),
            ("origin", "https://github.com/broken/repo"),
        ],
    )]);
    let listing = trackers
        .list(&IssueListRequest::default(), Priority::Interactive)
        .await;
    let mut asked = searches(&fixture).iter().map(searched).collect::<Vec<_>>();
    asked.sort();
    assert_eq!(asked, [vec!["acme/widgets"], vec!["broken/repo"]]);
    // The scope GitHub refused is named among the errors, and the other's
    // issues stand.
    assert_eq!(listing.entries.len(), 1, "{listing:?}");
    assert_eq!(listing.entries[0].issue.scope, "acme/widgets");
    assert!(listing.entries[0].writable);
    assert_eq!(listing.errors.len(), 1);
    assert_eq!(listing.errors[0].scopes, ["broken/repo"]);
    assert_eq!(listing.errors[0].kind, IssueErrorKind::Forbidden);
    assert_eq!(listing.trackers.len(), 1);
}

#[tokio::test]
async fn many_workspaces_are_searched_together_and_each_chunk_goes_on_from_its_own_cursor() {
    let fixture = Fixture::new().await;
    // Only the chunk of fifty has more to read.
    answer_searches(&fixture, |request| {
        (searched(request).len() == 50 && request.variables["after"].is_null()).then_some("page-2")
    });
    let scopes = (0..51)
        .map(|at| scope(&format!("acme/repo{at:02}")))
        .collect::<Vec<IssueScopeRef>>();
    let filter = IssueFilter::default();
    let no_cursors = BTreeMap::new();
    let first = fixture
        .issues
        .list(
            ListQuery {
                scopes: &scopes,
                filter: &filter,
                cursors: &no_cursors,
                page_size: 30,
                grouping: ListGrouping::Batched,
            },
            Priority::Interactive,
        )
        .await;
    let mut sizes = searches(&fixture)
        .iter()
        .map(|request| searched(request).len())
        .collect::<Vec<_>>();
    sizes.sort_unstable();
    assert_eq!(sizes, [1, 50]);
    assert_eq!(first.entries.len(), 2);
    assert!(first.errors.is_empty());
    assert_eq!(first.next_cursors.len(), 1, "{:?}", first.next_cursors);
    let (key, cursor) = first.next_cursors.iter().next().unwrap();
    assert_eq!(cursor, "page-2");
    assert!(key.starts_with("github:github.com:"), "{key}");

    // The next page reads only the chunk whose cursor was handed back.
    let second = fixture
        .issues
        .list(
            ListQuery {
                scopes: &scopes,
                filter: &filter,
                cursors: &first.next_cursors,
                page_size: 30,
                grouping: ListGrouping::Batched,
            },
            Priority::Interactive,
        )
        .await;
    let asked = searches(&fixture);
    assert_eq!(asked.len(), 3);
    let last = asked.last().unwrap();
    assert_eq!(searched(last).len(), 50);
    assert_eq!(last.variables["after"], "page-2");
    assert_eq!(second.entries.len(), 1);
    assert!(second.next_cursors.is_empty());
}

#[tokio::test]
async fn a_chunk_github_refuses_fails_alone() {
    let fixture = Fixture::new().await;
    answer_searches(&fixture, |_| None);
    let mut scopes = (0..50)
        .map(|at| scope(&format!("acme/repo{at:02}")))
        .collect::<Vec<_>>();
    scopes.push(scope("broken/repo"));
    let filter = IssueFilter::default();
    let cursors = BTreeMap::new();
    let listing = fixture
        .issues
        .list(
            ListQuery {
                scopes: &scopes,
                filter: &filter,
                cursors: &cursors,
                page_size: 30,
                grouping: ListGrouping::Batched,
            },
            Priority::Interactive,
        )
        .await;
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.errors.len(), 1);
    assert_eq!(listing.errors[0].scopes, ["broken/repo"]);
}

#[tokio::test]
async fn two_workspaces_share_one_search_and_typed_words_stay_words() {
    let fixture = Fixture::new().await;
    answer_searches(&fixture, |_| None);
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![
        repository(
            &directory.path().join("a"),
            "a",
            &[("origin", "https://github.com/acme/widgets")],
        ),
        repository(
            &directory.path().join("b"),
            "b",
            &[("origin", "https://github.com/acme/gadgets")],
        ),
    ]);
    let request = IssueListRequest {
        filter: IssueFilter {
            text: "crash repo:other/x is:closed \"quote\"".into(),
            labels: vec!["needs triage".into()],
            ..IssueFilter::default()
        },
        ..IssueListRequest::default()
    };
    trackers.list(&request, Priority::Interactive).await;
    let asked = searches(&fixture);
    assert_eq!(asked.len(), 1);
    let query = asked[0].variables["query"].as_str().unwrap();
    assert_eq!(searched(&asked[0]), ["acme/gadgets", "acme/widgets"]);
    assert!(query.contains("label:\"needs triage\""), "{query}");
    assert!(
        query.ends_with("\"crash\" \"repo:other/x\" \"is:closed\" \"quote\""),
        "{query}"
    );
    assert!(!query.contains(" repo:other/x"), "{query}");
    assert!(query.starts_with("is:issue is:open "), "{query}");
    let _: &Value = &asked[0].variables["first"];
}

#[tokio::test]
async fn a_listing_github_will_not_read_again_stands_as_last_read_and_says_why() {
    let fixture = Fixture::new().await;
    answer_searches(&fixture, |_| None);
    let silent = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&silent);
    fixture.fake.on_graphql_request(move |request| {
        (asked.load(Ordering::SeqCst) && is(request, "IssueSearch"))
            .then(|| FakeResponse::status(502))
    });
    fixture.fake.on(
        Method::POST,
        "/repos/acme/widgets/issues/1/comments",
        FakeResponse::status(201).with_json(json!({
            "node_id": "IC_9", "body": "Hello", "created_at": "2026-01-01T00:00:00Z",
        })),
    );
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[("origin", "https://github.com/acme/widgets")],
    )]);
    let request = IssueListRequest::default();
    let first = trackers.list(&request, Priority::Interactive).await;
    assert_eq!(first.entries.len(), 1);
    assert_eq!(first.trackers[0].viewer_login.as_deref(), Some("octocat"));
    assert!(first.errors.is_empty());

    // A write makes what was listed stale, and GitHub then goes silent.
    fixture
        .issues
        .comment(
            &CommentOnIssueRequest {
                issue: issue("acme/widgets", 1),
                body: "Hello".into(),
                audience: None,
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    silent.store(true, Ordering::SeqCst);
    let stale = trackers.list(&request, Priority::Interactive).await;
    assert_eq!(stale.entries, first.entries);
    assert_eq!(stale.errors.len(), 1);
    assert_eq!(stale.errors[0].kind, IssueErrorKind::UpstreamUnavailable);
    assert_eq!(stale.errors[0].scopes, ["acme/widgets"]);
}

#[tokio::test]
async fn planning_statuses_are_listed_where_offered_and_listed_without_where_refused() {
    for refuses in [false, true] {
        let fixture = Fixture::new().await;
        if refuses {
            fixture.fake.reject_planning_statuses();
        }
        fixture
            .fake
            .on_graphql_request(|request| {
                is(request, "IssueSearch").then(|| {
                    let mut node = issue_node("acme/widgets", 1, "OPEN", None);
                    if request.query.contains("PlanningStatus") {
                        node["status"] = planning_status("In progress", "started", "OPEN", None);
                    }
                    FakeResponse::graphql_data(json!({ "search": { "nodes": [node] } }))
                })
            })
            .on_graphql_field("repository", |_, _| json!({ "hasIssuesEnabled": true }));
        let directory = tempfile::tempdir().unwrap();
        let trackers = fixture.trackers(vec![repository(
            directory.path(),
            "w",
            &[("origin", "https://github.com/acme/widgets")],
        )]);
        let listing = trackers
            .list(&IssueListRequest::default(), Priority::Interactive)
            .await;
        assert!(listing.errors.is_empty(), "{:?}", listing.errors);
        assert_eq!(
            listing.entries[0].state.name,
            if refuses { "Open" } else { "In progress" }
        );
        assert_eq!(searches(&fixture).len(), if refuses { 2 } else { 1 });
    }
}
