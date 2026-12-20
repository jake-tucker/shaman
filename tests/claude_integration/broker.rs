//! The Broker handed to Claude (ADR 0034, docs/validation/0408-claude-http-mcp-long-calls.md).
//!
//! A Session's CLI process is pointed with `--mcp-config` at a file naming the Broker's endpoint as
//! the MCP server `shaman`, the bearer token its launch was handed as a header, and a per-server
//! timeout above the longest call the Broker serves; `--allowedTools` allowlists the Broker's Tools
//! so calling one never raises an Approval. The token travels in that owner-only file rather than
//! on the command line, the file is gone once the process it served is, and a relaunch after a
//! restart is handed a token of its own. Every such launch also appends a note to the Agent's
//! system prompt saying the Broker is there, naming its Tools by the full names Claude gives them
//! so the Agent can select them (docs/validation/0408-claude-http-mcp-long-calls.md). With the
//! Broker turned off a launch carries none of it.
//!
//! A Subagent Report reaches a Claude Agent the way a Prompt does: as one stream-json user message
//! on its process's stdin (ADR 0035).

use crate::claude_integration::support::{
    CLAUDE_MODELS, Launch, LiveTurn, McpConfigFile, ScriptedClaude, conversation_arms,
    conversation_fixture, discovery_arms, errand_preamble, failed_errand_envelope, hosting,
    opened_session, session_where, settled_session,
};
use crate::support::{
    PROGRESS_DEADLINE, begin_sidekick,
    broker::{
        McpClient, takes_a_call_for_whoever_the_stream_says_whichever_comes_first,
        takes_a_call_naming_nothing_for_the_sessions_own_while_it_works_alone,
        tells_a_native_subagent_by_its_tool_use, untimed_sidekick_report,
    },
};
use serde_json::{Value, json};
use shaman::{
    protocol::{
        Activity, AdmitPromptRequest, CreateSessionRequest, InitialPrompt, MessageRole,
        PromptDelivery, PromptId, TurnStatus,
    },
    provider::{ClaudeRuntime, SubagentReport, SubagentReportOutcome},
};
use tokio::time::Duration;

/// One agent Message and the terminal result that Settles the Turn, from a loop the message began
/// at rest: the CLI reports it `queued` and at once `started`, and `completed` after that loop's
/// result (docs/validation/0407-claude-folded-steer.md, case B).
const ANSWERED: &str = r#"      lifecycle "$uuid" queued
      lifecycle "$uuid" started
      emit '{"type":"stream_event","event":{"type":"message_start","message":{"role":"assistant"}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Done"}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":0},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"result","subtype":"success","is_error":false,"duration_ms":5,"num_turns":1,"result":"Done","terminal_reason":"completed","session_id":"prov-session"}'
      lifecycle "$uuid" completed
"#;

/// A parent whose Agent waits on its Subagent in a Broker call, and a Subagent that answers its
/// Delegation — one fixture for both, since both are launches of the same CLI, told apart by what
/// they are handed. The parent's loop calls `wait_subagents` and holds; the Report that the
/// Subagent's settling writes to the parent's stdin arrives while that call runs, and the loop
/// folds it into its next request once the call answers, so one `result` answers the Prompt and
/// the Report (docs/validation/0421-broker-smoke.md, run 5; 0407-claude-folded-steer.md, case A).
fn waiting_parent_and_answering_child() -> String {
    format!(
        r#"    *'"type":"user"'*'Subagent report from Shaman'*)
      lifecycle "$uuid" queued
      emit '{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_wait","content":[{{"type":"text","text":"{{\"settled\":[{{\"status\":\"completed\"}}]}}"}}],"is_error":false}}]}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      lifecycle "$uuid" started
      emit '{{"type":"stream_event","event":{{"type":"message_start","message":{{"role":"assistant"}}}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      emit '{{"type":"stream_event","event":{{"type":"content_block_start","index":0,"content_block":{{"type":"text","text":"DONE Done"}}}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      emit '{{"type":"stream_event","event":{{"type":"content_block_stop","index":0}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      lifecycle "$uuid" completed
      emit '{{"type":"result","subtype":"success","is_error":false,"duration_ms":335410,"num_turns":6,"result":"DONE Done","terminal_reason":"completed","session_id":"prov-session"}}'
      lifecycle "$prompt" completed
      ;;
    *'"type":"user"'*'Survey the seams'*)
{ANSWERED}      ;;
    *'"type":"user"'*)
      prompt=$uuid
      lifecycle "$prompt" queued
      lifecycle "$prompt" started
      emit '{{"type":"stream_event","event":{{"type":"message_start","message":{{"role":"assistant"}}}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      emit '{{"type":"stream_event","event":{{"type":"content_block_start","index":0,"content_block":{{"type":"tool_use","id":"toolu_wait","name":"mcp__shaman__wait_subagents","input":{{}}}}}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      emit '{{"type":"stream_event","event":{{"type":"content_block_stop","index":0}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      emit '{{"type":"stream_event","event":{{"type":"message_stop"}},"parent_tool_use_id":null,"session_id":"prov-session"}}'
      ;;
"#
    )
}

/// A Turn calling each of the Broker's Tools once, as Claude names them, every call answered.
const BROKER_CALLS_TURN: &str = r#"      emit '{"type":"stream_event","event":{"type":"message_start","message":{"role":"assistant"}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_list","name":"mcp__shaman__list_providers","input":{}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":0},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_spawn","name":"mcp__shaman__spawn_subagent","input":{"provider":"codex","model":"gpt-5.5","name":"Scout","description":"Map the crates","prompt":"Map the crates."}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":1},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_read","name":"mcp__shaman__read_subagent","input":{"session_id":"child-session"}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":2},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"toolu_send","name":"mcp__shaman__send_to_subagent","input":{"session_id":"child-session","prompt":"More."}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":3},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":4,"content_block":{"type":"tool_use","id":"toolu_wait","name":"mcp__shaman__wait_subagents","input":{}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":4},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":5,"content_block":{"type":"tool_use","id":"toolu_stop","name":"mcp__shaman__stop_subagent","input":{"session_id":"child-session"}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":5},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"message_stop"},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_list","content":[{"type":"text","text":"{\"providers\":[]}"}],"is_error":false},{"type":"tool_result","tool_use_id":"toolu_spawn","content":"spawned","is_error":false},{"type":"tool_result","tool_use_id":"toolu_read","content":"working","is_error":false},{"type":"tool_result","tool_use_id":"toolu_send","content":"sent","is_error":false},{"type":"tool_result","tool_use_id":"toolu_wait","content":"settled","is_error":false},{"type":"tool_result","tool_use_id":"toolu_stop","content":"stopped","is_error":false}]},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"result","subtype":"success","is_error":false,"duration_ms":900,"num_turns":1,"result":"Delegated.","session_id":"prov-session"}'
"#;

/// The Broker's entry in an MCP config, which must be the only server the file names: the user's
/// own servers come from their own settings, never from a file Shaman wrote.
fn broker_server(config: &McpConfigFile) -> &Value {
    let servers = config.contents["mcpServers"]
        .as_object()
        .unwrap_or_else(|| panic!("the file names MCP servers: {}", config.contents));
    assert_eq!(
        servers.keys().collect::<Vec<_>>(),
        ["shaman"],
        "the file names the Broker and nothing else: {}",
        config.contents
    );
    &servers["shaman"]
}

/// Checks the note `launch` appends to the Agent's system prompt: it names each of the Broker's
/// Tools by the name Claude gives an MCP server's Tools and leaves the Agent's own subagent tools
/// where they are.
fn assert_carries_the_broker_note(launch: &Launch) {
    let note = launch.value("--append-system-prompt");
    for tool in [
        "mcp__shaman__list_providers",
        "mcp__shaman__spawn_subagent",
        "mcp__shaman__read_subagent",
        "mcp__shaman__stop_subagent",
        "mcp__shaman__list_workspaces",
        "mcp__shaman__read_visual_guide",
    ] {
        assert!(
            note.contains(tool),
            "the note names {tool} as the Agent would select it: {note:?}"
        );
    }
    assert!(
        note.contains("Shaman never re-routes them"),
        "the note leaves the Agent's own subagent tools in place: {note:?}"
    );
}

/// The bearer token the Broker's entry presents.
fn token(server: &Value) -> &str {
    server["headers"]["Authorization"]
        .as_str()
        .and_then(|header| header.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| panic!("the Broker's entry presents a bearer token: {server}"))
}

#[tokio::test]
async fn a_session_launch_carries_the_broker_config_and_allowlist_with_a_token() {
    let claude = conversation_fixture("      :\n");
    let live = LiveTurn::start(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-launch",
        "Which Providers could you delegate to?",
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;

    assert_eq!(
        launch.value("--allowedTools"),
        "mcp__shaman__*",
        "every Broker Tool is allowlisted, so none raises an Approval: {:?}",
        launch.arguments
    );
    let config = claude.mcp_config_of(&launch);
    assert!(
        config.path.is_absolute(),
        "the CLI is pointed at a file rather than handed JSON: {:?}",
        config.path
    );
    assert_eq!(
        config.permissions, "-rw-------",
        "only the user Shaman runs as may read the token in the file"
    );
    let server = broker_server(&config);
    assert_eq!(server["type"], "http");
    assert_eq!(server["url"], live.broker_url().as_str());
    assert_eq!(
        server["timeout"], 900_000,
        "the per-call limit stands above the Broker's longest call"
    );
    let token = token(server);
    assert!(
        launch
            .arguments
            .iter()
            .all(|argument| !argument.contains(token)),
        "the token never rides the command line, which other local users can read: {:?}",
        launch.arguments
    );
    assert!(
        !launch.carries("--strict-mcp-config"),
        "the user's own MCP servers still load beside the Broker: {:?}",
        launch.arguments
    );
    assert_carries_the_broker_note(&launch);

    live.shutdown().await;
    assert!(
        !config.path.exists(),
        "the file is removed once the process it served has stopped"
    );
}

/// The names `tools/list` answers with for the token `server`, a Broker entry in an MCP config,
/// presents — which is what Claude registers for the Agent.
async fn listed_tools(server: &Value) -> Vec<String> {
    let mut client = McpClient::presenting(
        server["url"]
            .as_str()
            .expect("the entry names the endpoint"),
        Some(format!("Bearer {}", token(server))),
    );
    client.initialize().await;
    client.request("tools/list", json!({})).await["tools"]
        .as_array()
        .expect("tools/list lists Tools")
        .iter()
        .map(|tool| {
            tool["name"]
                .as_str()
                .expect("every Tool is named")
                .to_owned()
        })
        .collect()
}

/// A Sidekick's launch is handed the same one `shaman` server and allowlist as any other, but its
/// token lists the Sidekick's own Tools and its note names them and what a Sidekick may not do; a
/// launch for a Session elsewhere is told nothing of them and its token lists none of them.
#[tokio::test]
async fn a_sidekicks_launch_is_handed_its_own_tools_and_note_and_another_sessions_is_not() {
    let claude = conversation_fixture("      :\n");
    let sidekick = LiveTurn::start_as_sidekick(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-sidekick",
        "What is going on across my work?",
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    assert_eq!(launch.value("--allowedTools"), "mcp__shaman__*");
    assert_carries_the_broker_note(&launch);
    let note = launch.value("--append-system-prompt");
    assert!(
        note.contains("You are a Sidekick") && note.contains("mcp__shaman__list_sessions"),
        "a Sidekick is told it is one, and of its own Tools: {note:?}"
    );
    assert!(
        note.contains("You cannot delete a session"),
        "and of what it may not do: {note:?}"
    );
    let config = claude.mcp_config_of(&launch);
    assert!(
        listed_tools(broker_server(&config))
            .await
            .contains(&"list_sessions".to_owned()),
        "its token is offered the Sidekick's Tools"
    );
    sidekick.shutdown().await;

    let claude = conversation_fixture("      :\n");
    let elsewhere = LiveTurn::start(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-not-sidekick",
        "Which Providers could you delegate to?",
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    let note = launch.value("--append-system-prompt");
    assert!(
        !note.contains("list_sessions") && !note.contains("Sidekick"),
        "a Session elsewhere is told nothing of a Sidekick's Tools: {note:?}"
    );
    let tools = listed_tools(broker_server(&claude.mcp_config_of(&launch))).await;
    assert!(
        !tools.contains(&"list_sessions".to_owned()),
        "nor is its token offered them: {tools:?}"
    );
    assert!(
        tools.contains(&"list_workspaces".to_owned()),
        "though it is offered list_workspaces, as every Agent is: {tools:?}"
    );
    elsewhere.shutdown().await;
}

/// A Sidekick launched once Memories exist is handed, in the note appended to its system prompt,
/// the titles of those most recently changed beside the memory_id each is recalled by, and nothing
/// of what they say; one launched while there were none is told nothing of them.
#[tokio::test]
async fn a_sidekick_launched_once_memories_exist_is_told_their_titles_and_one_launched_before_is_not()
 {
    // Beginning a Session runs Errands, which fail at once rather than reach the conversation.
    let claude = ScriptedClaude::with_preamble(
        &errand_preamble(&failed_errand_envelope()),
        &conversation_arms(ANSWERED),
    );
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let (server, client) = hosting(&claude, "claude-sidekick-memories", state_dir.path()).await;
    let first = begin_sidekick(&client).await;
    settled_session(&client, first, 0).await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    let before = launch.value("--append-system-prompt").to_owned();
    assert!(
        before.contains("You are a Sidekick") && !before.contains("memory_id"),
        "a Sidekick launched while there are no Memories is told nothing of them: {before:?}"
    );
    let entry = broker_server(&claude.mcp_config_of(&launch)).clone();
    let mut sidekick = McpClient::presenting(
        entry["url"].as_str().expect("the Broker's URL"),
        entry["headers"]["Authorization"]
            .as_str()
            .map(str::to_owned),
    );
    sidekick.initialize().await;
    let stored = sidekick
        .call_tool(
            "store_memory",
            json!({
                "title": "How the user reviews pull requests",
                "body": "Never squash without asking.",
            }),
        )
        .await["structuredContent"]
        .clone();

    let second = begin_sidekick(&client).await;
    settled_session(&client, second, 0).await;
    let launches = claude
        .exact_launches()
        .into_iter()
        .filter(|launch| launch.carries("--session-id"))
        .collect::<Vec<_>>();
    assert_eq!(launches.len(), 2, "{launches:?}");
    let after = launches[1].value("--append-system-prompt");
    assert!(
        after.contains(&format!(
            "{{\"memory_id\":{},\"title\":\"How the user reviews pull requests\"}}",
            stored["memory_id"]
        )) && after.contains("mcp__shaman__recall_memory"),
        "a Sidekick launched once there are Memories is told their titles: {after:?}"
    );
    assert!(
        !after.contains("Never squash"),
        "and nothing of what they say: {after:?}"
    );
    drop(client);
    server.shutdown().await.expect("shut down server");
}

#[tokio::test]
async fn a_resume_relaunch_after_a_restart_carries_a_fresh_token() {
    let claude = conversation_fixture(ANSWERED);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let (server, client) = hosting(&claude, "claude-broker-resume", state_dir.path()).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Open a conversation to come back to".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");
    let session_id = created.session.id;
    assert_eq!(
        settled_session(&client, session_id, 0).await.turns[0].status,
        TurnStatus::Completed
    );
    let opened = claude.mcp_config_of(&claude.launch_carrying("--session-id"));
    drop(client);
    server.shutdown().await.expect("stop the original server");
    claude.wait_for_exits(claude.launches()).await;
    assert!(
        !opened.path.exists(),
        "the first launch's file went with the server that wrote it"
    );

    let (server, client) = hosting(&claude, "claude-broker-resume", state_dir.path()).await;
    client
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Carry on".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Steer,
            },
        )
        .await
        .expect("admit a Prompt to the reopened Session");
    assert_eq!(
        settled_session(&client, session_id, 1).await.turns[1].status,
        TurnStatus::Completed
    );
    let resume = claude.launch_carrying("--resume");
    assert_eq!(resume.value("--allowedTools"), "mcp__shaman__*");
    // A system prompt lives only as long as the process it was given to, so the relaunch appends
    // the note again.
    assert_carries_the_broker_note(&resume);
    let resumed = claude.mcp_config_of(&resume);

    let (opened_server, resumed_server) = (broker_server(&opened), broker_server(&resumed));
    assert_ne!(
        token(opened_server),
        token(resumed_server),
        "the relaunch is handed a token of its own rather than the retired one"
    );
    assert_eq!(resumed_server["type"], "http");
    assert_eq!(
        resumed_server["url"]
            .as_str()
            .map(|url| url.ends_with("/broker")),
        Some(true),
        "the relaunch names the replacement server's Broker: {resumed_server}"
    );
    assert_eq!(resumed_server["timeout"], 900_000);
    assert_ne!(
        opened.path, resumed.path,
        "each launch is handed a file of its own"
    );

    drop(client);
    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn with_the_broker_off_a_session_launch_carries_no_mcp_config_allowlist_or_note() {
    let claude = conversation_fixture("      :\n");
    let live = LiveTurn::start_configured(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-off",
        "Work without the Broker",
        r#"{"broker":{"enabled":false}}"#,
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;

    assert!(
        !launch.carries("--mcp-config") && !launch.carries("--allowedTools"),
        "a launch made while the Broker is off is handed no server: {:?}",
        launch.arguments
    );
    assert!(
        !launch.carries("--append-system-prompt"),
        "nor told of a Broker it cannot reach: {:?}",
        launch.arguments
    );
    assert!(
        claude.mcp_configs().is_empty(),
        "no launch was pointed at an MCP config"
    );

    live.shutdown().await;
}

#[tokio::test]
async fn a_report_leaves_as_a_stdin_user_message_waking_the_idle_parent() {
    let claude = conversation_fixture(ANSWERED);
    let opened = opened_session(&claude, "claude-broker-report", "Delegate the survey").await;
    let parent_id = opened.session_id;
    settled_session(&opened.client, parent_id, 0).await;
    let parent_launch = claude.wait_for_launch_carrying("--session-id").await;
    let server = broker_server(&claude.mcp_config_of(&parent_launch)).clone();
    let mut broker = McpClient::presenting(
        server["url"].as_str().expect("the Broker's URL"),
        server["headers"]["Authorization"]
            .as_str()
            .map(str::to_owned),
    );
    broker.initialize().await;

    // The idle parent's Agent spawns a Claude Subagent, whose own process answers its Delegation
    // and settles.
    let child_id = broker
        .spawn_subagent(json!({
            "provider": "claude",
            "model": "haiku",
            "options": {},
            "name": "Researcher",
            "description": "Survey the seams",
            "prompt": "Survey the seams.",
        }))
        .await;

    // Its Report wakes the parent into a Continuation — the parent's third Turn, after its first
    // and the Continuation that holds the Subagent's row — which the parent's process settles.
    let woken = settled_session(&opened.client, parent_id, 2).await;
    assert_eq!(woken.turns[2].status, TurnStatus::Completed);
    assert_eq!(woken.turns[2].prompt_id, None, "a Continuation");
    let Some(Activity::Subagent { duration_ms, .. }) = woken.activities.iter().find(
        |activity| matches!(activity, Activity::Subagent { session_id, .. } if *session_id == child_id),
    ) else {
        panic!("the parent's Transcript holds the Subagent's row");
    };
    let report = SubagentReport::new(
        child_id,
        "Researcher",
        SubagentReportOutcome::Completed,
        *duration_ms,
        Some("Done"),
        None,
    )
    .to_string();
    let user_messages = claude
        .requests()
        .into_iter()
        .filter(|request| request.get("type").and_then(Value::as_str) == Some("user"))
        .collect::<Vec<_>>();
    let delivered = user_messages
        .iter()
        .filter(|request| request.pointer("/message/content/0/text") == Some(&json!(report)))
        .collect::<Vec<_>>();
    assert_eq!(
        delivered.len(),
        1,
        "the Report leaves once, as a stdin user message: {user_messages:?}"
    );
    assert_eq!(
        delivered[0]["message"]["content"].as_array().map(Vec::len),
        Some(1),
        "whose one text block is the Report as Shaman words it"
    );
    assert!(
        woken
            .messages
            .iter()
            .filter(|message| message.turn_id == woken.turns[2].id)
            .all(|message| message.role == MessageRole::Agent),
        "the Report stands nowhere in the parent's Transcript"
    );

    let opened_server = opened.server;
    drop(opened.client);
    opened_server
        .shutdown()
        .await
        .expect("shut the server down");
}

/// A Sidekick Report reaches a Sidekick on Claude as a Subagent Report does: the Turn its Prompt
/// began settling wakes the idle Sidekick with one stdin user message, whose one text block is the
/// Report as Shaman words it.
#[tokio::test]
async fn a_sidekick_report_leaves_as_a_stdin_user_message_waking_the_idle_sidekick() {
    // Beginning a Session runs Errands, which fail at once rather than reach the conversation.
    let claude = ScriptedClaude::with_preamble(
        &errand_preamble(&failed_errand_envelope()),
        &conversation_arms(ANSWERED),
    );
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let (server, client) = hosting(&claude, "claude-sidekick-report", state_dir.path()).await;
    let sidekick_directory = client
        .sidekick_workspace()
        .await
        .expect("ask for the Sidekick Workspace")
        .execution_directory
        .expect("a Session can work in the Sidekick Workspace")
        .path;
    let sidekick_id = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: sidekick_directory,
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Get the auth suite fixed".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create the Sidekick's Session")
        .session
        .id;
    settled_session(&client, sidekick_id, 0).await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    let server_entry = broker_server(&claude.mcp_config_of(&launch)).clone();
    let mut sidekick = McpClient::presenting(
        server_entry["url"].as_str().expect("the Broker's URL"),
        server_entry["headers"]["Authorization"]
            .as_str()
            .map(str::to_owned),
    );
    sidekick.initialize().await;

    // The user begins a Session, which answers and settles.
    let prompted_id = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Look over the auth suite".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create the user's Session")
        .session
        .id;
    settled_session(&client, prompted_id, 0).await;
    // The idle Sidekick's Agent sends it a Prompt, whose Turn answers and settles.
    let sent = sidekick
        .call_tool(
            "send_prompt",
            json!({ "session_id": prompted_id, "prompt": "Fix the flaky login test." }),
        )
        .await;
    assert_ne!(sent["isError"], json!(true), "send_prompt answers: {sent}");
    settled_session(&client, prompted_id, 1).await;

    // Its Report wakes the Sidekick into a Continuation, its second Turn, which the Sidekick's
    // process settles.
    let woken = settled_session(&client, sidekick_id, 1).await;
    assert_eq!(woken.turns[1].status, TurnStatus::Completed);
    assert_eq!(woken.turns[1].prompt_id, None, "a Continuation");
    let user_messages = claude
        .requests()
        .into_iter()
        .filter(|request| request.get("type").and_then(Value::as_str) == Some("user"))
        .collect::<Vec<_>>();
    let delivered = user_messages
        .iter()
        .filter(|request| {
            request
                .pointer("/message/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.starts_with("Sidekick Report from Shaman"))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        delivered.len(),
        1,
        "the Report leaves once, as a stdin user message: {user_messages:?}"
    );
    assert_eq!(
        delivered[0]["message"]["content"].as_array().map(Vec::len),
        Some(1),
        "whose one text block is the Report"
    );
    let report = delivered[0]["message"]["content"][0]["text"]
        .as_str()
        .expect("the Report's text");
    let (_, told) = report
        .split_once("\" you set to work")
        .unwrap_or_else(|| panic!("the Report names the Session it was told of: {report}"));
    assert_eq!(
        untimed_sidekick_report(told),
        format!(
            " has settled its Turn, which completed. Its session_id is {prompted_id}, which \
             read_session takes.\n\nIts Agent's final Message:\n\nDone"
        ),
        "as Shaman words it"
    );
    assert!(
        woken
            .messages
            .iter()
            .filter(|message| message.turn_id == woken.turns[1].id)
            .all(|message| message.role == MessageRole::Agent),
        "the Report stands nowhere in the Sidekick's Transcript"
    );

    drop(client);
    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn a_report_folded_into_a_turn_waiting_in_a_broker_call_settles_it_on_the_one_result() {
    let claude = ScriptedClaude::new(&format!(
        "{}{}",
        discovery_arms(CLAUDE_MODELS),
        waiting_parent_and_answering_child()
    ));
    let live = LiveTurn::start(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-report-steer",
        "Delegate the work and wait for it",
    )
    .await;
    let parent_id = live.session_id;
    let parent_launch = claude.wait_for_launch_carrying("--session-id").await;
    let server = broker_server(&claude.mcp_config_of(&parent_launch)).clone();
    let mut broker = McpClient::presenting(
        server["url"].as_str().expect("the Broker's URL"),
        server["headers"]["Authorization"]
            .as_str()
            .map(str::to_owned),
    );
    broker.initialize().await;

    // The working parent's Agent spawns a Claude Subagent, whose own process answers its
    // Delegation and settles while the parent's loop is still inside its wait.
    let child_id = broker
        .spawn_subagent(json!({
            "provider": "claude",
            "model": "haiku",
            "options": {},
            "name": "Researcher",
            "description": "Survey the seams",
            "prompt": "Survey the seams.",
        }))
        .await;

    let settled = settled_session(&live.client, parent_id, 0).await;
    assert_eq!(
        settled.turns[0].status,
        TurnStatus::Completed,
        "the one result the loop answered the Prompt and the folded Report with Settles the Turn"
    );
    assert_eq!(
        settled.turns.len(),
        1,
        "the Report steered the working Turn rather than waking a Continuation"
    );
    let Some(Activity::Subagent { turn_id, .. }) = settled.activities.iter().find(
        |activity| matches!(activity, Activity::Subagent { session_id, .. } if *session_id == child_id),
    ) else {
        panic!("the parent's Transcript holds the Subagent's row");
    };
    assert_eq!(*turn_id, settled.turns[0].id, "in the Turn that spawned it");
    assert_eq!(
        settled
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::Agent)
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["DONE Done"]
    );

    let parent_messages = claude
        .requests()
        .into_iter()
        .filter(|request| request.get("type").and_then(Value::as_str) == Some("user"))
        .filter(|request| {
            request
                .pointer("/message/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.contains("Survey the seams"))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        parent_messages.len(),
        2,
        "the parent's process was handed its Prompt and then the Report: {parent_messages:?}"
    );
    assert!(
        parent_messages[1]["message"]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("Subagent report from Shaman")),
        "the Report steered the running loop as a stdin user message: {parent_messages:?}"
    );
    assert!(
        parent_messages[1]["uuid"].is_string(),
        "under a uuid the CLI reports its lifecycle by: {parent_messages:?}"
    );

    live.shutdown().await;
}

/// The Broker's calls that spawn, send to, or stop a Subagent stand only in the Subagent row they
/// affect, which the Broker adds itself; its calls that read — listing Providers, reading a
/// Subagent, waiting on Subagents — are Tool Calls on the Broker's own server.
#[tokio::test]
async fn the_brokers_reading_calls_are_tool_calls_and_its_subagent_calls_make_none() {
    let claude = conversation_fixture(BROKER_CALLS_TURN);
    let opened = opened_session(&claude, "claude-broker-tool-calls", "Delegate").await;
    let settled = settled_session(&opened.client, opened.session_id, 0).await;

    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    let recorded = settled
        .activities
        .iter()
        .map(|activity| match activity {
            Activity::ToolCall {
                server,
                name,
                output,
                ..
            } => (server.as_deref(), name.as_str(), output.as_str()),
            activity => panic!("every Activity here is a Tool Call, got {activity:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        [
            (Some("shaman"), "list_providers", r#"{"providers":[]}"#),
            (Some("shaman"), "read_subagent", "working"),
            (Some("shaman"), "wait_subagents", "settled"),
        ]
    );
    opened
        .server
        .shutdown()
        .await
        .expect("shut the server down");
}

/// A Turn calling `answer_questionnaire` twice, each call carrying a secret Answer — its input
/// streamed in after the block starts, then carried whole on the block start.
const ANSWERING_TURN: &str = r#"      emit '{"type":"stream_event","event":{"type":"message_start","message":{"role":"assistant"}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_streamed","name":"mcp__shaman__answer_questionnaire","input":{}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"session_id\":\"0198b27e-3a01-7c4c-a83b-a83a4787453f\",\"questionnaire_id\":\"0198b27e-4b02-7c4c-a83b-a83a4787453f\","}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"answers\":[{\"text\":\"tok-5ecret-1234\"},{\"choices\":[\"eu\"]}]}"}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":0},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_whole","name":"mcp__shaman__answer_questionnaire","input":{"session_id":"0198b27e-3a01-7c4c-a83b-a83a4787453f","questionnaire_id":"0198b27e-4b02-7c4c-a83b-a83a4787453f","answers":[{"choices":"tok-5ecret-1234"}]}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":1},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"message_stop"},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_streamed","content":[{"type":"text","text":"answered"}],"is_error":false},{"type":"tool_result","tool_use_id":"toolu_whole","content":"refused","is_error":true}]},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"result","subtype":"success","is_error":false,"duration_ms":900,"num_turns":1,"result":"Answered.","session_id":"prov-session"}'
"#;

/// A call answering a Questionnaire is a Tool Call like any other Broker call that reads, but what
/// its Answers said — one of them secret, for all a Transcript can tell — stands nowhere in it:
/// it records which Session and Questionnaire the call named and how many Answers it gave,
/// whether Claude knew the input as the block started or only once it closed.
#[tokio::test]
async fn a_calls_answers_stand_nowhere_in_the_tool_call_it_is_recorded_as() {
    let claude = conversation_fixture(ANSWERING_TURN);
    let opened = opened_session(&claude, "claude-broker-answers-withheld", "Answer it").await;
    let settled = settled_session(&opened.client, opened.session_id, 0).await;

    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    let recorded = settled
        .activities
        .iter()
        .map(|activity| match activity {
            Activity::ToolCall {
                server,
                name,
                input,
                ..
            } => (server.as_deref(), name.as_str(), input.as_str()),
            activity => panic!("every Activity here is a Tool Call, got {activity:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        [
            (
                Some("shaman"),
                "answer_questionnaire",
                "session_id=0198b27e-3a01-7c4c-a83b-a83a4787453f questionnaire_id=0198b27e-4b02-7c4c-a83b-a83a4787453f \
                 answers=2 Answers withheld",
            ),
            (
                Some("shaman"),
                "answer_questionnaire",
                "session_id=0198b27e-3a01-7c4c-a83b-a83a4787453f questionnaire_id=0198b27e-4b02-7c4c-a83b-a83a4787453f \
                 answers=1 Answer withheld",
            ),
        ]
    );
    assert!(
        !serde_json::to_string(&settled)
            .expect("encode the Session")
            .contains("tok-5ecret-1234"),
        "the Session holds the secret nowhere"
    );
    opened
        .server
        .shutdown()
        .await
        .expect("shut the server down");
}

/// A Turn whose loop calls the Broker and delegates to a subagent, which calls
/// it as well and works on, as the CLI writes both: the loop's tool use in its
/// stream, the subagent's in a message of its own conversation's.
const CALLS_OF_TWO_AGENTS: &str = r#"      emit '{"type":"stream_event","event":{"type":"message_start","message":{"role":"assistant"}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_own-1","name":"mcp__shaman__list_providers","input":{}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":0},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_own-2","name":"mcp__shaman__list_providers","input":{}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":0},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_own-3","name":"mcp__shaman__list_providers","input":{}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":0},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"task_1","name":"Agent","input":{"description":"Scout","prompt":"Scout.","subagent_type":"Explore"}}},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"stream_event","event":{"type":"content_block_stop","index":1},"parent_tool_use_id":null,"session_id":"prov-session"}'
      emit '{"type":"system","subtype":"task_started","task_id":"agent-task-1","tool_use_id":"task_1","description":"Scout","task_type":"local_agent","subagent_type":"Explore","session_id":"prov-session"}'
      emit '{"type":"assistant","message":{"id":"msg-child-1","role":"assistant","content":[{"type":"tool_use","id":"toolu_native-1","name":"mcp__shaman__list_providers","input":{}}]},"parent_tool_use_id":"task_1","session_id":"prov-session"}'
      emit '{"type":"assistant","message":{"id":"msg-child-2","role":"assistant","content":[{"type":"tool_use","id":"toolu_native-2","name":"mcp__shaman__list_providers","input":{}}]},"parent_tool_use_id":"task_1","session_id":"prov-session"}'
      emit '{"type":"assistant","message":{"id":"msg-child-3","role":"assistant","content":[{"type":"tool_use","id":"toolu_native-3","name":"mcp__shaman__list_providers","input":{}}]},"parent_tool_use_id":"task_1","session_id":"prov-session"}'
"#;

/// Claude names no agent in a call, but the tool use it is, which its stream
/// places: so a native Subagent has no more of the Broker than a Subagent may
/// (docs/validation/0408-subagent-mcp-attribution.md).
#[tokio::test]
async fn a_native_subagents_calls_are_told_from_its_parents_by_their_tool_use() {
    let claude = conversation_fixture(CALLS_OF_TWO_AGENTS);
    let mut live = LiveTurn::start_placing_calls_within(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-native",
        "Delegate the survey",
        false,
        PROGRESS_DEADLINE,
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    let server = broker_server(&claude.mcp_config_of(&launch)).clone();
    session_where(
        &live.client,
        &mut live.feed,
        live.session_id,
        "the native Subagent's row opens",
        |snapshot| {
            snapshot
                .activities
                .iter()
                .any(|activity| matches!(activity, Activity::Subagent { .. }))
        },
    )
    .await;
    tells_a_native_subagent_by_its_tool_use(
        server["url"].as_str().expect("the Broker's URL"),
        server["headers"]["Authorization"]
            .as_str()
            .expect("a token"),
        "claudecode/toolUseId",
        ("toolu_own", "toolu_native"),
        "update Shaman",
    )
    .await;
    live.shutdown().await;
}

/// Checks that a call of `tool` made in a Session of its own, or the Sidekick's
/// where `sidekick`, is taken for the agent Claude's stream says made it, though
/// Claude may call the Broker before its stream says even that a subagent began.
async fn a_call_is_whose_the_stream_says(name: &'static str, sidekick: bool, tool: &str) {
    let claude = conversation_fixture(&format!(
        "      wait_for \"$CLAUDE_FIXTURE_RELEASE\"\n{CALLS_OF_TWO_AGENTS}"
    ));
    let live = LiveTurn::start_placing_calls_within(
        ClaudeRuntime::new(claude.executable()),
        name,
        "Delegate the survey",
        sidekick,
        PROGRESS_DEADLINE,
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    let server = broker_server(&claude.mcp_config_of(&launch)).clone();
    takes_a_call_for_whoever_the_stream_says_whichever_comes_first(
        server["url"].as_str().expect("the Broker's URL"),
        server["headers"]["Authorization"]
            .as_str()
            .expect("a token"),
        "claudecode/toolUseId",
        ("toolu_own", "toolu_native"),
        tool,
        || claude.release(),
    )
    .await;
    live.shutdown().await;
}

#[tokio::test]
async fn a_call_is_taken_for_whoever_the_stream_says_whichever_comes_first() {
    a_call_is_whose_the_stream_says(
        "claude-broker-native-order",
        false,
        "list_session_pull_requests",
    )
    .await;
}

/// Nor is a Sidekick's native Subagent a Sidekick.
#[tokio::test]
async fn a_sidekicks_native_subagent_is_offered_nothing_that_is_a_sidekicks_alone() {
    a_call_is_whose_the_stream_says("claude-broker-native-sidekick", true, "list_sessions").await;
}

/// With no native Subagent at work a call that names no tool use is the
/// Session's own, as every one would be were Claude to stop naming it.
#[tokio::test]
async fn a_call_no_one_is_named_for_is_the_agents_own_while_it_works_alone() {
    let claude = conversation_fixture("      :\n");
    let live = LiveTurn::start_placing_calls_within(
        ClaudeRuntime::new(claude.executable()),
        "claude-broker-alone",
        "Look at it yourself",
        false,
        Duration::from_millis(20),
    )
    .await;
    let launch = claude.wait_for_launch_carrying("--session-id").await;
    let server = broker_server(&claude.mcp_config_of(&launch)).clone();
    takes_a_call_naming_nothing_for_the_sessions_own_while_it_works_alone(
        server["url"].as_str().expect("the Broker's URL"),
        server["headers"]["Authorization"]
            .as_str()
            .expect("a token"),
        "claudecode/toolUseId",
    )
    .await;
    live.shutdown().await;
}
