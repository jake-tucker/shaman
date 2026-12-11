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
    time::Duration,
};

use reqwest::Method;
use serde_json::{Value, json};
use shaman::{
    forge::Priority,
    issues::{IssueTrackerService, ListGrouping, ListQuery},
    protocol::{
        CommentOnIssueRequest, IssueErrorKind, IssueFilter, IssueListRequest, IssueScopeRef,
    },
    server::ServerClock,
};

use super::fixture::{
    Fixture, is, issue, issue_node, kind_answer, planning_status, repository, scope,
};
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

/// A repository added between two pages is searched in another group than the
/// page's cursor was given of, which can go on from nowhere: what is listed is
/// read from its start again rather than ending there unsaid.
#[tokio::test]
async fn a_page_past_a_change_of_repositories_begins_again() {
    let fixture = Fixture::new().await;
    answer_searches(&fixture, |request| {
        request.variables["after"].is_null().then_some("page-2")
    });
    let filter = IssueFilter::default();
    let listed = async |scopes: &[IssueScopeRef], cursors: &BTreeMap<String, String>| {
        fixture
            .issues
            .list(
                ListQuery {
                    scopes,
                    filter: &filter,
                    cursors,
                    page_size: 30,
                    grouping: ListGrouping::Batched,
                },
                Priority::Interactive,
            )
            .await
    };
    let before = [scope("acme/one"), scope("acme/two")];
    let first = listed(&before, &BTreeMap::new()).await;
    let after = [scope("acme/one"), scope("acme/three"), scope("acme/two")];
    let second = listed(&after, &first.next_cursors).await;
    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert!(!second.entries.is_empty(), "it does not end unsaid");
    let stale = first.next_cursors.keys().cloned().collect::<Vec<_>>();
    assert_eq!(second.settled_cursors, stale, "and is not asked for again");
    let asked = searches(&fixture);
    let last = asked.last().unwrap();
    assert_eq!(searched(last).len(), 3);
    assert!(last.variables["after"].is_null(), "{:?}", last.variables);
    // And goes on from there as ever.
    listed(&after, &second.next_cursors).await;
    let asked = searches(&fixture);
    assert_eq!(asked.last().unwrap().variables["after"], "page-2");
}

/// One that begins again and cannot be read yet is begun again by the same
/// cursor, which is settled only once it was.
#[tokio::test]
async fn a_page_that_could_not_begin_again_is_asked_for_by_the_same_cursor() {
    let fixture = Fixture::new().await;
    answer_searches(&fixture, |_| None);
    let filter = IssueFilter::default();
    let stale = BTreeMap::from([("github:github.com:gone".to_owned(), "page-2".to_owned())]);
    for (scopes, settled) in [
        (vec![scope("acme/one"), scope("broken/repo")], 0),
        (vec![scope("acme/one"), scope("acme/two")], 1),
    ] {
        let listing = fixture
            .issues
            .list(
                ListQuery {
                    scopes: &scopes,
                    filter: &filter,
                    cursors: &stale,
                    page_size: 30,
                    grouping: ListGrouping::Batched,
                },
                Priority::Interactive,
            )
            .await;
        assert_eq!(listing.errors.is_empty(), settled == 1);
        assert_eq!(listing.settled_cursors.len(), settled);
    }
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
        if is(request, "IssueNodeKind") {
            return Some(kind_answer("acme/widgets", 1));
        }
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

/// What becomes of a listing's planning statuses, asked in a document apart.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Planned {
    Offered,
    /// Refused by a schema without them.
    Undefined,
    /// Met at the one issue's status, the rest of the answer standing.
    FailedAtOneIssue,
    /// Failed with an error that says nothing of them.
    Failed,
}

#[tokio::test]
async fn a_listing_asks_planning_statuses_apart_and_stands_whatever_becomes_of_them() {
    for planned in [
        Planned::Offered,
        Planned::Undefined,
        Planned::FailedAtOneIssue,
        Planned::Failed,
    ] {
        let (clock, hand) = ServerClock::manual();
        let fixture = Fixture::on_clock(clock).await;
        if planned == Planned::Undefined {
            fixture.fake.reject_planning_statuses();
        }
        fixture
            .fake
            .on_graphql_request(move |request| {
                if is(request, "IssueListPlanning") {
                    assert_eq!(request.variables["ids"], json!(["I_1", "I_2"]));
                    let refusal = |error: Value| {
                        FakeResponse::json(json!({ "data": null, "errors": [error] }))
                    };
                    return Some(match planned {
                        Planned::FailedAtOneIssue => FakeResponse::json(json!({
                            "data": { "nodes": [{ "id": "I_1", "status": null }, {
                                "id": "I_2",
                                "status": planning_status("In progress", "started", "OPEN", None),
                            }] },
                            "errors": [{
                                "type": "FORBIDDEN", "path": ["nodes", 0, "status"],
                                "message": "Not this one.",
                            }],
                        })),
                        Planned::Failed => refusal(json!({ "message": "Something went wrong." })),
                        _ => FakeResponse::graphql_data(json!({ "nodes": [
                            { "id": "I_1",
                              "status": planning_status("In progress", "started", "OPEN", None) },
                            { "id": "I_2",
                              "status": planning_status("In progress", "started", "OPEN", None) },
                        ] })),
                    });
                }
                is(request, "IssueSearch").then(|| {
                    let nodes =
                        [1, 2].map(|number| issue_node("acme/widgets", number, "OPEN", None));
                    FakeResponse::graphql_data(json!({ "search": { "nodes": nodes } }))
                })
            })
            .on_graphql_field("repository", |_, _| json!({ "hasIssuesEnabled": true }));
        let directory = tempfile::tempdir().unwrap();
        let trackers = fixture.trackers(vec![repository(
            directory.path(),
            "w",
            &[("origin", "https://github.com/acme/widgets")],
        )]);
        let list = async |text: &str| {
            let request = IssueListRequest {
                filter: IssueFilter {
                    text: text.to_owned(),
                    ..IssueFilter::default()
                },
                ..IssueListRequest::default()
            };
            trackers.list(&request, Priority::Interactive).await
        };
        let asked = || {
            fixture
                .fake
                .graphql_requests()
                .iter()
                .filter(|request| is(request, "IssueListPlanning"))
                .count()
        };
        let listing = list("one").await;
        assert!(
            listing.errors.is_empty(),
            "{planned:?}: {:?}",
            listing.errors
        );
        assert!(listing.entries[0].writable);
        // Most recently changed first, so #2 stands ahead of #1.
        let stands = listing
            .entries
            .iter()
            .map(|entry| entry.state.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            stands,
            match planned {
                Planned::Offered => ["In progress", "In progress"],
                Planned::FailedAtOneIssue => ["In progress", "Open"],
                Planned::Undefined | Planned::Failed => ["Open", "Open"],
            },
            "{planned:?}"
        );
        assert!(
            searches(&fixture)
                .iter()
                .all(|search| !search.query.contains("status")),
            "the listing itself names none"
        );
        // Only a schema refusing them is remembered, for ten minutes.
        let refused = planned == Planned::Undefined;
        assert_eq!(asked(), 1);
        list("two").await;
        assert_eq!(asked(), if refused { 1 } else { 2 }, "{planned:?}");
        hand.advance(Duration::from_secs(10 * 60 + 1));
        let before = asked();
        list("three").await;
        assert_eq!(asked(), before + 1, "{planned:?}");
    }
}
