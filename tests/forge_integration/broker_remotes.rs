//! A Sidekick reaching a paired Remote's pull requests and issues through
//! the Broker (ADR-0112): asked of that Server's own Session API, read with
//! its own sign-in, linked to its own Sessions, and changing nothing on its
//! Forge.

use std::{path::Path, process::Command, time::Duration};

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        AgentId, AgentIdentity, AgentSelection, ModelId, PromptId, ProviderId, SessionId,
        SessionSnapshot, WorkspaceListing,
    },
    server::ServerTimings,
};
use tokio::time::timeout;

use super::{
    broker::{HEAD, Hub},
    fixture::access_to,
};
use crate::support::{
    PROGRESS_DEADLINE, begin_sidekick,
    broker::{FORGE_TOOLS, McpClient},
    fake_github::{FakeGithub, FakeResponse, Flavor},
    paired_servers::{HostedServer, REMOTE},
};

const SERVING_TOKEN: &str = "ghp_serving0123456789abcdef";

fn timings() -> ServerTimings {
    ServerTimings {
        sse_keepalive_interval: Duration::from_millis(50),
        remote_reach_timeout: Duration::from_secs(5),
        remote_worktree_timeout: Duration::from_secs(5),
        ..ServerTimings::default()
    }
}

fn git(directory: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

async fn answer(client: &mut McpClient, tool: &str, arguments: Value) -> Value {
    client
        .observe_tool(tool, arguments, None, None)
        .await
        .answer(tool)
}

#[tokio::test]
async fn a_sidekick_reads_and_links_at_a_remote_with_that_servers_own_sign_in() {
    let hub = Hub::start().await;
    let mut serving = HostedServer::start(
        "forge-tools-serving",
        timings().with_forge(access_to(&hub.fake, &[("GH_TOKEN", SERVING_TOKEN)])),
    )
    .await;
    serving.serve().await;
    git(serving.workspace(), &["init", "--quiet"]);
    git(
        serving.workspace(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ],
    );
    let selection = AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("haiku"),
        options: Vec::new(),
    };
    let session: SessionSnapshot = serving
        .ask(
            Method::POST,
            "/v1/sessions",
            Some(&json!({
                "agent_selection": selection,
                "execution_directory": { "path": serving.workspace() },
                "prompt": { "id": PromptId::new(), "text": "Fix it", "skill_invocations": [] },
            })),
        )
        .await
        .json()
        .await
        .unwrap();
    let listing: WorkspaceListing = serving
        .ask(Method::GET, "/v1/workspaces", None)
        .await
        .json()
        .await
        .unwrap();
    let workspace_id = listing
        .workspaces
        .iter()
        .find(|workspace| workspace.repository.is_some())
        .expect("the Remote lists its Workspace")
        .id
        .clone();

    // The Peer has every Forge Host off and no credential of its own.
    let mut peer = HostedServer::start(
        "forge-tools-peer",
        timings().with_forge(access_to(
            &FakeGithub::unserved(Flavor::DotCom, "http://127.0.0.1:9"),
            &[],
        )),
    )
    .await;
    let off = peer
        .ask(
            Method::PUT,
            "/v1/forge/hosts/github.com",
            Some(&json!({ "enabled": false })),
        )
        .await;
    assert_eq!(off.status(), StatusCode::OK);
    peer.pair_with(&serving, REMOTE).await;
    let client = ManagedClient::connect(
        ManagedClientConfig::new(peer.state_base(), "forge-tools-peer").unwrap(),
    )
    .await
    .unwrap();
    begin_sidekick(&client).await;
    let start = timeout(PROGRESS_DEADLINE, peer.provider.next_start())
        .await
        .expect("the Sidekick's Provider is started");
    let mut sidekick = McpClient::handed(start.broker().unwrap());
    let _connected = start.succeed(AgentIdentity {
        agent: AgentId::new("sidekick"),
        selection: selection.clone(),
    });

    // A paired Remote is enough to be offered them, and here there is none.
    let here = sidekick
        .refusal(
            "read_pull_request",
            json!({ "url": "https://github.com/acme/widget/pull/7" }),
        )
        .await;
    assert!(here.contains("turned off"), "{here}");

    let read = answer(
        &mut sidekick,
        "read_pull_request",
        json!({ "workspace_id": workspace_id, "number": 7, "origin": REMOTE,
                "include": ["threads"] }),
    )
    .await;
    assert_eq!(read["head_sha"], HEAD);
    assert!(
        read["threads"][0]["comments"][0]["body"]
            .as_str()
            .unwrap()
            .starts_with("<pull-request-text-"),
        "{read}"
    );
    let listed = answer(
        &mut sidekick,
        "list_pull_requests",
        json!({ "workspace_id": workspace_id, "origin": REMOTE }),
    )
    .await;
    assert_eq!(listed["pull_requests"][0]["number"], 7);
    hub.fake.on(
        Method::GET,
        "/repos/acme/widget/actions/jobs/101/logs",
        FakeResponse::bytes("text/plain", format!("boom {SERVING_TOKEN}\n")),
    );
    let logs = answer(
        &mut sidekick,
        "read_ci_logs",
        json!({ "repository": "acme/widget", "number": 7, "check": "test", "origin": REMOTE }),
    )
    .await;
    let log = logs["checks"][0]["log"].as_str().unwrap();
    assert!(log.contains("boom [credential withheld]"), "{log}");
    assert!(!logs.to_string().contains("ghp_"));
    let unknown = sidekick
        .refusal(
            "read_pull_request",
            json!({ "repository": "acme/widget", "number": 7, "origin": "nowhere" }),
        )
        .await;
    assert!(unknown.contains("paired with no Remote"), "{unknown}");

    let issue = answer(
        &mut sidekick,
        "read_issue",
        json!({ "key": "12", "workspace_id": workspace_id, "origin": REMOTE }),
    )
    .await;
    assert_eq!(issue["display_key"], "#12");

    // Everywhere, each part of the listing goes on under its Origin's name.
    let everywhere = answer(
        &mut sidekick,
        "list_issues",
        json!({ "origin": "everywhere" }),
    )
    .await;
    assert_eq!(everywhere["issues"][0]["origin"], REMOTE, "{everywhere}");
    assert!(everywhere.get("unanswered").is_none());
    let cursors = everywhere["next_cursors"].as_object().unwrap().clone();
    assert_eq!(cursors.len(), 1);
    let key = cursors.keys().next().unwrap();
    assert!(!key.starts_with(':') && key.contains(":github:"), "{key}");
    let further = answer(
        &mut sidekick,
        "list_issues",
        json!({ "origin": "everywhere", "cursors": cursors }),
    )
    .await;
    assert_eq!(further["issues"].as_array().unwrap().len(), 1);
    let asked = hub
        .fake
        .graphql_requests()
        .into_iter()
        .rfind(|request| request.query.contains("IssueSearch"))
        .unwrap();
    assert_eq!(asked.variables["after"], "more");

    // A link is the Remote's Session's, and nothing on its Forge is changed.
    let linked = answer(
        &mut sidekick,
        "link_pull_request",
        json!({ "url": "https://github.com/acme/widget/pull/7", "origin": REMOTE,
                "session_id": session.session.id }),
    )
    .await;
    assert_eq!(linked["linked"], true);
    answer(
        &mut sidekick,
        "link_issue",
        json!({ "url": "https://github.com/acme/widget/issues/12", "origin": REMOTE,
                "session_id": session.session.id }),
    )
    .await;
    let held = answer(
        &mut sidekick,
        "list_session_issues",
        json!({ "origin": REMOTE, "session_id": session.session.id }),
    )
    .await;
    assert_eq!(held["issues"][0]["display_key"], "#12", "{held}");
    let rows = answer(&mut sidekick, "list_sessions", json!({ "origin": REMOTE })).await;
    assert_eq!(
        rows["sessions"][0]["linked_pull_requests"][0]["key"],
        "acme/widget#7"
    );
    let unlinked = answer(
        &mut sidekick,
        "unlink_pull_request",
        json!({ "url": "https://github.com/acme/widget/pull/7", "origin": REMOTE,
                "session_id": session.session.id }),
    )
    .await;
    assert_eq!(unlinked["unlinked"], true);
    for tool in ["merge_pull_request", "watch_pull_request", "create_issue"] {
        let refused = sidekick
            .call_tool_raw(tool, json!({ "origin": REMOTE }))
            .await;
        assert!(refused.get("error").is_some(), "{tool}: {refused}");
    }
    assert!(hub.changes().is_empty());

    // The Broker itself is never asked over a Pairing.
    let broker = peer
        .ask_remote(REMOTE, Method::POST, "/broker", Some(&json!({})))
        .await;
    assert_eq!(broker.status(), StatusCode::NOT_FOUND);

    // Its host's rate limit spent, that Server asks nothing more of it for a
    // Sidekick, though it would for a person waiting at a Client.
    hub.fake
        .on_graphql_request(|_| Some(FakeResponse::too_many_requests(3600)));
    let read = json!({ "url": "https://github.com/acme/widget/issues/40", "origin": REMOTE });
    let limited = sidekick.refusal("read_issue", read.clone()).await;
    assert!(limited.contains("rate limit"), "{limited}");
    let asked = hub.fake.requests().len();
    sidekick.refusal("read_issue", read).await;
    assert_eq!(hub.fake.requests().len(), asked, "it waits out the pause");
    let person = peer
        .ask_remote(
            REMOTE,
            Method::POST,
            "/v1/issues/detail",
            Some(
                &json!({ "issue": { "tracker": "github", "host": "github.com",
                                     "scope": "acme/widget", "key": "41" } }),
            ),
        )
        .await;
    assert!(!person.status().is_success());
    assert!(hub.fake.requests().len() > asked);

    serving.route_mut().set_online(false).await;
    let silent = answer(
        &mut sidekick,
        "list_issues",
        json!({ "origin": "everywhere" }),
    )
    .await;
    assert_eq!(silent["unanswered"][0]["origin"], REMOTE, "{silent}");
    assert_eq!(silent["issues"], json!([]));
    drop(client);
    peer.shutdown().await;
    serving.shutdown().await;
}

/// A Subagent a Peer spawns here holds no link and no Watch, reaches no
/// other server, and changes nothing where the Session that spawned it there
/// may not: as that Peer says, and as it says otherwise later.
#[tokio::test]
async fn a_peers_subagent_changes_nothing_where_its_spawner_may_not() {
    let hub = Hub::start().await;
    let mut serving = HostedServer::start(
        "forge-tools-host",
        timings().with_forge(access_to(&hub.fake, &[("GH_TOKEN", SERVING_TOKEN)])),
    )
    .await;
    serving.serve().await;
    git(serving.workspace(), &["init", "--quiet"]);
    git(
        serving.workspace(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widget.git",
        ],
    );
    let peer = HostedServer::start("forge-tools-spawner", timings()).await;
    peer.pair_with(&serving, REMOTE).await;
    let posture = |read_only: bool| {
        json!({
            "value": { "provider": "codex", "approval_policy": "never",
                       "sandbox_mode": "workspace-write" },
            "pinned": true, "read_only": read_only,
        })
    };
    let spawner = SessionId::new();
    let id = SessionId::new();
    let spawned = peer
        .ask_remote(
            REMOTE,
            Method::POST,
            "/v1/brokered-subagents",
            Some(&json!({
                "session_id": id, "parent_session_id": spawner, "root_session_id": spawner,
                "ancestor_depth": 1, "origin_max_depth": 4, "origin_max_concurrent": 4,
                "selection": { "provider": "claude", "model": "haiku", "options": [] },
                "name": "helper", "description": "Looks", "delegation": "Look at it",
                "directory": serving.workspace(), "spawner_posture": posture(true),
            })),
        )
        .await;
    let status = spawned.status();
    let said = spawned.text().await.unwrap();
    assert!(status.is_success(), "{status}: {said}");
    let start = timeout(PROGRESS_DEADLINE, serving.provider.next_start())
        .await
        .expect("the Subagent's Provider is started");
    let mut subagent = McpClient::handed(start.broker().unwrap());
    let offered = async |client: &mut McpClient| {
        let listed = client.request("tools/list", json!({})).await;
        listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .filter(|name| FORGE_TOOLS.contains(&name.as_str()))
            .count()
    };
    assert_eq!(offered(&mut subagent).await, 5, "it reads and lists");
    let refused = subagent
        .refusal("create_issue", json!({ "title": "T", "body": "B" }))
        .await;
    assert!(refused.contains("read-only"), "{refused}");
    let watching = subagent
        .call_tool_raw("watch_pull_request", json!({ "number": 7 }))
        .await;
    assert!(watching.get("error").is_some(), "{watching}");

    // Its spawner is let change things again, and so is it.
    let changed = peer
        .ask_remote(
            REMOTE,
            Method::PUT,
            &format!("/v1/sessions/{id}/remote-parent-posture"),
            Some(&json!({ "spawner_posture": posture(false) })),
        )
        .await;
    assert!(changed.status().is_success(), "{}", changed.status());
    assert_eq!(offered(&mut subagent).await, 15);
    let local = subagent
        .call_tool_raw(
            "read_pull_request",
            json!({ "number": 7, "origin": "anywhere" }),
        )
        .await;
    assert_eq!(
        local["result"]["isError"], true,
        "it takes no origin: {local}"
    );
    assert!(hub.changes().is_empty());
    peer.shutdown().await;
    serving.shutdown().await;
}
