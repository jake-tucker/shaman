//! Writing issues, guarded against what GitHub answers as success yet does
//! not do: a pull request patched as an issue, labels and assignees dropped
//! without a word, and a closed issue's reason left as it was.

use reqwest::Method;
use serde_json::json;
use shaman::{
    forge::Priority,
    issues::IssueTrackerService,
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, IssueErrorKind, IssueReactionKind,
        IssueReactionRequest, SetIssueStateRequest, UpdateIssueRequest,
    },
};

use super::fixture::{Fixture, detail_answer, is, issue, issue_node, scope};
use crate::support::fake_github::FakeResponse;

const PATH: &str = "/repos/acme/widgets/issues/7";

/// Has the fake answer #7 of `acme/widgets` as `kind` — `Issue` or
/// `PullRequest` — standing as `state` for `reason`.
fn answer_issue(
    fixture: &Fixture,
    kind: &'static str,
    state: &'static str,
    reason: Option<&'static str>,
) {
    fixture.fake.on_graphql_request(move |request| {
        if is(request, "IssueNodeKind") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": { "issueOrPullRequest": { "__typename": kind } },
            })));
        }
        is(request, "IssueDetail")
            .then(|| detail_answer(issue_node("acme/widgets", 7, state, reason), "WRITE"))
    });
}

fn update(labels: Option<Vec<&str>>, assignees: Option<Vec<&str>>) -> UpdateIssueRequest {
    UpdateIssueRequest {
        issue: issue("acme/widgets", 7),
        title: Some("Renamed".into()),
        body: None,
        labels: labels.map(|labels| labels.into_iter().map(str::to_owned).collect()),
        assignees: assignees.map(|people| people.into_iter().map(str::to_owned).collect()),
    }
}

#[tokio::test]
async fn a_pull_request_is_never_patched_as_an_issue() {
    let fixture = Fixture::new().await;
    answer_issue(&fixture, "PullRequest", "OPEN", None);
    let refused = fixture
        .issues
        .update(&update(None, None), Priority::Interactive)
        .await
        .unwrap_err();
    assert_eq!(refused.kind, IssueErrorKind::InvalidInput);
    assert!(
        refused.message.contains("pull request"),
        "{}",
        refused.message
    );
    assert_eq!(fixture.fake.rest_calls_to(Method::PATCH, PATH), 0);
}

#[tokio::test]
async fn labels_and_assignees_github_silently_drops_are_refused() {
    let fixture = Fixture::new().await;
    answer_issue(&fixture, "Issue", "OPEN", None);
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(json!({
            "number": 7,
            "labels": [{ "name": "Bug" }],
            "assignees": [],
        })),
    );
    let refused = fixture
        .issues
        .update(
            &update(Some(vec!["bug", "triage"]), Some(vec!["octocat"])),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.kind, IssueErrorKind::SilentWriteRejected);
    assert!(refused.message.contains("triage") && refused.message.contains("octocat"));
    let patched = fixture.fake.requests_to_path(PATH);
    assert_eq!(patched.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&patched[0].body).unwrap();
    assert_eq!(
        body,
        json!({ "title": "Renamed", "labels": ["bug", "triage"], "assignees": ["octocat"] })
    );

    // Taken whole, the issue is read afresh and answered.
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(json!({ "number": 7, "labels": [{ "name": "bug" }], "assignees": [] })),
    );
    let detail = fixture
        .issues
        .update(&update(Some(vec!["bug"]), None), Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(detail.summary.display_key, "#7");
}

#[tokio::test]
async fn closing_a_closed_issue_another_way_github_ignores_asks_for_a_reopen() {
    let fixture = Fixture::new().await;
    answer_issue(&fixture, "Issue", "CLOSED", Some("COMPLETED"));
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(json!({ "number": 7, "state": "closed", "state_reason": "completed" })),
    );
    let refused = fixture
        .issues
        .set_state(
            &SetIssueStateRequest {
                issue: issue("acme/widgets", 7),
                state: "not planned".into(),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.kind, IssueErrorKind::ReopenRequired);
    let patched = fixture.fake.requests_to_path(PATH);
    let body: serde_json::Value = serde_json::from_slice(&patched[0].body).unwrap();
    assert_eq!(
        body,
        json!({ "state": "closed", "state_reason": "not_planned" })
    );

    // A state the issue does not offer is refused before anything is
    // written.
    let unknown = fixture
        .issues
        .set_state(
            &SetIssueStateRequest {
                issue: issue("acme/widgets", 7),
                state: "Shipped".into(),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(unknown.kind, IssueErrorKind::InvalidInput);
    assert_eq!(fixture.fake.rest_calls_to(Method::PATCH, PATH), 1);

    // Reopening it is taken.
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(json!({ "number": 7, "state": "open", "state_reason": "reopened" })),
    );
    fixture
        .issues
        .set_state(
            &SetIssueStateRequest {
                issue: issue("acme/widgets", 7),
                state: "Open".into(),
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    let patched = fixture.fake.requests_to_path(PATH);
    let body: serde_json::Value = serde_json::from_slice(&patched[1].body).unwrap();
    assert_eq!(body, json!({ "state": "open", "state_reason": "reopened" }));
}

#[tokio::test]
async fn an_issue_is_filed_commented_on_and_reacted_to() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        if is(request, "AddIssueReaction") {
            assert_eq!(request.variables["subject"], "I_8");
            assert_eq!(request.variables["content"], "HEART");
            return Some(FakeResponse::graphql_data(json!({
                "addReaction": { "subject": { "reactionGroups": [
                    { "content": "HEART", "viewerHasReacted": true, "reactors": { "totalCount": 1 } },
                ] } },
            })));
        }
        is(request, "IssueDetail")
            .then(|| detail_answer(issue_node("acme/widgets", 8, "OPEN", None), "WRITE"))
    });
    fixture
        .fake
        .on(
            Method::POST,
            "/repos/acme/widgets/issues",
            FakeResponse::json(json!({ "number": 8 })),
        )
        .on(
            Method::POST,
            "/repos/acme/widgets/issues/8/comments",
            FakeResponse::json(json!({
                "id": 1, "node_id": "IC_9", "body": "On it",
                "user": { "login": "octocat", "node_id": "U_1" },
                "created_at": "2026-01-02T00:00:00Z", "html_url": "https://github.com/acme/widgets/issues/8#issuecomment-1",
            })),
        );
    let created = fixture
        .issues
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: " Widgets wobble ".into(),
                body: "They do.".into(),
                labels: vec!["bug".into()],
                assignees: Vec::new(),
                session_id: None,
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(created.summary.issue, issue("acme/widgets", 8));
    let filed = fixture.fake.requests_to_path("/repos/acme/widgets/issues");
    let body: serde_json::Value = serde_json::from_slice(&filed[0].body).unwrap();
    assert_eq!(
        body,
        json!({ "title": "Widgets wobble", "body": "They do.", "labels": ["bug"] })
    );

    let comment = fixture
        .issues
        .comment(
            &CommentOnIssueRequest {
                issue: issue("acme/widgets", 8),
                body: "On it".into(),
                audience: None,
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(comment.id, "IC_9");
    assert_eq!(comment.author.unwrap().login, "octocat");

    let reactions = fixture
        .issues
        .react(
            &IssueReactionRequest {
                issue: issue("acme/widgets", 8),
                comment_id: None,
                reaction: IssueReactionKind::Heart,
                add: true,
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(reactions.reactions.len(), 1);
    assert_eq!(reactions.reactions[0].kind, IssueReactionKind::Heart);
    assert!(reactions.reactions[0].viewer_reacted);
}
