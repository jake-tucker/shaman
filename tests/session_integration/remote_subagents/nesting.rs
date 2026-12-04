//! What a remote brokered Subagent's own Agent may spawn on the Serving
//! Server: Subagents of its own there, held to the caps its Peer passed on
//! as well as the Serving Server's, counting as deep as the Peer counts
//! above it — and never anything on another Remote (ADR-0044, ADR-0095).

use super::*;

#[tokio::test]
async fn a_remote_subagent_spawns_beneath_itself_within_the_peers_caps_and_reaches_no_remote() {
    let mut paired = PairedServers::start("remote-nesting", timings()).await;
    let session_id = SessionId::new();
    let mut request = spawn_request(
        session_id,
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    // It stands second on the Peer, whose Broker lets a tree stand three
    // deep: one Subagent more may stand beneath it, and no more.
    request["origin_max_depth"] = json!(3);
    spawned(&paired.peer, &request).await;
    let start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("the Subagent's Provider is asked to start");
    let handoff = start
        .broker()
        .cloned()
        .expect("a remote brokered Subagent is handed the Broker");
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

    let tools = client.request("tools/list", json!({})).await;
    let names = tools["tools"]
        .as_array()
        .expect("the Tools are listed")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"spawn_subagent"), "{names:?}");
    assert!(
        !names.contains(&"list_remotes"),
        "a remote Subagent reaches no other Remote: {names:?}"
    );

    let spawn = |name: &str| {
        json!({
            "provider": "claude",
            "model": "haiku",
            "name": name,
            "description": "Read the tests",
            "prompt": "Read the tests.",
        })
    };
    let child = client.spawn_subagent(spawn("reader")).await;
    let grandchild_start = timeout(PROGRESS_DEADLINE, paired.serving.provider.next_start())
        .await
        .expect("its own Subagent's Provider is asked to start");
    let child_handoff = grandchild_start
        .broker()
        .cloned()
        .expect("its Subagent is handed the Broker too");
    let mut child_session = grandchild_start.succeed(AgentIdentity {
        agent: AgentId::new("claude-agent"),
        selection: haiku(),
    });
    timeout(PROGRESS_DEADLINE, child_session.next_turn())
        .await
        .expect("its Subagent is delegated to")
        .succeed();
    let snapshot = read_session(&paired.serving, child).await;
    assert_eq!(snapshot.session.parent, Some(session_id));
    assert_eq!(snapshot.session.remote_parent, None);

    let mut child_client = McpClient::handed(&child_handoff);
    child_client.initialize().await;
    let refusal = child_client
        .refusal("spawn_subagent", spawn("deeper"))
        .await;
    assert!(
        refusal.contains("at most 3"),
        "a fourth Session would pass the Peer's depth: {refusal}"
    );

    paired.shutdown().await;
}

/// The input schema `client` is listed for `spawn_subagent`.
async fn spawn_schema(client: &mut McpClient) -> Value {
    let tools = client.request("tools/list", json!({})).await;
    tools["tools"]
        .as_array()
        .expect("the Tools are listed")
        .iter()
        .find(|tool| tool["name"] == json!("spawn_subagent"))
        .expect("spawn_subagent is listed")["inputSchema"]
        .clone()
}

#[tokio::test]
async fn a_remote_subagent_reaches_other_directories_here_as_this_servers_setting_says_and_no_remote()
 {
    use shaman::protocol::SettingMutation;

    let mut paired = PairedServers::start("remote-nesting-profile", timings()).await;
    let request = spawn_request(
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        paired.serving.workspace(),
    );
    let (_provider, mut client) = handed_subagent(&mut paired, &request).await;

    let schema = spawn_schema(&mut client).await;
    assert!(
        schema["properties"].get("directory").is_some(),
        "this Server lets its Subagents reach other directories: {schema}"
    );
    assert!(
        schema["properties"].get("origin").is_none(),
        "a remote Subagent is offered no Remote: {schema}"
    );
    let mut on_a_remote = local_spawn("reader");
    on_a_remote["origin"] = json!(REMOTE);
    let refused = client.call_tool("spawn_subagent", on_a_remote).await;
    assert_eq!(refused["isError"], json!(true), "{refused}");

    paired
        .serving
        .mutate_setting(SettingMutation::BrokerCrossWorkspaceSubagents { value: Some(false) })
        .await;
    let schema = spawn_schema(&mut client).await;
    assert!(
        schema["properties"].get("directory").is_none(),
        "with this Server's setting off it reaches no other directory: {schema}"
    );
    let mut elsewhere = local_spawn("reader");
    elsewhere["directory"] = json!(paired.serving.workspace());
    let refused = client.call_tool("spawn_subagent", elsewhere).await;
    assert_eq!(refused["isError"], json!(true), "{refused}");
    assert!(
        paired.serving.provider.try_next_start().is_none(),
        "nothing refused is spawned"
    );

    paired.shutdown().await;
}
