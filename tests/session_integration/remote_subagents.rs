//! Remote brokered Subagents, as the Serving Server holding them sees them
//! (ADR-0095): a Peer spawns one here beneath a Session of its own, follows
//! it, sends it more work and keeps its inherited Approval Posture current,
//! over first-class Pairing routes only that Peer is answered on; while any
//! Client of this Server, and any other Peer, may still see it, answer what
//! it asks and stop it.
//!
//! Each test pairs Servers in-process over loopback mutual-key TLS (see
//! [`crate::support::paired_servers`]) and asks the Serving Server through
//! its Peer's own `/v1/remotes` proxy, as a paired Server's own requests
//! travel, so the Serving listener names and proves the Peer asking exactly
//! as it does between two machines. Each asserts on what the Serving Server
//! answers its Peers and its own Clients, and on what its Provider double
//! is asked.

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::protocol::{
    AgentId, AgentIdentity, AgentSelection, ModelId, ProviderId, SessionErrorCode, SessionId,
    SessionSnapshot, SpawnBrokeredSubagentResponse,
};
use shaman::provider::ProviderEvent;
use shaman::server::ServerTimings;
use tokio::time::timeout;

use crate::support::PROGRESS_DEADLINE;
use crate::support::broker::McpClient;
use crate::support::paired_servers::{HostedServer, PairedServers, REMOTE};
use crate::support::provider::{ControlledProvider, ControlledProviderSession};

mod access;
mod ceilings;
mod delegations;
mod events;
mod ids;
mod metering;
mod nesting;
mod pairing_ends;
mod posture;
mod readings;
mod restarts;
mod spawning;

/// The timings every Server below runs by: its streams' keep-alive and the
/// rest at a scale no test waits out.
fn timings() -> ServerTimings {
    ServerTimings {
        sse_keepalive_interval: std::time::Duration::from_millis(50),
        orphaned_subagent_retry: std::time::Duration::from_millis(50),
        shutdown_grace: std::time::Duration::from_millis(5),
        ..ServerTimings::default()
    }
}

/// The Agent Selection a Claude Subagent on Haiku runs under.
fn haiku() -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("haiku"),
        options: Vec::new(),
    }
}

/// What a Peer asks to spawn a Subagent as `session_id`, beneath its Session
/// `parent`, heading its tree `root`, to work in `directory`.
fn spawn_request(
    session_id: SessionId,
    parent: SessionId,
    root: SessionId,
    directory: &std::path::Path,
) -> Value {
    json!({
        "session_id": session_id,
        "parent_session_id": parent,
        "root_session_id": root,
        "delegator_name": "planner",
        "ancestor_depth": 1,
        "origin_max_depth": 4,
        "origin_max_concurrent": 10,
        "selection": haiku(),
        "name": "researcher",
        "description": "Map the seams",
        "delegation": "Map the seams of the storage layer.",
        "directory": directory,
    })
}

/// What the Serving Server answers `peer` asking it to spawn what `request`
/// asks.
async fn spawn(peer: &HostedServer, request: &Value) -> reqwest::Response {
    peer.ask_remote(
        REMOTE,
        Method::POST,
        "/v1/brokered-subagents",
        Some(request),
    )
    .await
}

/// The Subagent `request` asks for, spawned for `peer`.
async fn spawned(peer: &HostedServer, request: &Value) -> SpawnBrokeredSubagentResponse {
    let response = spawn(peer, request).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{:?}",
        response.text().await
    );
    response.json().await.expect("decode the spawn's answer")
}

/// The Session error code a refusal names.
async fn refused_with(response: reqwest::Response) -> (StatusCode, SessionErrorCode) {
    let status = response.status();
    let body: Value = response.json().await.expect("a refusal is a Session error");
    (
        status,
        serde_json::from_value(body["code"].clone()).expect("a refusal names its code"),
    )
}

/// The Subagent's own Provider started on `provider`'s double, and the first
/// Turn it is asked to run, taken up: what that Turn was handed.
async fn run_spawned(provider: &mut ControlledProvider) -> (ControlledProviderSession, String) {
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start");
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: haiku(),
    });
    let turn = timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the Delegation reaches the Subagent's Provider");
    let prompt = turn.prompt().to_owned();
    turn.succeed();
    (session, prompt)
}

/// `session_id` as `server` reads it to its own Clients.
async fn read_session(server: &HostedServer, session_id: SessionId) -> SessionSnapshot {
    let response = server
        .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.expect("decode the Session")
}

/// Has `provider` write `text` as one whole Agent Message, each event taken
/// up by the Provider actor before the next is sent.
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

/// How `peer` reads the remote brokered Subagent `session_id`, as the
/// Serving Server answers it.
async fn brokered_reading(peer: &HostedServer, session_id: SessionId) -> reqwest::Response {
    peer.ask_remote(
        REMOTE,
        Method::GET,
        &format!("/v1/sessions/{session_id}/brokered-reading"),
        None,
    )
    .await
}

/// Reads `session_id` on `server` until `predicate` holds of it.
async fn read_until(
    server: &HostedServer,
    session_id: SessionId,
    what: &str,
    predicate: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = read_session(server, session_id).await;
            if predicate(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"))
}

/// A remote brokered Subagent spawned for the Peer of `paired`, its first
/// Turn under way on the Serving Server's Provider double.
async fn working_subagent(paired: &mut PairedServers) -> (SessionId, ControlledProviderSession) {
    let session_id = SessionId::new();
    spawned(
        &paired.peer,
        &spawn_request(
            session_id,
            SessionId::new(),
            SessionId::new(),
            paired.serving.workspace(),
        ),
    )
    .await;
    let (provider, _) = run_spawned(&mut paired.serving.provider).await;
    (session_id, provider)
}

/// What the Serving Server answers `peer` sending the remote brokered
/// Subagent `session_id` the Delegation `request` asks.
async fn delegate(
    peer: &HostedServer,
    session_id: SessionId,
    request: &Value,
) -> reqwest::Response {
    peer.ask_remote(
        REMOTE,
        Method::POST,
        &format!("/v1/sessions/{session_id}/delegations"),
        Some(request),
    )
    .await
}

/// A Delegation the Peer's Agent `planner` sends, named `act`.
fn delegation(act: shaman::protocol::ActId, message: &str, delivery: &str) -> Value {
    json!({
        "act_id": act,
        "delegator_session_id": SessionId::new(),
        "delegator_name": "planner",
        "message": message,
        "origin_max_concurrent": 10,
        "delivery": delivery,
    })
}

/// The Delegation `message` as the Subagent's Provider receives it from
/// the Peer's Agent `planner` on the Peer `peer_name`.
fn delegated(peer_name: &str, message: &str) -> String {
    format!("Delegated to you through Shaman by the agent \"planner\" on {peer_name}.\n\n{message}")
}

/// The name the Serving Server of `paired` knows its Peer by.
async fn peer_name(paired: &PairedServers) -> String {
    paired
        .serving
        .peers()
        .await
        .into_iter()
        .find(|peer| peer.fingerprint == paired.peer_fingerprint)
        .expect("the Serving Server lists its Peer")
        .name
}

/// Reads `session_id` on `server` until it is gone.
async fn until_gone(server: &HostedServer, session_id: SessionId, what: &str) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let response = server
                .ask(Method::GET, &format!("/v1/sessions/{session_id}"), None)
                .await;
            if response.status() == StatusCode::NOT_FOUND {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// A remote brokered Subagent spawned for the Peer of `paired` as
/// `request` asks, its first Turn under way, and the MCP client its own
/// Agent is on the Serving Server's Broker.
async fn handed_subagent(
    paired: &mut PairedServers,
    request: &Value,
) -> (ControlledProviderSession, McpClient) {
    spawned(&paired.peer, request).await;
    started_on_broker(&mut paired.serving.provider).await
}

/// The next brokered Subagent's Provider started on `provider`'s double, its
/// first Turn taken up, and the MCP client its Agent is.
async fn started_on_broker(
    provider: &mut ControlledProvider,
) -> (ControlledProviderSession, McpClient) {
    let start = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start");
    let handoff = start
        .broker()
        .cloned()
        .expect("a brokered Subagent is handed the Broker");
    let mut session = start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: haiku(),
    });
    timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the Delegation reaches the Subagent's Provider")
        .succeed();
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    (session, client)
}

/// What a Subagent's Agent asks `spawn_subagent` to spawn on the Serving
/// Server, named `name`.
fn local_spawn(name: &str) -> Value {
    json!({
        "provider": "claude",
        "model": "haiku",
        "name": name,
        "description": "Read the tests",
        "prompt": "Read the tests.",
    })
}
