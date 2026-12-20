//! Writing issues, guarded against what GitHub answers as success yet does
//! not do: a pull request patched as an issue, labels and assignees dropped
//! without a word, and a closed issue's reason left as it was.

use reqwest::Method;
use serde_json::json;
use shaman::{
    forge::Priority,
    issues::IssueTrackerService,
    protocol::{
        CommentOnIssueRequest, CreateIssueRelationships, CreateIssueRequest, IssueChildOrder,
        IssueErrorKind, IssueParentChange, IssueReactionKind, IssueReactionRequest,
        SetIssueStateRequest, UpdateIssueRelationships, UpdateIssueRequest,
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
        relationships: None,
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
                relationships: None,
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
                relationships: None,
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

#[tokio::test]
async fn relationship_writes_are_held_to_writable_scopes_and_valid_inputs() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_field(
        "repository",
        |_, _| json!({ "nameWithOwner": "acme/widgets", "hasIssuesEnabled": true }),
    );
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[("origin", "https://github.com/acme/widgets")],
    )]);
    let own = issue("acme/widgets", 7);
    let outside = issue("other/repo", 9);

    // Every referenced scope (parent, sibling, blockers) must be writable.
    let read_only_updates = [
        UpdateIssueRelationships {
            parent: Some(IssueParentChange::Set {
                parent: outside.clone(),
                replace_parent: false,
            }),
            ..Default::default()
        },
        UpdateIssueRelationships {
            child_order: Some(IssueChildOrder::Before {
                sibling: outside.clone(),
            }),
            ..Default::default()
        },
        UpdateIssueRelationships {
            add_blocked_by: vec![outside.clone()],
            ..Default::default()
        },
        UpdateIssueRelationships {
            remove_blocked_by: vec![outside.clone()],
            ..Default::default()
        },
    ];
    for relationships in read_only_updates {
        let err = trackers
            .update(
                &UpdateIssueRequest {
                    issue: own.clone(),
                    title: None,
                    body: None,
                    labels: None,
                    assignees: None,
                    relationships: Some(relationships),
                },
                Priority::Interactive,
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, IssueErrorKind::ReadOnly, "{}", err.message);
    }

    let err = trackers
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: "Child".into(),
                body: String::new(),
                labels: Vec::new(),
                assignees: Vec::new(),
                session_id: None,
                relationships: Some(CreateIssueRelationships {
                    parent: Some(outside.clone()),
                    ..Default::default()
                }),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, IssueErrorKind::ReadOnly, "{}", err.message);

    // Invalid combinations are refused before asking GitHub.
    let invalid_updates = [
        UpdateIssueRelationships {
            parent: Some(IssueParentChange::Set {
                parent: own.clone(),
                replace_parent: false,
            }),
            ..Default::default()
        },
        UpdateIssueRelationships {
            add_blocked_by: vec![own.clone()],
            ..Default::default()
        },
        UpdateIssueRelationships {
            child_order: Some(IssueChildOrder::After {
                sibling: own.clone(),
            }),
            ..Default::default()
        },
        UpdateIssueRelationships {
            parent: Some(IssueParentChange::Clear),
            child_order: Some(IssueChildOrder::First),
            ..Default::default()
        },
        UpdateIssueRelationships {
            add_blocked_by: vec![issue("acme/widgets", 3)],
            remove_blocked_by: vec![scope("Acme/Widgets").issue("#003")],
            ..Default::default()
        },
        UpdateIssueRelationships {
            parent: Some(IssueParentChange::Unknown),
            ..Default::default()
        },
        UpdateIssueRelationships {
            child_order: Some(IssueChildOrder::Unknown),
            ..Default::default()
        },
    ];
    for relationships in invalid_updates {
        let err = trackers
            .update(
                &UpdateIssueRequest {
                    issue: own.clone(),
                    title: None,
                    body: None,
                    labels: None,
                    assignees: None,
                    relationships: Some(relationships),
                },
                Priority::Interactive,
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, IssueErrorKind::InvalidInput, "{}", err.message);
    }

    let err = trackers
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: "Child".into(),
                body: String::new(),
                labels: Vec::new(),
                assignees: Vec::new(),
                session_id: None,
                relationships: Some(CreateIssueRelationships {
                    parent: None,
                    child_order: Some(IssueChildOrder::First),
                    blocked_by: Vec::new(),
                }),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, IssueErrorKind::InvalidInput, "{}", err.message);
    assert_eq!(
        fixture
            .fake
            .rest_calls_to(Method::POST, "/repos/acme/widgets/issues"),
        0
    );
    assert_eq!(fixture.fake.rest_calls_to(Method::PATCH, PATH), 0);
}

#[tokio::test]
async fn parent_and_blocker_updates_are_guarded_and_idempotent() {
    use std::sync::{Arc, Mutex};

    let fixture = Fixture::new().await;
    #[derive(Default)]
    struct State {
        parent: Option<u64>,
        blockers: Vec<u64>,
        pr_numbers: Vec<u64>,
        transferred: Option<(u64, &'static str)>,
        mutations: Vec<String>,
    }
    let state = Arc::new(Mutex::new(State {
        parent: None,
        blockers: vec![2],
        pr_numbers: vec![99],
        transferred: Some((88, "other/repo")),
        mutations: Vec::new(),
    }));
    let s = Arc::clone(&state);
    fixture.fake.on_graphql_request(move |request| {
        let mut st = s.lock().unwrap();
        let number = request.variables["number"].as_u64();
        if is(request, "IssueNodeKind") {
            let n = number.unwrap();
            if st.pr_numbers.contains(&n) {
                return Some(FakeResponse::graphql_data(json!({
                    "repository": { "issueOrPullRequest": { "__typename": "PullRequest" } }
                })));
            }
            let repo = st
                .transferred
                .filter(|(tn, _)| *tn == n)
                .map_or("acme/widgets", |(_, r)| r);
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issueOrPullRequest": {
                        "__typename": "Issue",
                        "id": format!("I_{n}"),
                        "repository": { "nameWithOwner": repo },
                    }
                }
            })));
        }
        if is(request, "IssueParentState") {
            let parent = st.parent.map(|p| {
                json!({
                    "id": format!("I_{p}"),
                    "number": p,
                    "repository": { "nameWithOwner": "acme/widgets" },
                })
            });
            return Some(FakeResponse::graphql_data(json!({
                "repository": { "issue": { "parent": parent } }
            })));
        }
        if is(request, "IssueBlockedByIds") {
            let nodes: Vec<_> = st
                .blockers
                .iter()
                .map(|b| {
                    json!({
                        "id": format!("I_{b}"),
                        "number": b,
                        "repository": { "nameWithOwner": "acme/widgets" },
                    })
                })
                .collect();
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "blockedBy": {
                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": nodes,
                        }
                    }
                }
            })));
        }
        if is(request, "AddSubIssue") {
            let p: u64 = request.variables["parent"]
                .as_str()
                .unwrap()
                .strip_prefix("I_")
                .unwrap()
                .parse()
                .unwrap();
            let replace = request.variables["replace"].as_bool().unwrap();
            st.mutations.push(format!("addSubIssue:{p}:{replace}"));
            st.parent = Some(p);
            return Some(FakeResponse::graphql_data(json!({
                "addSubIssue": { "issue": { "id": format!("I_{p}") }, "subIssue": { "id": "I_7" } }
            })));
        }
        if is(request, "RemoveSubIssue") {
            let p = request.variables["parent"].as_str().unwrap().to_owned();
            st.mutations.push(format!("removeSubIssue:{p}"));
            st.parent = None;
            return Some(FakeResponse::graphql_data(json!({
                "removeSubIssue": { "issue": { "id": p }, "subIssue": { "id": "I_7" } }
            })));
        }
        if is(request, "AddBlockedBy") {
            let b: u64 = request.variables["blocker"]
                .as_str()
                .unwrap()
                .strip_prefix("I_")
                .unwrap()
                .parse()
                .unwrap();
            st.mutations.push(format!("addBlockedBy:{b}"));
            if !st.blockers.contains(&b) {
                st.blockers.push(b);
            }
            return Some(FakeResponse::graphql_data(json!({
                "addBlockedBy": { "issue": { "id": "I_7" }, "blockingIssue": { "id": format!("I_{b}") } }
            })));
        }
        if is(request, "RemoveBlockedBy") {
            let b: u64 = request.variables["blocker"]
                .as_str()
                .unwrap()
                .strip_prefix("I_")
                .unwrap()
                .parse()
                .unwrap();
            st.mutations.push(format!("removeBlockedBy:{b}"));
            st.blockers.retain(|existing| *existing != b);
            return Some(FakeResponse::graphql_data(json!({
                "removeBlockedBy": { "issue": { "id": "I_7" }, "blockingIssue": { "id": format!("I_{b}") } }
            })));
        }
        if is(request, "IssueDetail") {
            return Some(detail_answer(
                issue_node("acme/widgets", 7, "OPEN", None),
                "WRITE",
            ));
        }
        if is(request, "IssueRelationships") {
            let brief = |n: u64| {
                json!({
                    "number": n, "title": format!("Issue {n}"), "state": "OPEN",
                    "stateReason": null,
                    "url": format!("https://github.com/acme/widgets/issues/{n}"),
                    "repository": { "nameWithOwner": "acme/widgets" },
                })
            };
            let blockers: Vec<_> = st.blockers.iter().map(|&b| brief(b)).collect();
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "parent": st.parent.map(brief),
                        "issueDependenciesSummary": { "blockedBy": blockers.len() },
                        "subIssues": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                        "blockedBy": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": blockers },
                        "blocking": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                    }
                }
            })));
        }
        None
    });

    let update_rel = |rel: UpdateIssueRelationships| UpdateIssueRequest {
        issue: issue("acme/widgets", 7),
        title: None,
        body: None,
        labels: None,
        assignees: None,
        relationships: Some(rel),
    };

    // PR or transferred related issue is refused before mutating anything.
    let pr_err = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 99),
                    replace_parent: false,
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(pr_err.kind, IssueErrorKind::InvalidInput);
    assert!(pr_err.message.contains("pull request"));

    let moved_err = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                add_blocked_by: vec![issue("acme/widgets", 88)],
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(moved_err.kind, IssueErrorKind::ReadOnly);
    assert!(state.lock().unwrap().mutations.is_empty());

    // Set parent #10 and swap blockers: remove #2 (present), remove #5 (absent no-op),
    // add #3 (new), add #2? (no, #3 and #4; also test already-present separately).
    let updated = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 10),
                    replace_parent: false,
                }),
                add_blocked_by: vec![issue("acme/widgets", 3)],
                remove_blocked_by: vec![issue("acme/widgets", 2), issue("acme/widgets", 5)],
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().mutations,
        vec![
            "addSubIssue:10:false",
            "removeBlockedBy:2",
            "addBlockedBy:3",
        ]
    );
    let rels = updated.summary.relationships.as_deref().unwrap();
    assert_eq!(rels.parent.as_ref().unwrap().display_key, "#10");
    assert_eq!(rels.open_blocker_count, Some(1));
    assert_eq!(rels.blocked_by.as_ref().unwrap()[0].display_key, "#3");

    // Repeating the same parent and already-present blocker is an idempotent no-op.
    state.lock().unwrap().mutations.clear();
    let noop = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 10),
                    replace_parent: false,
                }),
                add_blocked_by: vec![issue("acme/widgets", 3)],
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert!(state.lock().unwrap().mutations.is_empty());
    assert_eq!(
        noop.summary
            .relationships
            .as_deref()
            .unwrap()
            .parent
            .as_ref()
            .unwrap()
            .display_key,
        "#10"
    );

    // Silent reparenting to #20 is refused and names current parent #10.
    let reparent_err = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 20),
                    replace_parent: false,
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(reparent_err.kind, IssueErrorKind::InvalidInput);
    assert!(
        reparent_err.message.contains("#10"),
        "{}",
        reparent_err.message
    );
    assert!(
        reparent_err.message.contains("replace_parent"),
        "{}",
        reparent_err.message
    );
    assert!(state.lock().unwrap().mutations.is_empty());

    // Explicit replace_parent moves to #20.
    let moved = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 20),
                    replace_parent: true,
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(state.lock().unwrap().mutations, vec!["addSubIssue:20:true"]);
    assert_eq!(
        moved
            .summary
            .relationships
            .as_deref()
            .unwrap()
            .parent
            .as_ref()
            .unwrap()
            .display_key,
        "#20"
    );

    // Clear parent removes #20, and clearing again is a no-op.
    state.lock().unwrap().mutations.clear();
    let cleared = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Clear),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(state.lock().unwrap().mutations, vec!["removeSubIssue:I_20"]);
    assert!(
        cleared
            .summary
            .relationships
            .as_deref()
            .unwrap()
            .parent
            .is_none()
    );
    assert!(
        cleared
            .summary
            .relationships
            .as_deref()
            .unwrap()
            .parent_known
    );

    state.lock().unwrap().mutations.clear();
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Clear),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert!(state.lock().unwrap().mutations.is_empty());
}

#[tokio::test]
async fn child_ordering_reprioritizes_and_validates_siblings() {
    use std::sync::{Arc, Mutex};

    let fixture = Fixture::new().await;
    struct State {
        parent: Option<u64>,
        children: Vec<u64>,
        mutations: Vec<String>,
    }
    let state = Arc::new(Mutex::new(State {
        parent: None,
        children: vec![1, 2, 3],
        mutations: Vec::new(),
    }));
    let s = Arc::clone(&state);
    fixture.fake.on_graphql_request(move |request| {
        let mut st = s.lock().unwrap();
        if is(request, "IssueNodeKind") {
            let n = request.variables["number"].as_u64().unwrap();
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issueOrPullRequest": {
                        "__typename": "Issue",
                        "id": format!("I_{n}"),
                        "repository": { "nameWithOwner": "acme/widgets" },
                    }
                }
            })));
        }
        if is(request, "IssueParentState") {
            let parent = st.parent.map(|p| {
                json!({
                    "id": format!("I_{p}"),
                    "number": p,
                    "repository": { "nameWithOwner": "acme/widgets" },
                })
            });
            return Some(FakeResponse::graphql_data(json!({
                "repository": { "issue": { "parent": parent } }
            })));
        }
        if is(request, "IssueChildrenIds") {
            let nodes: Vec<_> = st
                .children
                .iter()
                .map(|c| json!({ "id": format!("I_{c}") }))
                .collect();
            return Some(FakeResponse::graphql_data(json!({
                "node": {
                    "subIssues": {
                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                        "nodes": nodes,
                    }
                }
            })));
        }
        if is(request, "AddSubIssue") {
            let p: u64 = request.variables["parent"]
                .as_str()
                .unwrap()
                .strip_prefix("I_")
                .unwrap()
                .parse()
                .unwrap();
            st.mutations.push(format!("addSubIssue:{p}"));
            st.parent = Some(p);
            if !st.children.contains(&7) {
                st.children.push(7);
            }
            return Some(FakeResponse::graphql_data(json!({
                "addSubIssue": { "issue": { "id": format!("I_{p}") }, "subIssue": { "id": "I_7" } }
            })));
        }
        if is(request, "ReprioritizeSubIssue") {
            // GitHub accepts subIssueId as input but exposes no subIssue on this payload.
            if request
                .query
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == "subIssue")
            {
                return Some(FakeResponse::graphql_field_not_found(
                    "ReprioritizeSubIssuePayload",
                    "subIssue",
                ));
            }
            let parent = request.variables["parent"].as_str().unwrap();
            let child = request.variables["child"].as_str().unwrap();
            if let Some(before) = request.variables["before"].as_str() {
                st.mutations
                    .push(format!("reprioritize:{parent}:{child}:before:{before}"));
                let before_n: u64 = before.strip_prefix("I_").unwrap().parse().unwrap();
                st.children.retain(|c| *c != 7);
                let pos = st.children.iter().position(|c| *c == before_n).unwrap();
                st.children.insert(pos, 7);
            } else if let Some(after) = request.variables["after"].as_str() {
                st.mutations
                    .push(format!("reprioritize:{parent}:{child}:after:{after}"));
                let after_n: u64 = after.strip_prefix("I_").unwrap().parse().unwrap();
                st.children.retain(|c| *c != 7);
                let pos = st.children.iter().position(|c| *c == after_n).unwrap();
                st.children.insert(pos + 1, 7);
            }
            return Some(FakeResponse::graphql_data(json!({
                "reprioritizeSubIssue": { "issue": { "id": parent } }
            })));
        }
        if is(request, "IssueDetail") {
            return Some(detail_answer(
                issue_node("acme/widgets", 7, "OPEN", None),
                "WRITE",
            ));
        }
        if is(request, "IssueRelationships") {
            let brief = |n: u64| {
                json!({
                    "number": n, "title": format!("Issue {n}"), "state": "OPEN",
                    "stateReason": null,
                    "url": format!("https://github.com/acme/widgets/issues/{n}"),
                    "repository": { "nameWithOwner": "acme/widgets" },
                })
            };
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "parent": st.parent.map(brief),
                        "issueDependenciesSummary": { "blockedBy": 0 },
                        "subIssues": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                        "blockedBy": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                        "blocking": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                    }
                }
            })));
        }
        None
    });

    let update_rel = |rel: UpdateIssueRelationships| UpdateIssueRequest {
        issue: issue("acme/widgets", 7),
        title: None,
        body: None,
        labels: None,
        assignees: None,
        relationships: Some(rel),
    };

    // Reordering an issue with no parent is refused.
    let no_parent = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::First),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(no_parent.kind, IssueErrorKind::InvalidInput);
    assert!(
        no_parent.message.contains("no parent"),
        "{}",
        no_parent.message
    );

    // Sibling not under the effective parent is refused before any write.
    let wrong_sibling = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 10),
                    replace_parent: false,
                }),
                child_order: Some(IssueChildOrder::Before {
                    sibling: issue("acme/widgets", 99),
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(wrong_sibling.kind, IssueErrorKind::InvalidInput);
    assert!(
        wrong_sibling.message.contains("#99"),
        "{}",
        wrong_sibling.message
    );
    assert!(state.lock().unwrap().mutations.is_empty());

    // Set parent #10 and place before #2 -> addSubIssue then reprioritize before I_2.
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 10),
                    replace_parent: false,
                }),
                child_order: Some(IssueChildOrder::Before {
                    sibling: issue("acme/widgets", 2),
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().mutations,
        vec!["addSubIssue:10", "reprioritize:I_10:I_7:before:I_2"]
    );
    assert_eq!(state.lock().unwrap().children, vec![1, 7, 2, 3]);

    // Already directly before #2 -> idempotent no-op.
    state.lock().unwrap().mutations.clear();
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::Before {
                    sibling: issue("acme/widgets", 2),
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert!(state.lock().unwrap().mutations.is_empty());

    // Move to First -> before I_1; repeating First is a no-op.
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::First),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().mutations,
        vec!["reprioritize:I_10:I_7:before:I_1"]
    );
    assert_eq!(state.lock().unwrap().children, vec![7, 1, 2, 3]);

    state.lock().unwrap().mutations.clear();
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::First),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert!(state.lock().unwrap().mutations.is_empty());

    // Move to Last -> after I_3; repeating Last is a no-op.
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::Last),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().mutations,
        vec!["reprioritize:I_10:I_7:after:I_3"]
    );
    assert_eq!(state.lock().unwrap().children, vec![1, 2, 3, 7]);

    state.lock().unwrap().mutations.clear();
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::Last),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert!(state.lock().unwrap().mutations.is_empty());

    // Move after #1 -> after I_1.
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::After {
                    sibling: issue("acme/widgets", 1),
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().mutations,
        vec!["reprioritize:I_10:I_7:after:I_1"]
    );
    assert_eq!(state.lock().unwrap().children, vec![1, 7, 2, 3]);

    // A host can reject ordering and still allow changing the parent.
    fixture.fake.on_graphql_request(|request| {
        is(request, "ReprioritizeSubIssue")
            .then(|| FakeResponse::graphql_field_not_found("Mutation", "reprioritizeSubIssue"))
    });
    let refused = fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                child_order: Some(IssueChildOrder::First),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.kind, IssueErrorKind::UnsupportedFeature);
    fixture
        .issues
        .update(
            &update_rel(UpdateIssueRelationships {
                parent: Some(IssueParentChange::Set {
                    parent: issue("acme/widgets", 20),
                    replace_parent: true,
                }),
                ..Default::default()
            }),
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(state.lock().unwrap().parent, Some(20));
    assert!(
        refused.message.contains("reprioritizeSubIssue"),
        "{}",
        refused.message
    );
}

#[tokio::test]
async fn create_with_relationships_preflights_and_reports_post_create_failures() {
    use std::sync::{Arc, Mutex};

    let fixture = Fixture::new().await;
    struct State {
        fail_add_blocker: Option<u64>,
        mutations: Vec<String>,
        parent: Option<u64>,
        blockers: Vec<u64>,
    }
    let state = Arc::new(Mutex::new(State {
        fail_add_blocker: None,
        mutations: Vec::new(),
        parent: None,
        blockers: Vec::new(),
    }));
    let s = Arc::clone(&state);
    fixture.fake.on_graphql_request(move |request| {
        let mut st = s.lock().unwrap();
        if is(request, "IssueNodeKind") {
            let n = request.variables["number"].as_u64().unwrap();
            if n == 99 {
                return Some(FakeResponse::graphql_data(json!({
                    "repository": { "issueOrPullRequest": { "__typename": "PullRequest" } }
                })));
            }
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issueOrPullRequest": {
                        "__typename": "Issue",
                        "id": format!("I_{n}"),
                        "repository": { "nameWithOwner": "acme/widgets" },
                    }
                }
            })));
        }
        if is(request, "IssueChildrenIds") {
            return Some(FakeResponse::graphql_data(json!({
                "node": {
                    "subIssues": {
                        "pageInfo": { "hasNextPage": false, "endCursor": null },
                        "nodes": [{ "id": "I_1" }, { "id": "I_2" }],
                    }
                }
            })));
        }
        if is(request, "AddSubIssue") {
            let p: u64 = request.variables["parent"]
                .as_str()
                .unwrap()
                .strip_prefix("I_")
                .unwrap()
                .parse()
                .unwrap();
            let c = request.variables["child"].as_str().unwrap();
            st.mutations.push(format!("addSubIssue:{p}:{c}"));
            st.parent = Some(p);
            return Some(FakeResponse::graphql_data(json!({
                "addSubIssue": { "issue": { "id": format!("I_{p}") }, "subIssue": { "id": c } }
            })));
        }
        if is(request, "ReprioritizeSubIssue") {
            let before = request.variables["before"].as_str().unwrap();
            let c = request.variables["child"].as_str().unwrap();
            st.mutations.push(format!("reprioritize:{c}:before:{before}"));
            return Some(FakeResponse::graphql_data(json!({
                "reprioritizeSubIssue": { "issue": { "id": "I_10" } }
            })));
        }
        if is(request, "AddBlockedBy") {
            let b: u64 = request.variables["blocker"]
                .as_str()
                .unwrap()
                .strip_prefix("I_")
                .unwrap()
                .parse()
                .unwrap();
            if st.fail_add_blocker == Some(b) {
                return Some(FakeResponse::json(json!({
                    "data": { "addBlockedBy": null },
                    "errors": [{ "type": "USER_ERROR", "message": "Circular dependency detected" }]
                })));
            }
            st.mutations.push(format!("addBlockedBy:{b}"));
            st.blockers.push(b);
            return Some(FakeResponse::graphql_data(json!({
                "addBlockedBy": { "issue": { "id": "I_41" }, "blockingIssue": { "id": format!("I_{b}") } }
            })));
        }
        if is(request, "IssueDetail") {
            let n = request.variables["number"].as_u64().unwrap();
            return Some(detail_answer(
                issue_node("acme/widgets", n, "OPEN", None),
                "WRITE",
            ));
        }
        if is(request, "IssueRelationships") {
            let brief = |n: u64| {
                json!({
                    "number": n, "title": format!("Issue {n}"), "state": "OPEN",
                    "stateReason": null,
                    "url": format!("https://github.com/acme/widgets/issues/{n}"),
                    "repository": { "nameWithOwner": "acme/widgets" },
                })
            };
            let blockers: Vec<_> = st.blockers.iter().map(|&b| brief(b)).collect();
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "parent": st.parent.map(brief),
                        "issueDependenciesSummary": { "blockedBy": blockers.len() },
                        "subIssues": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                        "blockedBy": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": blockers },
                        "blocking": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                    }
                }
            })));
        }
        None
    });

    // Invalid parent (pull request) fails pre-flight before filing any issue.
    let err = fixture
        .issues
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: "Never filed".into(),
                body: String::new(),
                labels: Vec::new(),
                assignees: Vec::new(),
                session_id: None,
                relationships: Some(CreateIssueRelationships {
                    parent: Some(issue("acme/widgets", 99)),
                    child_order: None,
                    blocked_by: Vec::new(),
                }),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, IssueErrorKind::InvalidInput);
    assert_eq!(
        fixture
            .fake
            .rest_calls_to(Method::POST, "/repos/acme/widgets/issues"),
        0
    );

    // Valid create attaches parent, places First, adds blocker, and returns fresh relationships.
    fixture.fake.only_on(
        Method::POST,
        "/repos/acme/widgets/issues",
        FakeResponse::status(201).with_json(json!({
            "number": 41, "node_id": "I_41", "title": "Child ticket", "body": "Do it",
            "state": "open", "html_url": "https://github.com/acme/widgets/issues/41",
            "labels": [], "assignees": [], "user": { "login": "octocat" },
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
        })),
    );
    let created = fixture
        .issues
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: "Child ticket".into(),
                body: "Do it".into(),
                labels: Vec::new(),
                assignees: Vec::new(),
                session_id: None,
                relationships: Some(CreateIssueRelationships {
                    parent: Some(issue("acme/widgets", 10)),
                    child_order: Some(IssueChildOrder::First),
                    blocked_by: vec![issue("acme/widgets", 3)],
                }),
            },
            Priority::Interactive,
        )
        .await
        .unwrap();
    assert_eq!(created.summary.issue, issue("acme/widgets", 41));
    assert!(created.relationship_errors.is_empty());
    assert_eq!(
        state.lock().unwrap().mutations,
        vec![
            "addSubIssue:10:I_41",
            "reprioritize:I_41:before:I_1",
            "addBlockedBy:3",
        ]
    );
    let rels = created.summary.relationships.as_deref().unwrap();
    assert_eq!(rels.parent.as_ref().unwrap().display_key, "#10");
    assert_eq!(rels.blocked_by.as_ref().unwrap()[0].display_key, "#3");

    // Post-create relationship failure still returns the filed issue with relationship_errors
    // and stops fail-fast before the next blocker.
    {
        let mut st = state.lock().unwrap();
        st.mutations.clear();
        st.parent = None;
        st.blockers.clear();
        st.fail_add_blocker = Some(4);
    }
    fixture.fake.only_on(
        Method::POST,
        "/repos/acme/widgets/issues",
        FakeResponse::status(201).with_json(json!({
            "number": 42, "node_id": "I_42", "title": "Partial child", "body": "Do it",
            "state": "open", "html_url": "https://github.com/acme/widgets/issues/42",
            "labels": [], "assignees": [], "user": { "login": "octocat" },
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
        })),
    );
    let partial = fixture
        .issues
        .create(
            &CreateIssueRequest {
                scope: scope("acme/widgets"),
                title: "Partial child".into(),
                body: "Do it".into(),
                labels: Vec::new(),
                assignees: Vec::new(),
                session_id: None,
                relationships: Some(CreateIssueRelationships {
                    parent: Some(issue("acme/widgets", 10)),
                    child_order: None,
                    blocked_by: vec![issue("acme/widgets", 4), issue("acme/widgets", 5)],
                }),
            },
            Priority::Interactive,
        )
        .await
        .expect("filed issue must be returned even when a relationship mutation fails");
    assert_eq!(partial.summary.issue, issue("acme/widgets", 42));
    assert_eq!(partial.relationship_errors.len(), 1);
    let err_msg = &partial.relationship_errors[0].message;
    assert!(
        err_msg.contains("Already applied: set parent to #10"),
        "{err_msg}"
    );
    assert!(err_msg.contains("Failed to add blocker #4"), "{err_msg}");
    assert!(
        err_msg.contains("Not attempted: add blocker #5"),
        "{err_msg}"
    );
    // Fail-fast: #5 was never sent to GitHub.
    assert_eq!(state.lock().unwrap().mutations, vec!["addSubIssue:10:I_42"]);
    assert_eq!(
        partial
            .summary
            .relationships
            .as_deref()
            .unwrap()
            .parent
            .as_ref()
            .unwrap()
            .display_key,
        "#10"
    );
}

#[tokio::test]
async fn update_partial_relationship_failure_reports_what_landed_and_what_failed() {
    use std::sync::{Arc, Mutex};

    let fixture = Fixture::new().await;
    let mutations = Arc::new(Mutex::new(Vec::<String>::new()));
    let m = Arc::clone(&mutations);
    fixture.fake.on_graphql_request(move |request| {
        if is(request, "IssueNodeKind") {
            let n = request.variables["number"].as_u64().unwrap();
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issueOrPullRequest": {
                        "__typename": "Issue",
                        "id": format!("I_{n}"),
                        "repository": { "nameWithOwner": "acme/widgets" },
                    }
                }
            })));
        }
        if is(request, "IssueParentState") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": { "issue": { "parent": null } }
            })));
        }
        if is(request, "IssueBlockedByIds") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "blockedBy": {
                            "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": [],
                        }
                    }
                }
            })));
        }
        if is(request, "AddSubIssue") {
            m.lock().unwrap().push("addSubIssue".into());
            return Some(FakeResponse::graphql_data(json!({
                "addSubIssue": { "issue": { "id": "I_10" }, "subIssue": { "id": "I_7" } }
            })));
        }
        if is(request, "AddBlockedBy") {
            let blocker = request.variables["blocker"].as_str().unwrap();
            m.lock().unwrap().push(format!("addBlockedBy:{blocker}"));
            return Some(FakeResponse::json(json!({
                "data": { "addBlockedBy": null },
                "errors": [{ "type": "USER_ERROR", "message": "Cycle detected" }]
            })));
        }
        None
    });
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(
            json!({ "number": 7, "title": "Renamed", "labels": [], "assignees": [] }),
        ),
    );

    let err = fixture
        .issues
        .update(
            &UpdateIssueRequest {
                issue: issue("acme/widgets", 7),
                title: Some("Renamed".into()),
                body: None,
                labels: None,
                assignees: None,
                relationships: Some(UpdateIssueRelationships {
                    parent: Some(IssueParentChange::Set {
                        parent: issue("acme/widgets", 10),
                        replace_parent: false,
                    }),
                    add_blocked_by: vec![issue("acme/widgets", 3), issue("acme/widgets", 4)],
                    ..Default::default()
                }),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert!(
        err.message
            .contains("Already applied: updated issue fields, set parent to #10"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("Failed to add blocker #3"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("Not attempted: add blocker #4"),
        "{}",
        err.message
    );
    assert_eq!(
        *mutations.lock().unwrap(),
        vec!["addSubIssue", "addBlockedBy:I_3"]
    );
}

#[tokio::test]
async fn existing_parent_outside_writable_scopes_is_never_mutated() {
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_field(
        "repository",
        |_, _| json!({ "nameWithOwner": "acme/widgets", "hasIssuesEnabled": true }),
    );
    fixture.fake.on_graphql_request(|request| {
        if is(request, "IssueParentState") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "parent": {
                            "id": "I_999",
                            "number": 999,
                            "repository": { "nameWithOwner": "other/repo" },
                        }
                    }
                }
            })));
        }
        None
    });
    let directory = tempfile::tempdir().unwrap();
    let trackers = fixture.trackers(vec![repository(
        directory.path(),
        "w",
        &[("origin", "https://github.com/acme/widgets")],
    )]);
    let own = issue("acme/widgets", 7);

    // Clear, replace_parent, and child_order without parent would all mutate
    // other/repo#999's sub-issue list and must be refused as ReadOnly.
    for relationships in [
        UpdateIssueRelationships {
            parent: Some(IssueParentChange::Clear),
            ..Default::default()
        },
        UpdateIssueRelationships {
            parent: Some(IssueParentChange::Set {
                parent: issue("acme/widgets", 10),
                replace_parent: true,
            }),
            ..Default::default()
        },
        UpdateIssueRelationships {
            child_order: Some(IssueChildOrder::First),
            ..Default::default()
        },
    ] {
        let err = trackers
            .update(
                &UpdateIssueRequest {
                    issue: own.clone(),
                    title: None,
                    body: None,
                    labels: None,
                    assignees: None,
                    relationships: Some(relationships),
                },
                Priority::Interactive,
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, IssueErrorKind::ReadOnly, "{}", err.message);
    }
    let mutation_count = fixture
        .fake
        .graphql_requests()
        .iter()
        .filter(|request| request.query.trim_start().starts_with("mutation"))
        .count();
    assert_eq!(mutation_count, 0);
}

#[tokio::test]
async fn silent_field_drop_names_skipped_relationships_and_landed_rel_update_survives_reread_error()
{
    let fixture = Fixture::new().await;
    fixture.fake.on_graphql_request(|request| {
        if is(request, "IssueNodeKind") {
            let n = request.variables["number"].as_u64().unwrap();
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issueOrPullRequest": {
                        "__typename": "Issue",
                        "id": format!("I_{n}"),
                        "repository": { "nameWithOwner": "acme/widgets" },
                    }
                }
            })));
        }
        if is(request, "IssueParentState") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": { "issue": { "parent": null } }
            })));
        }
        if is(request, "AddSubIssue") {
            return Some(FakeResponse::graphql_data(json!({
                "addSubIssue": { "issue": { "id": "I_10" }, "subIssue": { "id": "I_7" } }
            })));
        }
        if is(request, "IssueDetail") {
            return Some(FakeResponse::status(502));
        }
        if is(request, "IssueRelationships") {
            return Some(FakeResponse::graphql_data(json!({
                "repository": {
                    "issue": {
                        "parent": {
                            "number": 10, "title": "Parent", "state": "OPEN", "stateReason": null,
                            "url": "https://github.com/acme/widgets/issues/10",
                            "repository": { "nameWithOwner": "acme/widgets" },
                        },
                        "issueDependenciesSummary": { "blockedBy": 0 },
                        "blockedBy": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                        "blocking": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                    }
                }
            })));
        }
        None
    });
    fixture.fake.on(
        Method::PATCH,
        PATH,
        FakeResponse::json(json!({ "number": 7, "labels": [], "assignees": [] })),
    );

    // SilentWriteRejected names the unapplied relationship step.
    let err = fixture
        .issues
        .update(
            &UpdateIssueRequest {
                issue: issue("acme/widgets", 7),
                title: None,
                body: None,
                labels: Some(vec!["triage".into()]),
                assignees: None,
                relationships: Some(UpdateIssueRelationships {
                    parent: Some(IssueParentChange::Set {
                        parent: issue("acme/widgets", 10),
                        replace_parent: false,
                    }),
                    ..Default::default()
                }),
            },
            Priority::Interactive,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, IssueErrorKind::SilentWriteRejected);
    assert!(
        err.message.contains("Not attempted: set parent to #10"),
        "{}",
        err.message
    );

    // Relationship-only update whose post-write IssueDetail read returns 502
    // still returns Ok with fresh relationships instead of reporting failure.
    let updated = fixture
        .issues
        .update(
            &UpdateIssueRequest {
                issue: issue("acme/widgets", 7),
                title: None,
                body: None,
                labels: None,
                assignees: None,
                relationships: Some(UpdateIssueRelationships {
                    parent: Some(IssueParentChange::Set {
                        parent: issue("acme/widgets", 10),
                        replace_parent: false,
                    }),
                    ..Default::default()
                }),
            },
            Priority::Interactive,
        )
        .await
        .expect("landed relationship update must not fail on transient detail reread");
    assert_eq!(
        updated
            .summary
            .relationships
            .as_deref()
            .unwrap()
            .parent
            .as_ref()
            .unwrap()
            .display_key,
        "#10"
    );
}
