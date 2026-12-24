//! The Broker as an ACP Provider is handed it, end to end through a running Server, over scripted
//! ACP Providers run as real subprocesses that call the Broker as a Provider does: over HTTP where
//! they advertise it and through Shaman's `__broker-stdio` where they do not; how a call of
//! a Broker Tool is allowed, recorded and withheld; what a Sidekick and an ordinary Agent are told,
//! as a conversation begins and as it is carried into a fresh process; and how a brokered Subagent
//! on a Provider that takes no steer is sent more work and reports.

use serde_json::{Value, json};
use tokio::time::{Duration, timeout};

use super::{
    fake_provider::{Fake, Rule, SPAWNED, Script, broker_stdio_invocation},
    server_tests::{DEADLINE, Home, PROVIDER, Running, pending},
    tests::{end_turn, message_chunk, update},
};
use crate::protocol::{
    Activity, AgentSelection, ApprovalPosture, CreateSessionRequest, Decision, ExecutionDirectory,
    InitialPrompt, PromptId, ProviderId, SessionId,
};

/// The Broker's MCP `initialize`, as a Provider sends it.
fn initialize(id: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "fake", "version": "0.0.0" }
        }
    })
}

/// A call of the Broker Tool `tool` with `arguments`, carrying `meta` where it has any.
fn call(id: &str, tool: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
}

fn spawn_child(id: &str, task: &str) -> Value {
    call(
        id,
        "spawn_subagent",
        json!({
            "provider": PROVIDER, "model": "default", "name": "child",
            "description": "does the child's work", "prompt": task
        }),
    )
}

fn default_selection() -> AgentSelection {
    super::default_selection(&ProviderId::new(PROVIDER))
}

/// Begins a Session on the fake in `directory` with `text` as its first Prompt.
async fn begin_in(
    running: &Running,
    directory: &std::path::Path,
    text: &str,
    posture: Option<ApprovalPosture>,
) -> SessionId {
    running
        .client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(default_selection()),
            execution_directory: ExecutionDirectory {
                path: directory.to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: text.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: posture,
        })
        .await
        .expect("create a Session")
        .session
        .id
}

/// Every session setup the fake was handed the Broker in, in the order they came.
fn setups_handed_the_broker(fake: &Fake) -> Vec<Value> {
    fake.logged()
        .into_iter()
        .filter(|line| {
            matches!(
                line["method"].as_str(),
                Some("session/new" | "session/resume" | "session/load")
            ) && line["params"]["mcpServers"]
                .as_array()
                .is_some_and(|servers| !servers.is_empty())
        })
        .collect()
}

/// The text blocks of every Prompt the fake was sent, each Prompt's in order.
fn prompts(fake: &Fake) -> Vec<Vec<String>> {
    fake.received("session/prompt")
        .into_iter()
        .map(|line| {
            line["params"]["prompt"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block["text"].as_str().map(str::to_owned))
                .collect()
        })
        .collect()
}

/// The Prompt whose last block holds `text`.
fn prompt_with(fake: &Fake, text: &str) -> Option<Vec<String>> {
    prompts(fake)
        .into_iter()
        .find(|blocks| blocks.last().is_some_and(|last| last.contains(text)))
}

/// The structured answer a Broker call was given, or what it was refused with.
fn answered(answer: &Value) -> &Value {
    assert!(
        answer["error"].is_null(),
        "the Broker answered the call: {answer}"
    );
    &answer["result"]
}

#[tokio::test]
async fn a_provider_reaching_http_is_handed_the_broker_and_told_of_it_in_its_first_turn_alone() {
    let home = Home::new("acp-broker-http");
    let fake = Fake::new();
    let script = Script::acp(json!({ "mcpCapabilities": { "http": true } }))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(
            Rule::on("session/prompt")
                .matching("FIRST-TASK")
                .broker(initialize("init"))
                .broker(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .broker(json!({ "jsonrpc": "2.0", "id": "tools", "method": "tools/list" }))
                .result(end_turn()),
        );
    home.define(&fake, &script, json!({}));
    let running = home.run().await;
    let session = begin_in(&running, home.workspace(), "FIRST-TASK", None).await;
    let snapshot = running.settled_turns(session, 1).await;

    let setups = setups_handed_the_broker(&fake);
    let server = &setups[0]["params"]["mcpServers"][0];
    assert_eq!(server["type"], "http");
    assert_eq!(server["name"], "shaman");
    assert!(
        server["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("/broker")),
        "{server}"
    );
    assert_eq!(server["headers"][0]["name"], "Authorization");
    assert!(
        server["headers"][0]["value"]
            .as_str()
            .is_some_and(|value| value.starts_with("Bearer ")),
        "{server}"
    );

    // The Broker answers the Agent as what it is, naming its Tools bare.
    let init = fake.broker_answer("init").await;
    let instructions = answered(&init)["instructions"]
        .as_str()
        .expect("the Broker's instructions");
    assert!(instructions.contains(" spawn_subagent, "), "{instructions}");
    assert!(
        instructions.contains("read_visual_guide")
            && instructions.contains("Prefer clear prose or tables for simple answers"),
        "ACP broker instructions carry concise visual guidance: {instructions}"
    );
    // An ACP Provider cannot Move its own Session, so its Agent is told what move_session still
    // reaches.
    assert!(
        instructions.contains(
            "Call move_session to Move a Subagent you spawned through Shaman on a Provider that \
             can Move"
        ),
        "{instructions}"
    );
    assert!(
        instructions.contains("your own Provider cannot Move your Session"),
        "{instructions}"
    );
    // ACP v1 reports no native Subagents of its own, so its Agent is steered toward the Broker's
    // `spawn_subagent`.
    assert!(
        instructions.contains(
            "Shaman cannot track Subagents from your own tools, so prefer spawn_subagent for \
             Subagents"
        ),
        "{instructions}"
    );
    assert!(
        !instructions.contains("Your own tools for spawning Subagents remain available"),
        "{instructions}"
    );
    assert!(
        !instructions.contains("You are a Sidekick"),
        "{instructions}"
    );
    let tools = fake.broker_answer("tools").await;
    let names: Vec<&str> = answered(&tools)["tools"]
        .as_array()
        .expect("the Broker's Tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"spawn_subagent"), "{names:?}");
    assert!(
        !names.contains(&"store_memory"),
        "a Sidekick's Tool is not offered: {names:?}"
    );

    // The Provider takes no systemPrompt, so the note heads the first Turn's input, which the
    // Transcript never shows.
    let first = prompt_with(&fake, "FIRST-TASK").expect("the first Prompt");
    assert_eq!(first.len(), 2, "{first:?}");
    assert!(
        first[0].starts_with("Shaman, the app hosting this session"),
        "{first:?}"
    );
    assert!(
        !serde_json::to_string(&snapshot)
            .expect("the snapshot serializes")
            .contains("the app hosting this session"),
        "the note stands nowhere in the Transcript"
    );
    running.admit(session).await;
    running.settled_turns(session, 2).await;
    let again = prompts(&fake).pop().expect("the second Prompt");
    assert_eq!(
        again.len(),
        1,
        "a second Turn is told nothing again: {again:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_session_taking_a_system_prompt_is_told_the_note_as_each_session_opens() {
    let home = Home::new("acp-broker-system-prompt");
    let fake = Fake::new();
    let script = Script::acp(json!({
        "mcpCapabilities": { "http": true },
        "sessionCapabilities": { "systemPrompt": {} }
    }))
    .rule(Rule::on("session/prompt").result(end_turn()));
    home.define(&fake, &script, json!({}));
    let running = home.run().await;
    let session = begin_in(&running, home.workspace(), "FIRST-TASK", None).await;
    running.settled_turns(session, 1).await;

    let setups = setups_handed_the_broker(&fake);
    let prompt = &setups[0]["params"]["systemPrompt"];
    assert_eq!(prompt["mode"], "append");
    let note = prompt["content"][0]["text"].as_str().expect("the note");
    assert!(note.contains(" spawn_subagent, "), "{note}");
    assert!(
        note.contains("prefer spawn_subagent for Subagents"),
        "{note}"
    );
    assert_eq!(
        prompt_with(&fake, "FIRST-TASK")
            .expect("the first Prompt")
            .len(),
        1,
        "nothing heads the first Turn of a session told the note as it opened"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_stdio_only_provider_reaches_the_broker_through_broker_stdio_progress_and_reports_alike()
{
    let home = Home::new("acp-broker-stdio");
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(
            Rule::on("session/prompt")
                .matching("CHILD-TASK")
                .send(message_chunk("CHILD-DONE"))
                .delay(Duration::from_millis(600))
                .result(end_turn()),
        )
        .rule(
            Rule::on("session/prompt")
                .matching("PARENT-TASK")
                .broker(initialize("init"))
                .broker(spawn_child("spawn", "CHILD-TASK"))
                .broker(json!({
                    "jsonrpc": "2.0", "id": "wait", "method": "tools/call",
                    "params": {
                        "name": "wait_subagents",
                        "arguments": { "ids": [SPAWNED] },
                        "_meta": { "progressToken": "waiting" }
                    }
                }))
                .result(end_turn()),
        );
    home.define(&fake, &script, json!({}));
    let running = home
        .run_with(
            crate::server::ServerTimings::default()
                .with_broker_wait_progress_interval(Duration::from_millis(50)),
        )
        .await;
    let parent = begin_in(&running, home.workspace(), "PARENT-TASK", None).await;
    let wait = fake.broker_answer("wait").await;

    // The Provider launches `__broker-stdio` with the endpoint and token in its environment alone.
    let setups = setups_handed_the_broker(&fake);
    let server = &setups[0]["params"]["mcpServers"][0];
    let (program, args) = broker_stdio_invocation();
    assert!(server.get("type").is_none(), "{server}");
    assert_eq!(server["name"], "shaman");
    assert_eq!(server["command"], json!(program.to_string_lossy()));
    let args: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(server["args"], json!(args));
    let env: Vec<&str> = server["env"]
        .as_array()
        .expect("the stdio server's environment")
        .iter()
        .filter_map(|variable| variable["name"].as_str())
        .collect();
    assert_eq!(env, ["SHAMAN_BROKER_URL", "SHAMAN_BROKER_TOKEN"]);
    let token = server["env"][1]["value"].as_str().expect("the token");
    assert!(!server["args"].to_string().contains(token));

    // The wait streams progress through `__broker-stdio` before it answers.
    answered(&wait);
    let said = fake.broker_said();
    let waited = said
        .iter()
        .position(|message| message["id"] == "wait")
        .expect("the wait's answer");
    assert!(
        said[..waited].iter().any(|message| {
            message["method"] == "notifications/progress"
                && message["params"]["progressToken"] == "waiting"
        }),
        "progress reaches the Provider ahead of the wait's answer: {said:#?}"
    );
    let spawned = fake.broker_answer("spawn").await;
    assert!(answered(&spawned)["structuredContent"]["session_id"].is_string());

    // The child settled while the parent's Turn worked, which takes no steer: its Report waited
    // for that Turn to settle, then woke the parent into a Continuation.
    let snapshot = running
        .read_until(parent, |snapshot| {
            snapshot.turns.len() == 2 && snapshot.turns.iter().all(|turn| turn.status.is_terminal())
        })
        .await;
    assert_eq!(snapshot.turns.len(), 2);
    let woken = prompts(&fake)
        .into_iter()
        .find(|blocks| {
            blocks
                .iter()
                .any(|block| block.contains("Subagent report from Shaman"))
        })
        .expect("the parent is woken with the Report");
    assert!(
        woken.iter().any(|block| block.contains("CHILD-DONE")),
        "{woken:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_working_subagent_on_a_provider_taking_no_steer_refuses_more_work_until_it_settles() {
    let home = Home::new("acp-broker-non-steering");
    let fake = Fake::new();
    let script = Script::acp(json!({ "mcpCapabilities": { "http": true } }))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(
            Rule::on("session/prompt")
                .matching("CHILD-TASK")
                .delay(Duration::from_millis(1500))
                .result(end_turn()),
        )
        .rule(
            Rule::on("session/prompt")
                .matching("PARENT-TASK")
                .broker(spawn_child("spawn", "CHILD-TASK"))
                .broker(call(
                    "early",
                    "send_to_subagent",
                    json!({ "id": SPAWNED, "message": "MORE-WORK early" }),
                ))
                .broker(call("reading", "read_subagent", json!({ "id": SPAWNED })))
                .broker(call("wait", "wait_subagents", json!({ "ids": [SPAWNED] })))
                .broker(call(
                    "late",
                    "send_to_subagent",
                    json!({ "id": SPAWNED, "message": "MORE-WORK late" }),
                ))
                .result(end_turn()),
        );
    home.define(&fake, &script, json!({}));
    let running = home.run().await;
    begin_in(&running, home.workspace(), "PARENT-TASK", None).await;

    let early = fake.broker_answer("early").await;
    let early = answered(&early);
    assert_eq!(early["isError"], true, "{early}");
    let refusal = early["content"][0]["text"].as_str().expect("a refusal");
    assert!(refusal.contains("still working"), "{refusal}");
    assert!(refusal.contains("send_to_subagent again"), "{refusal}");
    let reading = fake.broker_answer("reading").await;
    assert_eq!(
        answered(&reading)["structuredContent"]["status"],
        "working",
        "the refusal came at once, while the Subagent still worked"
    );

    let late = fake.broker_answer("late").await;
    assert_eq!(
        answered(&late)["structuredContent"]["delivered"],
        "resumed",
        "a settled Subagent is resumed"
    );
    timeout(DEADLINE, async {
        while prompt_with(&fake, "MORE-WORK late").is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the resume reaches the Subagent");
    assert!(
        prompt_with(&fake, "MORE-WORK early").is_none(),
        "a refused message reaches no one"
    );
    running.stop().await;
}

/// A tool call the fake reports, settled.
fn reported(id: &str, fields: Value) -> Value {
    let mut call = json!({
        "sessionUpdate": "tool_call", "toolCallId": id, "kind": "other", "status": "completed",
    });
    if let (Value::Object(call), Value::Object(fields)) = (&mut call, fields) {
        call.extend(fields);
    }
    update(call)
}

fn asking_permission(id: &str, tool_call: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
        "params": {
            "sessionId": "acp-session",
            "toolCall": tool_call,
            "options": [
                { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                { "optionId": "no", "name": "Reject", "kind": "reject_once" }
            ]
        }
    })
}

#[tokio::test]
async fn a_broker_call_is_allowed_recorded_by_its_own_row_and_kept_only_as_the_broker_allows() {
    let home = Home::new("acp-broker-recognizer");
    let fake = Fake::new();
    let secret = "the answer nobody keeps";
    let script = Script::acp(json!({ "mcpCapabilities": { "http": true } }))
        .rule(Rule::on_reply("bare").answer_held("session/prompt", end_turn()))
        .rule(
            Rule::on("session/prompt")
                .send(reported(
                    "spawning",
                    json!({ "name": "mcp__shaman__spawn_subagent", "title": "Spawn" }),
                ))
                .send(reported(
                    "answering",
                    json!({
                        "name": "shaman__answer_questionnaire",
                        "rawInput": { "answers": [{ "text": secret }] }
                    }),
                ))
                .send(reported("lookalike", json!({ "name": "spawn_subagent" })))
                .send(asking_permission(
                    "brokered",
                    json!({
                        "toolCallId": "listing", "title": "List",
                        "_meta": { "mcp": { "serverName": "shaman", "toolName": "list_providers" } }
                    }),
                ))
                .send(asking_permission(
                    "bare",
                    json!({ "toolCallId": "bare-call", "name": "list_providers", "title": "List" }),
                ))
                .hold(),
        );
    home.define(&fake, &script, json!({}));
    let running = home.run().await;
    let session = begin_in(&running, home.workspace(), "FIRST-TASK", None).await;

    // Asked under `ask`, the Broker's own call is allowed at once; a bare name's is the user's.
    let approval = running.pending_approval(session).await;
    let allowed = fake
        .wait_for("Shaman's answer to the Broker call's permission", |line| {
            line["id"] == "brokered" && line.get("result").is_some()
        })
        .await;
    assert_eq!(
        allowed["result"]["outcome"],
        json!({ "outcome": "selected", "optionId": "yes" })
    );
    running.decide(session, approval, Decision::Accept).await;
    let snapshot = running.settled_turns(session, 1).await;
    assert!(pending(&snapshot).is_none());
    let approvals = snapshot
        .activities
        .iter()
        .filter(|activity| matches!(activity, Activity::Approval { .. }))
        .count();
    assert_eq!(approvals, 1, "only the bare name's call asked the user");

    let rows: Vec<(&str, Option<&str>, &str)> = snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::ToolCall {
                name,
                server,
                input,
                ..
            } => Some((name.as_str(), server.as_deref(), input.as_str())),
            _ => None,
        })
        .collect();
    let names: Vec<(&str, Option<&str>)> = rows
        .iter()
        .map(|(name, server, _)| (*name, *server))
        .collect();
    assert!(
        !names.contains(&("spawn_subagent", Some("shaman"))),
        "a Broker call its own row records stands as no Tool Call: {rows:?}"
    );
    assert!(
        names.contains(&("spawn_subagent", None)),
        "a bare name is no Broker call: {rows:?}"
    );
    let answering = rows
        .iter()
        .find(|(name, _, _)| *name == "answer_questionnaire")
        .expect("the Broker call no row of its own records stands as the Broker's");
    assert_eq!(answering.1, Some("shaman"));
    assert!(!answering.2.contains(secret), "{answering:?}");
    running.stop().await;
}

/// A Provider whose sessions resume, which says nothing of a systemPrompt and answers every Turn.
fn resuming() -> Script {
    Script::acp(json!({
        "mcpCapabilities": { "http": true },
        "sessionCapabilities": { "resume": {} }
    }))
    .rule(Rule::on("session/prompt").result(end_turn()))
}

/// Runs a Server whose idle Sessions stop their Provider at once, so the next Turn relaunches it.
async fn run_relaunching(home: &Home) -> Running {
    home.run_with(
        crate::server::ServerTimings::default()
            .with_provider_idle_shutdown(Duration::from_millis(100)),
    )
    .await
}

/// Waits until `count` of the fake's Sessions' processes have closed their stdin. With no Title
/// derived, nothing else launches the fake but the catalog probe a Client's read asks for, which
/// is not counted.
async fn stopped(fake: &Fake, count: usize) {
    timeout(DEADLINE, async {
        while fake.stopped_outside_probes() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Provider's process stops once idle");
}

#[tokio::test]
async fn a_sidekick_on_an_acp_provider_is_told_what_it_is_and_afresh_what_changed_on_relaunch() {
    let home = Home::new("acp-broker-sidekick");
    let fake = Fake::new();
    home.define(&fake, &resuming(), json!({}));
    let running = run_relaunching(&home).await;
    let sidekick = running
        .client
        .sidekick_workspace()
        .await
        .expect("the Sidekick Workspace")
        .execution_directory
        .expect("a directory")
        .path;
    let session = begin_in(&running, &sidekick, "FIRST-TASK", None).await;
    running.settled_turns(session, 1).await;
    let first = prompt_with(&fake, "FIRST-TASK").expect("the first Prompt");
    assert!(first[0].contains("You are a Sidekick"), "{first:?}");
    assert!(
        first[0].contains(" store_memory, "),
        "named bare: {first:?}"
    );

    // The Session's process, stopped once idle.
    stopped(&fake, 1).await;
    running.admit(session).await;
    running.settled_turns(session, 2).await;
    let setups = setups_handed_the_broker(&fake);
    assert_eq!(setups[1]["method"], "session/resume");
    let token = |setup: &Value| setup["params"]["mcpServers"][0]["headers"][0]["value"].clone();
    assert_ne!(
        token(&setups[0]),
        token(&setups[1]),
        "every start of the Provider is handed a token of its own"
    );
    let retired = crate::runtime::loopback_http_client()
        .post(
            setups[0]["params"]["mcpServers"][0]["url"]
                .as_str()
                .expect("the Broker's URL"),
        )
        .header(
            "authorization",
            token(&setups[0]).as_str().expect("a header"),
        )
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(initialize("retired").to_string())
        .send()
        .await
        .expect("reach the Broker");
    assert_eq!(
        retired.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "the first start's token was retired with its process"
    );
    let again = prompts(&fake).pop().expect("the Prompt after the relaunch");
    assert_eq!(again.len(), 2, "{again:?}");
    assert!(
        again[0].starts_with("Shaman started your Provider afresh on this conversation"),
        "{again:?}"
    );
    assert!(
        !again[0].contains("You are a Sidekick"),
        "only what changed: {again:?}"
    );
    running.stop().await;
}

#[tokio::test]
async fn an_ordinary_agent_carried_into_a_fresh_process_is_told_nothing_again() {
    let home = Home::new("acp-broker-agent-relaunch");
    let fake = Fake::new();
    home.define(&fake, &resuming(), json!({}));
    let running = run_relaunching(&home).await;
    let session = begin_in(&running, home.workspace(), "FIRST-TASK", None).await;
    running.settled_turns(session, 1).await;
    stopped(&fake, 1).await;
    running.admit(session).await;
    running.settled_turns(session, 2).await;
    assert_eq!(
        setups_handed_the_broker(&fake)[1]["method"],
        "session/resume"
    );
    let again = prompts(&fake).pop().expect("the Prompt after the relaunch");
    assert_eq!(again.len(), 1, "{again:?}");
    running.stop().await;
}

/// The token a session setup handed `__broker-stdio` in its environment.
fn stdio_token(setup: &Value) -> Value {
    setup["params"]["mcpServers"][0]["env"]
        .as_array()
        .expect("the stdio server's environment")
        .iter()
        .find(|variable| variable["name"] == "SHAMAN_BROKER_TOKEN")
        .expect("the token")["value"]
        .clone()
}

#[tokio::test]
async fn a_session_loaded_into_a_fresh_process_hands_broker_stdio_a_token_of_its_own() {
    let home = Home::new("acp-broker-stdio-load");
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(
            Rule::on("session/prompt")
                .matching("Again.")
                .broker(initialize("again"))
                .result(end_turn()),
        );
    home.define(&fake, &script, json!({}));
    let running = run_relaunching(&home).await;
    let session = begin_in(&running, home.workspace(), "FIRST-TASK", None).await;
    running.settled_turns(session, 1).await;
    stopped(&fake, 1).await;
    running.admit(session).await;
    running.settled_turns(session, 2).await;

    let setups = setups_handed_the_broker(&fake);
    assert_eq!(setups[1]["method"], "session/load");
    let (first, second) = (stdio_token(&setups[0]), stdio_token(&setups[1]));
    assert_ne!(first, second, "the load is handed a token of its own");
    answered(&fake.broker_answer("again").await);
    let retired = crate::runtime::loopback_http_client()
        .post(
            setups[0]["params"]["mcpServers"][0]["env"][0]["value"]
                .as_str()
                .expect("the Broker's URL"),
        )
        .bearer_auth(first.as_str().expect("a token"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(initialize("retired").to_string())
        .send()
        .await
        .expect("reach the Broker");
    assert_eq!(
        retired.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "the first process's token was retired with it"
    );
    running.stop().await;
}
