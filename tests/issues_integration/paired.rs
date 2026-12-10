//! What a paired Peer does with a Serving Server's Issue Trackers: it reads
//! and writes issues with the Serving Server's own credentials, links them to
//! its Sessions, and shares its Saved Views — and may write no more than that
//! Server itself may.

use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use shaman::{
    forge::ForgeAccess,
    protocol::{
        ISSUE_CANDIDATES_PATH, ISSUE_COMMENTS_LIST_PATH, ISSUE_COMMENTS_PATH, ISSUE_CREATE_PATH,
        ISSUE_DETAIL_PATH, ISSUE_LINKED_SESSIONS_PATH, ISSUE_LIST_PATH, ISSUE_REACTIONS_PATH,
        ISSUE_RESOLVE_URL_PATH, ISSUE_SAVED_VIEWS_PATH, ISSUE_SCOPES_PATH, ISSUE_STATE_PATH,
        ISSUE_STATUSES_PATH, ISSUE_TEMPLATES_PATH, ISSUE_UPDATE_PATH, IssueCandidates,
        IssueComment, IssueCommentPage, IssueDetail, IssueErrorKind, IssueLinkSource,
        IssueLinkedSessions, IssueListing, IssueReactions, IssueSavedView, IssueSavedViews,
        IssueScopes, IssueStatuses, IssueTemplates, ResolvedIssueUrl, SessionError,
        SessionErrorCode, SessionIssueLinks, SessionSnapshot,
    },
    server::ServerTimings,
};

use super::fixture::{
    detail_answer, is, issue, issue_node, kind_answer, missing_gh, quick, repository, scope,
};
use crate::support::{
    fake_github::{FakeGithub, FakeResponse, Flavor},
    paired_servers::{HostedServer, REMOTE},
};

const SERVING_TOKEN: &str = "ghp_serving_secret";

fn access(fake: &FakeGithub, environment: &[(&str, &str)]) -> ForgeAccess {
    ForgeAccess::default()
        .for_loopback_fixtures()
        .with_origin("api.github.com", fake.origin())
        .with_environment(environment.iter().copied())
        .with_gh_program(missing_gh())
        .with_timings(quick())
}

fn timings(access: ForgeAccess) -> ServerTimings {
    ServerTimings {
        sse_keepalive_interval: Duration::from_millis(50),
        remote_reach_timeout: Duration::from_secs(5),
        ..ServerTimings::default()
    }
    .with_forge(access)
}

/// Has `fake` hold issue #7 of `acme/widgets`, and take every write of it.
fn answer_as_github(fake: &FakeGithub) {
    fake.on_graphql_request(|request| {
        let node = || issue_node("acme/widgets", 7, "OPEN", None);
        let repository =
            |answer: Value| Some(FakeResponse::graphql_data(json!({ "repository": answer })));
        if is(request, "IssueSearch") {
            return Some(FakeResponse::graphql_data(
                json!({ "search": { "nodes": [node()] } }),
            ));
        }
        if is(request, "IssueDetail") {
            return Some(detail_answer(node(), "WRITE"));
        }
        if is(request, "IssueNodeKind") {
            return Some(kind_answer("acme/widgets", 7));
        }
        if is(request, "IssueComments") {
            return repository(json!({ "issue": { "comments": {
                "pageInfo": { "hasPreviousPage": false },
                "nodes": [{ "id": "IC_1", "body": "First", "createdAt": "2026-01-01T00:00:00Z" }],
            } } }));
        }
        if is(request, "IssueCandidates") {
            return repository(json!({
                "assignableUsers": { "nodes": [{ "id": "U_1", "login": "octocat" }] },
                "labels": { "nodes": [{ "name": "bug" }] },
            }));
        }
        if is(request, "IssueTemplates") {
            return repository(json!({ "hasIssuesEnabled": true, "issueTemplates": [] }));
        }
        if is(request, "AddIssueReaction") {
            return Some(FakeResponse::graphql_data(
                json!({ "addReaction": { "subject": {
                "reactionGroups": [{
                    "content": "HEART", "viewerHasReacted": true, "reactors": { "totalCount": 1 },
                }],
            } } }),
            ));
        }
        None
    })
    .on_graphql_field("repository", |field, _| {
        // A batch's nodes: whether a scope takes issues, or how one stands.
        let _ = field;
        json!({
            "hasIssuesEnabled": true,
            "issue": { "title": "Issue 7", "state": "OPEN", "stateReason": null },
        })
    });
    let written = || {
        FakeResponse::json(json!({
            "number": 7, "state": "closed", "state_reason": "completed",
            "labels": [{ "name": "bug" }], "assignees": [],
        }))
    };
    fake.on(Method::POST, "/repos/acme/widgets/issues", written());
    fake.on(Method::PATCH, "/repos/acme/widgets/issues/7", written());
    fake.on(
        Method::POST,
        "/repos/acme/widgets/issues/7/comments",
        FakeResponse::status(201).with_json(json!({
            "node_id": "IC_2", "body": "Hello", "created_at": "2026-01-01T00:00:00Z",
        })),
    );
}

/// A Peer asking its Remote.
struct Asking<'a>(&'a HostedServer);

impl Asking<'_> {
    async fn answered<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> T {
        let response = self
            .0
            .ask_remote(REMOTE, method.clone(), path, body.as_ref())
            .await;
        let status = response.status();
        let body = response.text().await.unwrap();
        assert!(status.is_success(), "{method} {path}: {status} {body}");
        assert!(!body.contains(SERVING_TOKEN), "{method} {path}: {body}");
        serde_json::from_str(&body)
            .unwrap_or_else(|error| panic!("{method} {path}: {error} {body}"))
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: Value) -> T {
        self.answered(Method::POST, path, Some(body)).await
    }

    async fn refused(&self, method: Method, path: &str, body: Value) -> (StatusCode, SessionError) {
        let response = self.0.ask_remote(REMOTE, method, path, Some(&body)).await;
        (response.status(), response.json().await.unwrap())
    }
}

#[tokio::test]
async fn a_peer_reads_writes_and_links_issues_and_shares_saved_views() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    answer_as_github(&fake);
    let mut serving = HostedServer::start(
        "issues-paired-serving",
        timings(access(&fake, &[("GH_TOKEN", SERVING_TOKEN)])),
    )
    .await;
    let workspace = serving.workspace().join("widgets");
    repository(
        &workspace,
        "unused",
        &[("origin", "git@github.com:Acme/Widgets.git")],
    );
    serving.serve().await;
    // The Peer holds no credential, nor any way to reach GitHub itself.
    let nowhere = FakeGithub::unserved(Flavor::DotCom, "http://127.0.0.1:9");
    let peer = HostedServer::start("issues-paired-peer", timings(access(&nowhere, &[]))).await;
    peer.pair_with(&serving, REMOTE).await;
    let ask = Asking(&peer);
    let seven = issue("acme/widgets", 7);

    // A Session begun from an issue in the Remote's Workspace, its title and
    // URL read there.
    let begun: SessionSnapshot = ask
        .post(
            "/v1/sessions",
            json!({
                "agent_selection": null,
                "execution_directory": { "path": workspace },
                "prompt": {
                    "id": shaman::protocol::PromptId::new(),
                    "text": "Fix it",
                    "skill_invocations": [],
                },
                "linked_issues": [{ "issue": seven }],
            }),
        )
        .await;
    assert_eq!(begun.linked_issues.len(), 1);
    assert_eq!(begun.linked_issues[0].title, "Issue 7");
    assert_eq!(begun.linked_issues[0].source, IssueLinkSource::Created);

    let scopes: IssueScopes = ask.answered(Method::GET, ISSUE_SCOPES_PATH, None).await;
    assert_eq!(scopes.scopes.len(), 1, "{scopes:?}");
    assert_eq!(scopes.scopes[0].scope, scope("acme/widgets"));
    assert_eq!(scopes.scopes[0].workspace_id, begun.session.workspace.id);
    assert_eq!(scopes.url_patterns[0].host, "github.com");
    let listing: IssueListing = ask
        .post(
            ISSUE_LIST_PATH,
            json!({ "workspace_ids": [begun.session.workspace.id] }),
        )
        .await;
    assert_eq!(listing.entries[0].issue, seven);
    assert!(listing.entries[0].writable);
    let resolved: ResolvedIssueUrl = ask
        .post(
            ISSUE_RESOLVE_URL_PATH,
            json!({ "url": "https://github.com/acme/widgets/issues/7" }),
        )
        .await;
    assert!(resolved.writable);
    let detail: IssueDetail = ask.post(ISSUE_DETAIL_PATH, json!({ "issue": seven })).await;
    assert!(detail.summary.writable && detail.viewer_permissions.can_set_state);
    let statuses: IssueStatuses = ask
        .post(ISSUE_STATUSES_PATH, json!({ "issues": [seven] }))
        .await;
    assert_eq!(statuses.statuses[0].title.as_deref(), Some("Issue 7"));
    let comments: IssueCommentPage = ask
        .post(ISSUE_COMMENTS_LIST_PATH, json!({ "issue": seven }))
        .await;
    assert_eq!(comments.comments[0].body, "First");
    let candidates: IssueCandidates = ask
        .post(
            ISSUE_CANDIDATES_PATH,
            json!({ "scope": scope("acme/widgets") }),
        )
        .await;
    assert_eq!(candidates.assignees[0].login, "octocat");
    let templates: IssueTemplates = ask
        .post(
            ISSUE_TEMPLATES_PATH,
            json!({ "scope": scope("acme/widgets") }),
        )
        .await;
    assert!(templates.issues_enabled && templates.blank_issues_enabled);

    let _: IssueDetail = ask
        .post(
            ISSUE_UPDATE_PATH,
            json!({ "issue": seven, "labels": ["bug"] }),
        )
        .await;
    let _: IssueDetail = ask
        .post(
            ISSUE_STATE_PATH,
            json!({ "issue": seven, "state": "Completed" }),
        )
        .await;
    let comment: IssueComment = ask
        .post(
            ISSUE_COMMENTS_PATH,
            json!({ "issue": seven, "body": "Hello" }),
        )
        .await;
    assert_eq!(comment.id, "IC_2");
    let reacted: IssueReactions = ask
        .post(
            ISSUE_REACTIONS_PATH,
            json!({ "issue": seven, "reaction": "heart", "add": true }),
        )
        .await;
    assert!(reacted.reactions[0].viewer_reacted);

    // The links of the Remote's Sessions are its own, changed from here.
    let links = format!("/v1/sessions/{}/issues", begun.session.id);
    let none: SessionIssueLinks = ask
        .answered(Method::DELETE, &links, Some(json!({ "issue": seven })))
        .await;
    assert!(none.links.is_empty());
    let filed: IssueDetail = ask
        .post(
            ISSUE_CREATE_PATH,
            json!({
                "scope": scope("acme/widgets"), "title": "New",
                "session_id": begun.session.id,
            }),
        )
        .await;
    assert_eq!(filed.summary.issue, seven);
    let linking: IssueLinkedSessions = ask
        .post(ISSUE_LINKED_SESSIONS_PATH, json!({ "issues": [seven] }))
        .await;
    assert_eq!(linking.entries[0].sessions[0].session_id, begun.session.id);
    assert_eq!(
        linking.entries[0].sessions[0].source,
        IssueLinkSource::Created
    );

    // Outside the Remote's Workspaces a Peer may write no more than the
    // Remote itself may.
    let written = fake.requests().len();
    let (status, refusal) = ask
        .refused(
            Method::POST,
            ISSUE_COMMENTS_PATH,
            json!({ "issue": issue("elsewhere/project", 1), "body": "Hello" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(refusal.code, SessionErrorCode::IssueRefused);
    assert_eq!(refusal.issue.as_deref(), Some(&IssueErrorKind::ReadOnly));
    assert_eq!(
        fake.requests().len(),
        written,
        "nothing was asked of GitHub"
    );
    assert!(
        fake.authorizations()
            .iter()
            .all(|sent| sent.as_deref() == Some(&format!("Bearer {SERVING_TOKEN}")))
    );

    // Saved Views are the Remote's, kept across its restart.
    let view: IssueSavedView = ask
        .post(
            ISSUE_SAVED_VIEWS_PATH,
            json!({
                "name": "  Bugs  ",
                "filter": { "labels": ["bug"] },
                "hide_workspaces": [
                    { "workspace_id": "w" },
                    { "origin": "desk", "workspace_id": "w" },
                    { "workspace_id": "w" },
                ],
            }),
        )
        .await;
    assert_eq!(view.name, "Bugs");
    assert_eq!(view.hide_workspaces.len(), 2);
    let at = format!("{ISSUE_SAVED_VIEWS_PATH}/{}", view.id);
    let replaced: IssueSavedView = ask
        .answered(
            Method::PUT,
            &at,
            Some(json!({ "name": "Closed bugs", "filter": { "state": "closed" } })),
        )
        .await;
    assert_eq!(
        (replaced.id.as_str(), replaced.created_at),
        (view.id.as_str(), view.created_at)
    );
    let (status, refusal) = ask
        .refused(Method::POST, ISSUE_SAVED_VIEWS_PATH, json!({ "name": " " }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refusal:?}");
    let kept: IssueSavedViews = ask
        .answered(Method::GET, ISSUE_SAVED_VIEWS_PATH, None)
        .await;
    assert_eq!(kept.views, std::slice::from_ref(&replaced));

    let serving = serving.restart().await;
    let kept: IssueSavedViews = serving
        .ask(Method::GET, ISSUE_SAVED_VIEWS_PATH, None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(kept.views, [replaced]);
    let removed = serving.ask(Method::DELETE, &at, None).await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let gone = serving.ask(Method::DELETE, &at, None).await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    peer.shutdown().await;
    serving.shutdown().await;
}

#[tokio::test]
async fn only_its_own_client_is_told_of_a_repository_no_session_has_worked_in() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    answer_as_github(&fake);
    let mut serving = HostedServer::start(
        "issues-opened-serving",
        timings(access(&fake, &[("GH_TOKEN", SERVING_TOKEN)])),
    )
    .await;
    let [opened, looked_at] = ["widgets", "gears"].map(|name| {
        let directory = serving.workspace().join(name);
        let origin = format!("git@github.com:acme/{name}.git");
        repository(&directory, "unused", &[("origin", &origin)]);
        directory
    });
    serving.serve().await;
    let nowhere = FakeGithub::unserved(Flavor::DotCom, "http://127.0.0.1:9");
    let peer = HostedServer::start("issues-opened-peer", timings(access(&nowhere, &[]))).await;
    peer.pair_with(&serving, REMOTE).await;
    let ask = Asking(&peer);

    let _: Value = ask
        .post("/v1/workspaces/resolve", json!({ "path": looked_at }))
        .await;
    let resolved = serving
        .ask(
            Method::POST,
            "/v1/workspaces/resolve",
            Some(&json!({ "path": opened })),
        )
        .await;
    assert_eq!(resolved.status(), StatusCode::OK);

    let own: IssueScopes = serving
        .ask(Method::GET, ISSUE_SCOPES_PATH, None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        own.scopes
            .iter()
            .map(|entry| &entry.scope)
            .collect::<Vec<_>>(),
        [&scope("acme/widgets")],
        "what its own Client opened, and not what a Peer had read"
    );
    let theirs: IssueScopes = ask.answered(Method::GET, ISSUE_SCOPES_PATH, None).await;
    assert!(theirs.scopes.is_empty(), "{theirs:?}");
    let listing: IssueListing = ask.post(ISSUE_LIST_PATH, json!({})).await;
    assert!(listing.entries.is_empty(), "{listing:?}");
    let (status, refusal) = ask
        .refused(
            Method::POST,
            ISSUE_COMMENTS_PATH,
            json!({ "issue": issue("acme/widgets", 7), "body": "Hello" }),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        refusal.issue.as_deref(),
        Some(&IssueErrorKind::ReadOnly),
        "{refusal:?}"
    );

    peer.shutdown().await;
    serving.shutdown().await;
}
