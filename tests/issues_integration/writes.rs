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

use super::fixture::{
    Fixture, detail_answer, is, issue, issue_node, kind_answer, planning_answer, planning_status,
    repository, scope,
};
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
            return Some(if kind == "Issue" {
                kind_answer("acme/widgets", 7)
            } else {
                FakeResponse::graphql_data(json!({
                    "repository": { "issueOrPullRequest": { "__typename": kind } },
                }))
            });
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
        if is(request, "IssueNodeKind") {
            return Some(kind_answer("acme/widgets", 8));
        }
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

#[tokio::test]
async fn a_move_between_planning_statuses_is_made_by_the_statuss_id_and_never_by_rest() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        if is(request, "SetIssueStatus") {
            return Some(FakeResponse::graphql_data(json!({
                "setIssueStatus": { "clientMutationId": null },
            })));
        }
        if is(request, "IssuePlanningStatuses") {
            return Some(planning_answer(planning_status(
                "Todo", "planned", "OPEN", None,
            )));
        }
        is(request, "IssueDetail")
            .then(|| detail_answer(issue_node("acme/widgets", 7, "OPEN", None), "READ"))
    });
    // Both statuses are open, which REST has no way to tell apart.
    let moved = fixture
        .issues
        .set_state(
            &SetIssueStateRequest {
                issue: issue("acme/widgets", 7),
                state: "in progress".into(),
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert!(moved.viewer_permissions.can_set_state);
    let requests = fixture.fake.graphql_requests();
    let mutation = requests
        .iter()
        .find(|request| is(request, "SetIssueStatus"))
        .expect("the status is set by its id");
    assert_eq!(
        mutation.variables,
        json!({ "issue": "I_7", "status": "PS_started" })
    );
    assert_eq!(fixture.fake.rest_calls_to(Method::PATCH, PATH), 0);

    // Closing as a duplicate names no original, so GitHub is left to find
    // the status.
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(json!({ "number": 7, "state": "closed", "state_reason": "duplicate" })),
    );
    fixture
        .issues
        .set_state(
            &SetIssueStateRequest {
                issue: issue("acme/widgets", 7),
                state: "Duplicate".into(),
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(fixture.fake.rest_calls_to(Method::PATCH, PATH), 1);
}

#[tokio::test]
async fn a_reaction_reaches_only_a_comment_of_the_issue_named() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        if is(request, "IssueNodeKind") {
            return Some(kind_answer("acme/widgets", 7));
        }
        if is(request, "IssueCommentScope") {
            let of = if request.variables["comment"] == "IC_here" {
                "I_7"
            } else {
                "I_of_another_repository"
            };
            return Some(FakeResponse::graphql_data(json!({
                "node": { "__typename": "IssueComment", "issue": { "id": of } },
            })));
        }
        is(request, "AddIssueReaction").then(|| {
            FakeResponse::graphql_data(json!({
                "addReaction": { "subject": { "reactionGroups": [
                    { "content": "HEART", "viewerHasReacted": true, "reactors": { "totalCount": 1 } },
                ] } },
            }))
        })
    });
    let react = |comment: &str| IssueReactionRequest {
        issue: issue("acme/widgets", 7),
        comment_id: Some(comment.to_owned()),
        reaction: IssueReactionKind::Heart,
        add: true,
    };
    let refused = fixture
        .issues
        .react(&react("IC_elsewhere"), Priority::Interactive)
        .await
        .unwrap_err();
    assert_eq!(refused.kind, IssueErrorKind::InvalidInput);
    let mutations = || {
        fixture
            .fake
            .graphql_requests()
            .iter()
            .filter(|request| request.query.contains("mutation"))
            .count()
    };
    assert_eq!(mutations(), 0, "nothing elsewhere was written");
    let reacted = fixture
        .issues
        .react(&react("IC_here"), Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(reacted.reactions.len(), 1);
    assert_eq!(mutations(), 1);
}

#[tokio::test]
async fn an_issue_filed_but_not_read_back_is_answered_as_filed() {
    let fixture = Fixture::new().await;
    // GraphQL, a moment behind, does not know of the issue REST just made.
    fixture.fake.on_graphql_request(|request| {
        is(request, "IssueDetail")
            .then(|| FakeResponse::graphql_data(json!({ "repository": { "issue": null } })))
    });
    fixture.fake.on(
        Method::POST,
        "/repos/acme/widgets/issues",
        FakeResponse::status(201).with_json(json!({
            "number": 31, "title": "New", "body": "Words", "state": "open",
            "html_url": "https://github.com/acme/widgets/issues/31",
            "labels": [{ "name": "bug" }], "assignees": [], "user": { "login": "octocat" },
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
        })),
    );
    let filed = fixture
        .issues
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: "New".into(),
                body: "Words".into(),
                labels: vec!["bug".into()],
                assignees: Vec::new(),
                session_id: None,
            },
            Priority::Interactive,
        )
        .await
        .expect("a filed issue is never told as a failure, to be filed again");
    assert_eq!(filed.summary.issue, issue("acme/widgets", 31));
    assert_eq!(filed.summary.labels[0].name, "bug");
    assert_eq!(filed.body, "Words");
}

#[tokio::test]
async fn an_issue_transferred_out_of_the_workspace_is_written_by_no_route() {
    let fixture = Fixture::new().await;
    // #7 of the Workspace's repository has been transferred: GitHub answers
    // for its old number from the repository it lives in now.
    fixture
        .fake
        .on_graphql_request(|request| {
            if is(request, "IssueNodeKind") {
                return Some(kind_answer("elsewhere/private", 7));
            }
            if is(request, "IssuePlanningStatuses") {
                return Some(planning_answer(planning_status(
                    "Todo", "planned", "OPEN", None,
                )));
            }
            is(request, "IssueDetail")
                .then(|| detail_answer(issue_node("elsewhere/private", 7, "OPEN", None), "ADMIN"))
        })
        .on_graphql_field(
            "repository",
            |_, _| json!({ "nameWithOwner": "acme/widgets", "hasIssuesEnabled": true }),
        );
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[("origin", "https://github.com/acme/widgets")],
    )]);
    let seven = issue("acme/widgets", 7);
    let asked = Priority::Interactive;
    let react = |comment_id: Option<&str>| IssueReactionRequest {
        issue: seven.clone(),
        comment_id: comment_id.map(str::to_owned),
        reaction: IssueReactionKind::Heart,
        add: true,
    };
    // Its reader is told where it is, and that it is not theirs to change.
    let detail = trackers.detail(&seven, false, asked).await.unwrap();
    assert_eq!(detail.summary.issue.scope, "elsewhere/private");
    assert!(!detail.summary.writable);

    let move_to = |state: &str| SetIssueStateRequest {
        issue: seven.clone(),
        state: state.to_owned(),
    };
    let comment = CommentOnIssueRequest {
        issue: seven.clone(),
        body: "Hello".into(),
        audience: None,
    };
    let refusals = [
        trackers
            .update(&update(Some(vec!["bug"]), None), asked)
            .await
            .map(drop),
        // By a planning status's id, and by REST.
        trackers
            .set_state(&move_to("In progress"), asked)
            .await
            .map(drop),
        trackers
            .set_state(&move_to("Duplicate"), asked)
            .await
            .map(drop),
        trackers.comment(&comment, asked).await.map(drop),
        trackers.react(&react(None), asked).await.map(drop),
        trackers.react(&react(Some("IC_1")), asked).await.map(drop),
    ];
    for (at, refusal) in refusals.into_iter().enumerate() {
        let refusal = refusal.expect_err("a write left the Workspace");
        assert_eq!(refusal.kind, IssueErrorKind::ReadOnly, "{at}: {refusal}");
        assert!(refusal.message.contains("elsewhere/private"), "{refusal}");
    }
    for request in fixture.fake.requests() {
        let graphql = request.graphql.expect("no REST write was made");
        assert!(!graphql.query.contains("mutation"), "{}", graphql.query);
    }
}

#[tokio::test]
async fn an_issue_is_one_issue_however_its_number_is_spelled() {
    let fixture = Fixture::new().await;
    answer_issue(&fixture, "Issue", "OPEN", None);
    fixture.fake.on_graphql_field(
        "repository",
        |_, _| json!({ "nameWithOwner": "acme/widgets", "hasIssuesEnabled": true }),
    );
    fixture.fake.on(
        Method::POST,
        "/repos/acme/widgets/issues/7/comments",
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
    let spelled = |key: &str| scope("Acme/Widgets").issue(key);
    let details = || {
        fixture
            .fake
            .graphql_requests()
            .iter()
            .filter(|request| is(request, "IssueDetail"))
            .count()
    };
    for key in ["7", "#7", "007", "+7"] {
        let read = trackers
            .detail(&spelled(key), false, Priority::Interactive)
            .await
            .unwrap();
        assert_eq!(read.summary.issue, issue("acme/widgets", 7));
    }
    assert_eq!(details(), 1, "one issue is read once");

    // A write under one spelling leaves no stale answer under another.
    trackers
        .comment(
            &CommentOnIssueRequest {
                issue: spelled("#007"),
                body: "Hello".into(),
                audience: None,
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(details(), 1, "a comment asks no audiences GitHub never has");
    trackers
        .detail(&spelled("7"), false, Priority::Interactive)
        .await
        .unwrap();
    assert_eq!(details(), 2);
    assert_eq!(
        trackers
            .detail(&spelled("seven"), false, Priority::Interactive)
            .await
            .unwrap_err()
            .kind,
        IssueErrorKind::InvalidInput
    );
}
