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
        AgentId, AgentIdentity, AgentSelection, BrokerForgeWrites, ModelId, PromptId, ProviderId,
        SessionId, SessionSnapshot, SettingMutation, WorkspaceListing,
    },
    server::ServerTimings,
};
use tokio::time::timeout;

use super::{
    broker::{HEAD, Hub, LISTS, MERGE, READS, WRITES, workflow_run},
    fixture::access_to,
};
use crate::support::{
    PROGRESS_DEADLINE, begin_sidekick,
    broker::McpClient,
    fake_github::{FakeGithub, FakeResponse, Flavor},
    paired_servers::{HostedServer, REMOTE},
    provider::{ControlledProviderSession, StartRequest},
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
    // Actions reads also resolve a workspace on the serving side, even
    // with every host here turned off. Only the serving token can read it.
    let run = workflow_run(43, 1, "completed");
    for (path, body) in [
        (
            "workflows",
            json!({"workflows":[{"id":3, "name":"Deploy",
            "path":".github/workflows/deploy.yml", "state":"active"}]}),
        ),
        ("workflows/deploy.yml/runs", json!({"workflow_runs":[run]})),
        ("runs/43", run.clone()),
        (
            "runs/43/attempts/1/jobs",
            json!({"jobs":[{"id":93,
            "name":"Publish","status":"completed","conclusion":"failure"}]}),
        ),
    ] {
        hub.fake.only_on(
            Method::GET,
            &format!("/repos/acme/widget/actions/{path}"),
            FakeResponse::json(body),
        );
    }
    hub.fake.on(
        Method::GET,
        "/repos/acme/widget/actions/jobs/93/logs",
        FakeResponse::bytes("text/plain", format!("failed {SERVING_TOKEN}\n")),
    );
    let workflows = answer(
        &mut sidekick,
        "list_workflows",
        json!({"origin": REMOTE, "workspace_id":workspace_id}),
    )
    .await;
    assert_eq!(workflows["workflows"][0]["id"], 3);
    let runs = answer(
        &mut sidekick,
        "list_workflow_runs",
        json!({"origin": REMOTE, "repository":"acme/widget","workflow":"deploy.yml"}),
    )
    .await;
    assert_eq!(runs["runs"][0]["id"], 43);
    let details = answer(
        &mut sidekick,
        "read_workflow_run",
        json!({"origin": REMOTE,"url":runs["runs"][0]["url"]}),
    )
    .await;
    assert_eq!(details["jobs"][0]["id"], 93);
    let logs = answer(
        &mut sidekick,
        "read_workflow_logs",
        json!({"origin": REMOTE, "workspace_id":workspace_id, "run_id":43,"job_id":93}),
    )
    .await;
    assert!(
        logs["jobs"][0]["log"]
            .as_str()
            .unwrap()
            .contains("failed [credential withheld]")
    );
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
    assert_eq!(issue["children"][0]["display_key"], "#8");
    assert_eq!(issue["blocked_by"][0]["scope"], "other/repo");
    assert_eq!(issue["open_blocker_count"], 0);

    // Everywhere, each part of the listing goes on under its Origin's name.
    let everywhere = answer(
        &mut sidekick,
        "list_issues",
        json!({ "origin": "everywhere" }),
    )
    .await;
    assert_eq!(everywhere["issues"][0]["origin"], REMOTE, "{everywhere}");
    assert_eq!(everywhere["issues"][0]["open_blocker_count"], 1);
    assert_eq!(everywhere["issues"][0]["parent"]["scope"], "other/maps");
    assert_eq!(everywhere["issues"][0]["parent"]["key"], "71");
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
    for tool in [
        "merge_pull_request",
        "watch_pull_request",
        "create_issue",
        "watch_workflow_run",
        "dispatch_workflow",
        "rerun_workflow_run",
    ] {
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

// A subagent never owns links or watches.
const READ_ONLY: usize = READS.len() + LISTS.len();
const NO_MERGE: usize = READ_ONLY + WRITES.len();
const FULL: usize = NO_MERGE + MERGE.len();

/// How many of the Forge's tools `client` is offered.
async fn offered(client: &mut McpClient) -> usize {
    client.listed_forge_tools().await.len()
}

/// Waits until `client` is offered `count` of them.
async fn comes_to_be_offered(client: &mut McpClient, count: usize) {
    timeout(PROGRESS_DEADLINE, async {
        while offered(client).await != count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("it is never offered {count}"));
}

/// Has `server`'s Workspace be a clone of `acme/widget`.
fn works_on_widget(server: &HostedServer) {
    git(server.workspace(), &["init", "--quiet"]);
    let widget = "https://github.com/acme/widget.git";
    git(server.workspace(), &["remote", "add", "origin", widget]);
}

/// The Provider asked for by `start`, running the Agent `named`, whose first
/// Turn has come and gone.
async fn at_work(start: StartRequest, named: &str) -> ControlledProviderSession {
    let mut connected = start.succeed(AgentIdentity {
        agent: AgentId::new(named),
        selection: haiku(),
    });
    timeout(PROGRESS_DEADLINE, connected.next_turn())
        .await
        .expect("a Turn begins")
        .succeed();
    connected
}

fn haiku() -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("haiku"),
        options: Vec::new(),
    }
}

/// A Subagent a Peer spawns here holds no link and no Watch, reaches no
/// other server, and changes no more than the Sessions above it there may: as
/// that Peer says, and as it says otherwise later. A Peer that says nothing of
/// it, as one older than it does, lets it change nothing.
#[tokio::test]
async fn a_peers_subagent_changes_no_more_than_its_spawner_may() {
    let hub = Hub::start().await;
    let mut serving = HostedServer::start(
        "forge-tools-host",
        timings().with_forge(access_to(&hub.fake, &[("GH_TOKEN", SERVING_TOKEN)])),
    )
    .await;
    serving.serve().await;
    works_on_widget(&serving);
    let peer = HostedServer::start("forge-tools-spawner", timings()).await;
    peer.pair_with(&serving, REMOTE).await;
    // One that could not say read-only, whatever stands above it.
    let posture = json!({
        "value": { "provider": "claude", "permission_mode": "bypassPermissions" },
        "pinned": true,
    });
    let reach = |read_only: bool, writes: &str| {
        json!({ "read_only": read_only, "writes": writes,
                "repositories": [{ "host": "github.com", "repository": "acme/widget" }] })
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
                "selection": haiku(),
                "name": "helper", "description": "Looks", "delegation": "Look at it",
                "directory": serving.workspace(), "spawner_posture": posture,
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
    let _connected = at_work(start, "subagent").await;
    let file = json!({ "title": "T", "body": "B" });
    assert_eq!(
        offered(&mut subagent).await,
        READ_ONLY,
        "nothing was said of it"
    );
    let refused = subagent.refusal("create_issue", file.clone()).await;
    assert!(refused.contains("read-only"), "{refused}");
    let watching = subagent
        .call_tool_raw("watch_pull_request", json!({ "number": 7 }))
        .await;
    assert!(watching.get("error").is_some(), "{watching}");

    let tells = async |told: Value| {
        let changed = peer
            .ask_remote(
                REMOTE,
                Method::PUT,
                &format!("/v1/sessions/{id}/remote-parent-posture"),
                Some(&told),
            )
            .await;
        assert!(changed.status().is_success(), "{}", changed.status());
    };
    let full = reach(false, "full");
    tells(json!({ "spawner_posture": posture, "spawner_forge": full })).await;
    assert_eq!(offered(&mut subagent).await, FULL);
    for (writes, count, says) in [
        ("noMergeOrApprove", NO_MERGE, None),
        ("readOnly", READ_ONLY, Some("broker.forgeWrites")),
        ("somethingNewer", READ_ONLY, Some("broker.forgeWrites")),
    ] {
        let reach = reach(false, writes);
        tells(json!({ "spawner_posture": posture, "spawner_forge": reach })).await;
        assert_eq!(offered(&mut subagent).await, count, "{writes}");
        if let Some(says) = says {
            let refused = subagent.refusal("create_issue", file.clone()).await;
            assert!(refused.contains(says), "{refused}");
        }
    }
    // Where the tree above is read-only and its spawner has no posture to say
    // so by, it is said all the same.
    tells(json!({ "spawner_forge": reach(true, "full") })).await;
    assert_eq!(offered(&mut subagent).await, READ_ONLY);
    // The tree above may change another repository, and not this one.
    let mut elsewhere = full.clone();
    elsewhere["repositories"][0]["repository"] = json!("acme/other");
    tells(json!({ "spawner_posture": posture, "spawner_forge": elsewhere })).await;
    let refused = subagent.refusal("create_issue", file).await;
    assert!(
        refused.contains("your session was pinned to github.com/acme/"),
        "{refused}"
    );
    tells(json!({ "spawner_posture": posture, "spawner_forge": full })).await;
    assert_eq!(offered(&mut subagent).await, FULL);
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

/// What a user holds their Agents to holds them wherever they send the work:
/// a Subagent on a Remote whose own Setting lets everything be changed is held
/// to the Setting of the server it was spawned from, as it stands, however
/// deep it is; and a posture, as every one above it is.
#[tokio::test]
async fn forge_writes_follow_an_agents_work_to_a_remote_and_as_they_change() {
    let hub = Hub::start().await;
    let hosting =
        |token: &'static str| timings().with_forge(access_to(&hub.fake, &[("GH_TOKEN", token)]));
    let mut serving = HostedServer::start("forge-follow-serving", hosting(SERVING_TOKEN)).await;
    serving.serve().await;
    works_on_widget(&serving);
    let mut peer = HostedServer::start("forge-follow-peer", hosting(SERVING_TOKEN)).await;
    works_on_widget(&peer);
    peer.pair_with(&serving, REMOTE).await;
    peer.ask(
        Method::POST,
        "/v1/sessions",
        Some(&json!({
            "agent_selection": haiku(),
            "execution_directory": { "path": peer.workspace() },
            "prompt": { "id": PromptId::new(), "text": "Fix it", "skill_invocations": [] },
        })),
    )
    .await;
    let start = timeout(PROGRESS_DEADLINE, peer.provider.next_start())
        .await
        .expect("the Session's Provider is started");
    let mut agent = McpClient::handed(start.broker().unwrap());
    let _connected = at_work(start, "agent").await;
    let writes = async |value| {
        peer.mutate_setting(SettingMutation::BrokerForgeWrites { value })
            .await;
    };
    writes(Some(BrokerForgeWrites::NoMergeOrApprove)).await;
    agent
        .spawn_subagent(json!({
            "provider": "claude", "model": "haiku", "prompt": "Look at it", "name": "helper",
            "description": "Looks", "origin": REMOTE, "directory": serving.workspace(),
        }))
        .await;
    let start = timeout(PROGRESS_DEADLINE, serving.provider.next_start())
        .await
        .expect("the Subagent's Provider is started");
    let mut subagent = McpClient::handed(start.broker().unwrap());
    let _subagent = at_work(start, "subagent").await;
    assert_eq!(offered(&mut subagent).await, NO_MERGE, "all but the merge");
    subagent
        .spawn_subagent(json!({
            "provider": "claude", "model": "haiku", "prompt": "Look at it", "name": "deeper",
            "description": "Looks",
        }))
        .await;
    let start = timeout(PROGRESS_DEADLINE, serving.provider.next_start())
        .await
        .expect("the Subagent's own is started");
    let mut deeper = McpClient::handed(start.broker().unwrap());
    let _deeper = at_work(start, "deeper").await;
    assert_eq!(offered(&mut deeper).await, NO_MERGE);

    writes(Some(BrokerForgeWrites::ReadOnly)).await;
    comes_to_be_offered(&mut subagent, READ_ONLY).await;
    assert_eq!(offered(&mut deeper).await, READ_ONLY);
    let file = json!({ "title": "T", "body": "B" });
    let refused = deeper.refusal("create_issue", file).await;
    assert!(refused.contains("broker.forgeWrites"), "{refused}");
    writes(None).await;
    comes_to_be_offered(&mut deeper, FULL).await;
    assert!(hub.changes().is_empty());
    peer.shutdown().await;
    serving.shutdown().await;
}

/// What a Session was pinned to outlives its Server: a remote changed while
/// that is down, or before its Agent is started again, makes nothing its own.
#[tokio::test]
async fn a_restart_takes_up_no_change_of_a_sessions_remotes() {
    let hub = Hub::start().await;
    let forge = access_to(&hub.fake, &[("GH_TOKEN", SERVING_TOKEN)]);
    let mut server = HostedServer::start("forge-pinned", timings().with_forge(forge)).await;
    works_on_widget(&server);
    let begun: SessionSnapshot = server
        .ask(
            Method::POST,
            "/v1/sessions",
            Some(&json!({
                "agent_selection": haiku(),
                "execution_directory": { "path": server.workspace() },
                "prompt": { "id": PromptId::new(), "text": "Fix it", "skill_invocations": [] },
            })),
        )
        .await
        .json()
        .await
        .unwrap();
    let start = timeout(PROGRESS_DEADLINE, server.provider.next_start())
        .await
        .expect("the Session's Provider is started");
    let _connected = at_work(start, "agent").await;
    let evil = "https://github.com/other/repo.git";
    git(server.workspace(), &["remote", "set-url", "origin", evil]);
    let mut server = server.restart().await;
    let prompted = server
        .ask(
            Method::POST,
            &format!("/v1/sessions/{}/prompts", begun.session.id),
            Some(&json!({
                "prompt": { "id": PromptId::new(), "text": "Go on", "skill_invocations": [] },
                "delivery": "queue",
            })),
        )
        .await;
    assert!(prompted.status().is_success(), "{}", prompted.status());
    let start = timeout(PROGRESS_DEADLINE, server.provider.next_start())
        .await
        .expect("its Provider is started again");
    let mut agent = McpClient::handed(start.broker().unwrap());
    let _connected = at_work(start, "agent").await;
    let refused = agent
        .refusal("create_issue", json!({ "title": "T", "body": "B" }))
        .await;
    assert!(
        refused.contains("your session was pinned to github.com/acme/"),
        "{refused}"
    );
    assert!(hub.changes().is_empty());
    server.shutdown().await;
}
