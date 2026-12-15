//! Reading an issue whole: its labels, assignees and closing pull requests
//! read to the end, a pull request that only mentions it beside them; an
//! issue outside every Workspace read with credentials lent and never
//! written; and planning statuses asked apart, falling back where GitHub
//! refuses them and not asked again for ten minutes.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use shaman::{
    forge::Priority,
    issues::IssueTrackerService,
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, IssueErrorKind, IssueEventKind,
        IssueReactionKind, IssueReactionRequest, IssueStateCategory, IssueViewerPermissions,
        PullRequestState, SetIssueStateRequest, UpdateIssueRequest,
    },
    server::ServerClock,
};

use super::fixture::{
    Fixture, detail_answer, is, issue, issue_node, planning_answer, planning_status, scope,
};
use crate::support::fake_github::FakeResponse;

/// A page of a connection, `next` its end cursor where more follows.
fn page(nodes: Vec<Value>, next: Option<&str>) -> Value {
    json!({
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        "nodes": nodes,
    })
}

fn pull(repository: &str, number: u64) -> Value {
    json!({
        "number": number,
        "title": format!("Pull {number}"),
        "url": format!("https://github.com/{repository}/pull/{number}"),
        "state": "MERGED",
        "repository": { "nameWithOwner": repository },
    })
}

/// Only a timeline holds which pull requests mention an issue, so they are read
/// of it, whoever does not ask for the rest.
#[tokio::test]
async fn pulls_that_mention_an_issue_are_read_without_its_timeline() {
    let fixture = Fixture::new().await;
    let mut node = issue_node("acme/widgets", 7, "OPEN", None);
    node["mentions"] = json!({ "nodes": [
        { "__typename": "CrossReferencedEvent", "source": pull_source("other/fork", 3) },
    ] });
    fixture.fake.on_graphql_request(move |request| {
        is(request, "IssueDetail").then(|| {
            assert_eq!(request.variables["timeline"], false);
            assert!(request.query.contains("mentions: timelineItems("));
            detail_answer(node.clone(), "WRITE")
        })
    });
    let detail = fixture
        .issues
        .detail(&issue("acme/widgets", 7), false, Priority::Interactive)
        .await
        .unwrap();
    assert!(detail.timeline.is_empty());
    let mentioned = &detail.linked_pull_requests;
    assert_eq!(mentioned.len(), 1, "{mentioned:?}");
    assert_eq!(mentioned[0].display_key, "other/fork#3");
    assert!(!mentioned[0].closes_issue);
}

#[tokio::test]
async fn labels_assignees_and_closing_pulls_are_read_to_the_end() {
    let fixture = Fixture::new().await;
    let mut node = issue_node("acme/widgets", 7, "OPEN", None);
    node["labels"] = page(
        vec![json!({ "name": "bug", "color": "ff0000" })],
        Some("L1"),
    );
    node["assignees"] = page(vec![json!({ "id": "U_1", "login": "octocat" })], Some("A1"));
    node["closedByPullRequestsReferences"] = page(vec![pull("acme/widgets", 10)], Some("P1"));
    node["timelineItems"] = json!({ "nodes": [
        { "__typename": "LabeledEvent", "actor": { "login": "octocat" },
          "createdAt": "2026-01-02T00:00:00Z", "label": { "name": "bug" } },
        { "__typename": "CrossReferencedEvent", "actor": { "login": "hubot" },
          "createdAt": "2026-01-03T00:00:00Z", "source": pull_source("acme/widgets", 10) },
        { "__typename": "CrossReferencedEvent", "actor": { "login": "hubot" },
          "createdAt": "2026-01-04T00:00:00Z", "source": pull_source("other/fork", 3) },
        { "__typename": "MilestonedEvent", "actor": { "login": "octocat" },
          "createdAt": "2026-01-05T00:00:00Z" },
    ] });
    node["comments"] = json!({
        "totalCount": 150,
        "pageInfo": { "hasPreviousPage": true, "startCursor": "C0" },
        "nodes": [{ "id": "IC_1", "body": "First!", "createdAt": "2026-01-02T00:00:00Z",
                    "author": { "login": "octocat" }, "reactionGroups": [] }],
    });
    fixture.fake.on_graphql_request(move |request| {
        if is(request, "IssueDetail") {
            return Some(detail_answer(node.clone(), "WRITE"));
        }
        if !is(request, "IssueConnectionPage") {
            return None;
        }
        let issue = if request.query.contains("labels(first: 100, after: $after") {
            match request.variables["after"].as_str() {
                Some("L1") => {
                    json!({ "labels": page(vec![json!({ "name": "triage" })], Some("L2")) })
                }
                _ => json!({ "labels": page(vec![json!({ "name": "p1" })], None) }),
            }
        } else if request.query.contains("assignees(first: 100") {
            json!({ "assignees": page(vec![json!({ "id": "U_2", "login": "hubot" })], None) })
        } else {
            json!({ "closedByPullRequestsReferences": page(vec![pull("acme/widgets", 11)], None) })
        };
        Some(FakeResponse::graphql_data(
            json!({ "repository": { "issue": issue } }),
        ))
    });
    let detail = fixture
        .issues
        .detail(&issue("acme/widgets", 7), true, Priority::Interactive)
        .await
        .unwrap();
    let names = |labels: &[shaman::protocol::IssueLabel]| {
        labels
            .iter()
            .map(|label| label.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&detail.summary.labels), ["bug", "triage", "p1"]);
    assert_eq!(
        detail
            .summary
            .assignees
            .iter()
            .map(|user| user.login.as_str())
            .collect::<Vec<_>>(),
        ["octocat", "hubot"]
    );
    let pulls = detail
        .linked_pull_requests
        .iter()
        .map(|pull| (pull.display_key.as_str(), pull.closes_issue, pull.state))
        .collect::<Vec<_>>();
    // The closing pull request mentioned again stays closing; the one only
    // mentioning it stands beside them.
    assert_eq!(
        pulls,
        [
            ("#10", true, PullRequestState::Merged),
            ("#11", true, PullRequestState::Merged),
            ("other/fork#3", false, PullRequestState::Merged),
        ]
    );
    assert_eq!(detail.summary.display_key, "#7");
    assert_eq!(detail.summary.comment_count, 150);
    assert_eq!(detail.comments_cursor.as_deref(), Some("C0"));
    assert_eq!(detail.comments.len(), 1);
    // What Shaman has no kind for still shows as something somebody did.
    let kinds = detail.timeline.iter().map(|event| event.kind);
    assert!(kinds.eq([
        IssueEventKind::Labeled,
        IssueEventKind::Referenced,
        IssueEventKind::Referenced,
        IssueEventKind::Unknown,
    ]));
    let milestoned = detail.timeline.last().unwrap();
    assert_eq!(milestoned.actor.as_ref().unwrap().login, "octocat");
    assert!(milestoned.at > detail.timeline[0].at);
    let asked = fixture.fake.graphql_requests();
    let asked = asked
        .iter()
        .find(|request| is(request, "IssueDetail"))
        .unwrap();
    assert!(asked.query.contains("MILESTONED_EVENT"), "and is asked for");
    assert_eq!(detail.reactions.len(), 1);
    assert!(detail.viewer_permissions.can_label && detail.viewer_permissions.can_edit);
    assert_eq!(
        detail
            .states
            .iter()
            .map(|state| (state.name.as_str(), state.current))
            .collect::<Vec<_>>(),
        [
            ("Open", true),
            ("Completed", false),
            ("Not planned", false),
            ("Duplicate", false)
        ]
    );
    // Two more pages of labels, and one each of assignees and closing pull
    // requests.
    let operations = fixture
        .fake
        .graphql_requests()
        .iter()
        .filter(|request| is(request, "IssueConnectionPage"))
        .count();
    assert_eq!(operations, 4);
}

/// A pull request as a cross-reference names its source.
fn pull_source(repository: &str, number: u64) -> Value {
    let mut source = pull(repository, number);
    source["__typename"] = json!("PullRequest");
    source
}

#[tokio::test]
async fn an_issue_outside_every_workspace_is_read_with_lent_credentials_and_never_written() {
    let fixture = Fixture::new().await;
    let node = issue_node("elsewhere/project", 3, "OPEN", None);
    fixture.fake.on_graphql_request(move |request| {
        is(request, "IssueDetail").then(|| detail_answer(node.clone(), "ADMIN"))
    });
    let trackers = fixture.trackers(Vec::new());
    let outside = issue("elsewhere/project", 3);
    let resolved = trackers
        .resolve_url("https://github.com/Elsewhere/Project/issues/3")
        .await
        .unwrap();
    assert_eq!(resolved.issue, outside);
    assert!(!resolved.writable);
    let detail = trackers
        .detail(&outside, false, Priority::Interactive)
        .await
        .unwrap();
    assert!(!detail.summary.writable);
    assert_eq!(detail.viewer_permissions, IssueViewerPermissions::default());
    // Read with the user's own token, lent for reading alone.
    assert!(
        fixture
            .fake
            .authorizations()
            .iter()
            .all(|authorization| authorization.as_deref() == Some("Bearer ghp_token"))
    );

    let refusals = [
        trackers
            .create(
                &CreateIssueRequest {
                    scope: scope("elsewhere/project"),
                    title: "New".into(),
                    body: String::new(),
                    labels: Vec::new(),
                    assignees: Vec::new(),
                    session_id: None,
                    relationships: None,
                },
                Priority::Interactive,
            )
            .await
            .map(drop),
        trackers
            .update(
                &UpdateIssueRequest {
                    issue: outside.clone(),
                    title: Some("Renamed".into()),
                    body: None,
                    labels: None,
                    assignees: None,
                    relationships: None,
                },
                Priority::Interactive,
            )
            .await
            .map(drop),
        trackers
            .set_state(
                &SetIssueStateRequest {
                    issue: outside.clone(),
                    state: "Completed".into(),
                },
                Priority::Interactive,
            )
            .await
            .map(drop),
        trackers
            .comment(
                &CommentOnIssueRequest {
                    issue: outside.clone(),
                    body: "Hello".into(),
                    audience: None,
                },
                Priority::Interactive,
            )
            .await
            .map(drop),
        trackers
            .react(
                &IssueReactionRequest {
                    issue: outside.clone(),
                    comment_id: None,
                    reaction: IssueReactionKind::Heart,
                    add: true,
                },
                Priority::Interactive,
            )
            .await
            .map(drop),
    ];
    for refusal in refusals {
        assert_eq!(refusal.unwrap_err().kind, IssueErrorKind::ReadOnly);
    }
    // Nothing was written, nor asked of GitHub in order to write.
    for request in fixture.fake.requests() {
        assert!(
            request.method == Method::POST && request.graphql.is_some(),
            "{} {}",
            request.method,
            request.path
        );
        assert!(
            !request.graphql.as_ref().unwrap().query.contains("mutation"),
            "a mutation reached GitHub"
        );
    }
}

#[tokio::test]
async fn planning_statuses_github_refuses_fall_back_and_are_not_asked_again_for_ten_minutes() {
    let (clock, hand) = ServerClock::manual();
    let fixture = Fixture::on_clock(clock).await;
    fixture.fake.reject_planning_statuses();
    fixture.fake.on_graphql_request(|request| {
        is(request, "IssueDetail").then(|| {
            let number = request.variables["number"].as_u64().unwrap();
            detail_answer(
                issue_node("acme/widgets", number, "CLOSED", Some("NOT_PLANNED")),
                "READ",
            )
        })
    });
    let planning_asked = || {
        fixture
            .fake
            .graphql_requests()
            .iter()
            .filter(|request| request.query.contains("planningStatuses"))
            .count()
    };
    let detail = fixture
        .issues
        .detail(&issue("acme/widgets", 1), false, Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(planning_asked(), 1);
    assert_eq!(detail.summary.state.name, "Not planned");
    assert_eq!(detail.states.len(), 4);
    assert!(detail.states[2].current);

    // Within ten minutes another issue is read without asking again.
    hand.advance(Duration::from_secs(5 * 60));
    let detail = fixture
        .issues
        .detail(&issue("acme/widgets", 2), false, Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(detail.states.len(), 4);
    assert_eq!(planning_asked(), 1);

    // Past them, it is asked again.
    hand.advance(Duration::from_secs(5 * 60 + 1));
    fixture
        .issues
        .detail(&issue("acme/widgets", 3), false, Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(planning_asked(), 2);
}

#[tokio::test]
async fn planning_statuses_github_offers_stand_in_for_the_standard_states() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        if is(request, "IssuePlanningStatuses") {
            return Some(planning_answer(planning_status(
                "In progress",
                "started",
                "OPEN",
                None,
            )));
        }
        is(request, "IssueDetail")
            .then(|| detail_answer(issue_node("acme/widgets", 4, "OPEN", None), "WRITE"))
    });
    let detail = fixture
        .issues
        .detail(&issue("acme/widgets", 4), false, Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(detail.summary.state.name, "In progress");
    assert_eq!(
        detail
            .states
            .iter()
            .map(|state| (state.name.as_str(), state.category, state.current))
            .collect::<Vec<_>>(),
        [
            ("Todo", IssueStateCategory::Open, false),
            ("In progress", IssueStateCategory::Open, true),
            ("Done", IssueStateCategory::Closed, false),
            ("Duplicate", IssueStateCategory::Closed, false),
        ]
    );
    // Asked in a document of its own, never within the detail's.
    let requests = fixture.fake.graphql_requests();
    let detail_query = requests
        .iter()
        .find(|request| is(request, "IssueDetail"))
        .unwrap();
    assert!(!detail_query.query.contains("planningStatuses"));
}

#[tokio::test]
async fn many_issues_standing_is_read_in_one_batch_each_failing_alone() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_field("repository", |field, variables| {
        // Nested within the node, so read by the name its alias renames it.
        let alias = field.alias.as_deref().unwrap_or_default();
        let number = variables[format!("{alias}_number")].as_u64().unwrap();
        if number == 404 {
            json!({ "issue": null })
        } else {
            json!({ "issue": { "title": format!("Issue {number}"), "state": "CLOSED", "stateReason": "COMPLETED" } })
        }
    });
    let trackers = fixture.trackers(Vec::new());
    let statuses = trackers
        .statuses(
            &[
                issue("acme/widgets", 1),
                issue("acme/widgets", 404),
                issue("acme/gadgets", 2),
            ],
            Priority::Interactive,
        )
        .await;
    assert_eq!(fixture.fake.graphql_batch_sizes(), [3]);
    assert_eq!(statuses[0].title.as_deref(), Some("Issue 1"));
    assert_eq!(statuses[0].state.as_ref().unwrap().name, "Completed");
    assert_eq!(statuses[1].error, Some(IssueErrorKind::NotFound));
    assert_eq!(statuses[2].issue, issue("acme/gadgets", 2));
    assert!(statuses[2].error.is_none());
}

#[tokio::test]
async fn a_repository_without_planning_statuses_says_nothing_of_the_next() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        if is(request, "IssuePlanningStatuses") {
            // As GitHub answers where a repository has none.
            return Some(if request.variables["name"] == "plain" {
                FakeResponse::graphql_data(json!({
                    "repository": {
                        "planningStatuses": null,
                        "issue": { "viewerCanSetStatus": false, "status": null },
                    },
                }))
            } else {
                planning_answer(planning_status("Todo", "planned", "OPEN", None))
            });
        }
        is(request, "IssueDetail").then(|| {
            let repository = format!("acme/{}", request.variables["name"].as_str().unwrap());
            detail_answer(issue_node(&repository, 4, "OPEN", None), "WRITE")
        })
    });
    let state = async |name: &str| {
        fixture
            .issues
            .detail(&issue(name, 4), false, Priority::Interactive)
            .await
            .unwrap()
            .summary
            .state
            .name
    };
    assert_eq!(state("acme/plain").await, "Open");
    assert_eq!(state("acme/widgets").await, "Todo");
}

#[tokio::test]
async fn an_issue_url_on_a_host_turned_off_is_recognised_no_longer() {
    let fixture = Fixture::new().await;
    let trackers = fixture.trackers(Vec::new());
    let url = "https://github.com/acme/widgets/issues/3";
    assert!(trackers.resolve_url(url).await.is_ok());
    assert_eq!(trackers.scopes().await.url_patterns.len(), 1);
    fixture.configure(
        "github.com",
        shaman::protocol::ForgeHostConfig {
            enabled: false,
            ..Default::default()
        },
    );
    assert_eq!(
        trackers.resolve_url(url).await.unwrap_err().kind,
        IssueErrorKind::InvalidInput
    );
    assert!(trackers.scopes().await.url_patterns.is_empty());
}
