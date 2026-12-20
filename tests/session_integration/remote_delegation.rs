//! Remote brokered Subagents, as the Server of the Session that spawned them
//! sees them (ADR-0095): an Agent here spawns a Subagent on a paired Remote,
//! reads it, sends it more work, waits on it and stops it by its id alone,
//! hears its Reports, and finds it in its tree, while its Server follows it
//! there, rolls its work and what it asks up into the parent Session, and
//! keeps all of that straight across the Remote not answering, either Server
//! restarting, the parent being deleted, and the Pairing ending.
//!
//! Each test pairs Servers in-process over loopback mutual-key TLS (see
//! [`crate::support::paired_servers`]): the Peer is the Server whose Session
//! delegates, acting as the MCP client its Agent is, and the Serving Server
//! is the Remote the Subagent lives on. Each asserts on what the Peer's
//! Agent is answered and told, what the Peer's own Clients read, and what
//! the Serving Server's Provider double is asked.

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::protocol::{
    Activity, ActivityStatus, AgentId, AgentIdentity, AgentSelection, CreateSessionRequest,
    ExecutionDirectory, InitialPrompt, ModelId, PromptId, ProviderId, Remote, SessionId,
    SessionSnapshot, SubagentTreeSnapshot,
};
use shaman::provider::{ProviderEvent, Report};
use shaman::server::ServerTimings;
use tokio::time::timeout;

use crate::session_integration::subagent_tree::open_tree;
use crate::support::PROGRESS_DEADLINE;
use crate::support::broker::McpClient;
use crate::support::paired_servers::{HostedServer, PairedServers, REMOTE};
use crate::support::provider::{ControlledProvider, ControlledProviderSession, as_subagent};

mod caps;
mod compatibility;
mod failures;
mod follow_ups;
mod grants;
mod metering;
mod posture;
mod questionnaires;
mod queued;
mod spawning;
mod standing;
mod tree;
mod users;
mod whole_chain;

/// The timings every Server below runs by: its streams' keep-alive, its
/// retries and its silences at a scale no test waits out.
fn timings() -> ServerTimings {
    ServerTimings {
        sse_keepalive_interval: std::time::Duration::from_millis(50),
        orphaned_subagent_retry: std::time::Duration::from_millis(50),
        remote_retry_interval: std::time::Duration::from_millis(50),
        remote_subagent_retry_max: std::time::Duration::from_millis(200),
        remote_silence_limit: std::time::Duration::from_millis(500),
        remote_reach_timeout: std::time::Duration::from_secs(2),
        broker_wait_second: std::time::Duration::from_millis(20),
        broker_wait_progress_interval: std::time::Duration::from_millis(100),
        shutdown_grace: std::time::Duration::from_millis(5),
        ..ServerTimings::default()
    }
}

/// The Agent Selection a Claude Session on `model` runs under.
fn claude(model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new(model),
        options: Vec::new(),
    }
}

/// A Session on the Peer whose first Turn is working, the Provider double
/// running it, and the MCP client its Agent is on the Peer's Broker.
struct Delegating {
    caller: SessionId,
    caller_provider: ControlledProviderSession,
    client: McpClient,
}

/// A Session on `server`, its first Turn working on its Provider double, and
/// the MCP client its Agent is.
async fn delegating(server: &mut HostedServer) -> Delegating {
    let directory = server.workspace().to_owned();
    delegating_in(server, &directory).await
}

/// A Sidekick's Session on `server`, begun in its Sidekick Workspace, its
/// first Turn working, and the MCP client its Agent is.
async fn sidekick(server: &mut HostedServer) -> Delegating {
    let resolved: shaman::protocol::ResolvedWorkspace = server
        .ask(Method::POST, "/v1/workspaces/sidekick", None)
        .await
        .json()
        .await
        .expect("decode the Sidekick Workspace");
    let directory = resolved
        .execution_directory
        .expect("the Sidekick Workspace is somewhere a Session can work")
        .path;
    delegating_in(server, &directory).await
}

/// A Session on `server` working in `directory`, its first Turn working on
/// its Provider double, and the MCP client its Agent is.
async fn delegating_in(server: &mut HostedServer, directory: &std::path::Path) -> Delegating {
    let descriptor = server.descriptor();
    let request = CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: Some(claude("opus")),
        execution_directory: ExecutionDirectory {
            path: directory.to_owned(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: "Plan the work".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    };
    let created = crate::session_integration::support::create_session(&descriptor, &request).await;
    let start = timeout(PROGRESS_DEADLINE, server.provider.next_start())
        .await
        .expect("the Session's Provider is asked to start");
    let handoff = start
        .broker()
        .cloned()
        .expect("a Provider start carries the Broker handoff");
    let mut caller_provider = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: claude("opus"),
    });
    timeout(PROGRESS_DEADLINE, caller_provider.next_turn())
        .await
        .expect("the first Turn reaches the Provider")
        .succeed();
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    Delegating {
        caller: created.session.id,
        caller_provider,
        client,
    }
}

/// `spawn_subagent`'s arguments for a Subagent named Researcher on the
/// Remote's Haiku, working in `directory` there.
fn remote_researcher(directory: &std::path::Path) -> Value {
    json!({
        "provider": "claude",
        "model": "haiku",
        "name": "Researcher",
        "description": "Map the seams",
        "prompt": "Map the seams of the storage layer.",
        "origin": REMOTE,
        "directory": directory,
    })
}

/// What `spawn_subagent` answers the Agent of `delegating` asking for a
/// Subagent on the Remote, working in `directory` there.
async fn spawn_remote(delegating: &mut Delegating, directory: &std::path::Path) -> Value {
    let result = delegating
        .client
        .call_tool("spawn_subagent", remote_researcher(directory))
        .await;
    assert_ne!(
        result["isError"],
        json!(true),
        "spawn_subagent answers: {result}"
    );
    result["structuredContent"].clone()
}

/// The Subagent's own Provider started on `provider`'s double, and its
/// first Turn taken up: what that Turn was handed.
async fn run_spawned(provider: &mut ControlledProvider) -> (ControlledProviderSession, String) {
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start on the Remote");
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: claude("haiku"),
    });
    let turn = timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the Delegation reaches the Subagent's Provider");
    let prompt = turn.prompt().to_owned();
    turn.succeed();
    (session, prompt)
}

/// A Subagent spawned on the Remote by the Agent of `delegating`, its first
/// Turn under way on the Serving Server's Provider double.
async fn working_remote(
    paired: &mut PairedServers,
    delegating: &mut Delegating,
) -> (SessionId, ControlledProviderSession) {
    let directory = paired.serving.workspace().to_owned();
    let answer = spawn_remote(delegating, &directory).await;
    let session_id = serde_json::from_value(answer["session_id"].clone())
        .expect("the answer names the Subagent's Session");
    let (provider, _) = run_spawned(&mut paired.serving.provider).await;
    (session_id, provider)
}

/// The Remote the Peer of `paired` knows the Serving Server as.
async fn the_remote(paired: &PairedServers) -> Remote {
    let remotes: Vec<Remote> = paired
        .peer
        .ask(Method::GET, "/v1/pairing/remotes", None)
        .await
        .json()
        .await
        .expect("decode the Remotes");
    remotes
        .into_iter()
        .find(|remote| remote.name == REMOTE)
        .expect("the Peer knows the Serving Server")
}

/// `session_id` as `server` reads it to its own Clients.
async fn read_session(server: &HostedServer, session_id: SessionId) -> SessionSnapshot {
    let response = server
        .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.expect("decode the Session")
}

/// What `ask` answers, asked again every few milliseconds until `holds`
/// holds of it; failing, saying `what`, where it never does.
async fn asked_until<T>(
    what: &str,
    mut ask: impl AsyncFnMut() -> T,
    holds: impl Fn(&T) -> bool,
) -> T {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let answer = ask().await;
            if holds(&answer) {
                return answer;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"))
}

/// Reads `session_id` on `server` until `predicate` holds of it.
async fn read_until(
    server: &HostedServer,
    session_id: SessionId,
    what: &str,
    predicate: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    asked_until(
        what,
        async || read_session(server, session_id).await,
        predicate,
    )
    .await
}

/// The parent's tree, opened afresh until `predicate` holds of it.
async fn tree_until(
    server: &HostedServer,
    session_id: SessionId,
    what: &str,
    predicate: impl Fn(&SubagentTreeSnapshot) -> bool,
) -> SubagentTreeSnapshot {
    let descriptor = server.descriptor();
    asked_until(
        what,
        async || open_tree(&descriptor, session_id).await.0,
        predicate,
    )
    .await
}

/// The rows `snapshot` holds leading into `subagent`, in Transcript order.
fn rows_for(snapshot: &SessionSnapshot, subagent: SessionId) -> Vec<&Activity> {
    snapshot
        .activities
        .iter()
        .filter(|activity| {
            matches!(activity, Activity::Subagent { session_id, .. } if *session_id == subagent)
        })
        .collect()
}

/// The status of the latest row `snapshot` holds for `subagent`, and its
/// duration.
fn latest_row_status(
    snapshot: &SessionSnapshot,
    subagent: SessionId,
) -> Option<(ActivityStatus, Option<u64>)> {
    rows_for(snapshot, subagent)
        .last()
        .map(|activity| match activity {
            Activity::Subagent {
                status,
                duration_ms,
                ..
            } => (*status, *duration_ms),
            _ => unreachable!(),
        })
}

/// Has `provider` write `text` as one whole Agent Message.
async fn write_agent_message(provider: &ControlledProviderSession, text: &str) {
    for event in [
        ProviderEvent::AgentMessageStarted,
        ProviderEvent::AgentMessageDelta {
            content: text.to_owned(),
        },
        ProviderEvent::AgentMessageCompleted,
    ] {
        provider.emit_and_wait_until_observed(event).await;
    }
}

/// The working Turn of `provider` completes at its Provider's boundary.
async fn complete(provider: &ControlledProviderSession) {
    provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
}

/// The Reports the next steer of the caller's working Turn delivers.
async fn steered_reports(caller: &mut ControlledProviderSession) -> Vec<Report> {
    let steer = timeout(PROGRESS_DEADLINE, caller.next_steer())
        .await
        .expect("a Report steers the caller's working Turn");
    let reports = steer.reports().to_vec();
    steer.succeed();
    reports
}

/// The one Subagent Report `reports` holds, rendered.
fn the_subagent_report(reports: &[Report]) -> String {
    assert_eq!(reports.len(), 1, "one Report: {reports:?}");
    as_subagent(&reports[0]).to_string()
}

/// Waits until the Peer of `paired` follows nothing on the Serving Server:
/// a followed stream carries its keep-alive every few dozen milliseconds, so
/// a route that has carried nothing back for several of those follows none.
async fn until_unfollowed(paired: &PairedServers) {
    paired
        .serving
        .route()
        .wait_until_answers_stop(std::time::Duration::from_millis(400))
        .await;
}

/// The Subagent's own Provider started on `provider`'s double, its first
/// Turn taken up, and the MCP client its Agent is on its own Server's
/// Broker.
async fn run_spawned_on_broker(
    provider: &mut ControlledProvider,
) -> (ControlledProviderSession, McpClient) {
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start on the Remote");
    let handoff = start
        .broker()
        .cloned()
        .expect("a brokered Subagent is handed the Broker");
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: claude("haiku"),
    });
    timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the Delegation reaches the Subagent's Provider")
        .succeed();
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    (session, client)
}
