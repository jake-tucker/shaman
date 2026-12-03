//! A Turn of an ACP Provider end to end, against a scripted ACP Provider run as a real
//! subprocess: what the Provider says of it projected onto the Transcript, how it settles, what
//! it is sent, how it is metered, and how a Compaction the Provider reports stands.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::{
    fake_provider::{Fake, Rule, Script},
    tests::{
        NAME, Opened, Workspace, end_turn, message_chunk, next_event, open, runtime, turn, update,
    },
};
use crate::{
    pricing::PricingSource,
    protocol::{
        ContextFill, Cost, CostBasis, CostCoverage, FileChange, FileRead, ModelId, ReadLayout,
        Usage,
    },
    provider::{
        ContextFillReport, MeteredCost, ProviderActivityId, ProviderAttachment,
        ProviderCommandStatus, ProviderEvent, ProviderFileChangeStatus, ProviderInterruption,
        ProviderResumeState, ProviderRuntime, ProviderToolCallStatus, ReportedDiffBody,
        ReportedFileDiff, ToolCallInput, ToolCallPictures,
    },
};

/// Every event up to and including the one that settles the Turn or Continuation running.
pub(super) async fn settled(opened: &mut Opened) -> Vec<ProviderEvent> {
    let mut events = Vec::new();
    loop {
        let event = next_event(&mut opened.events)
            .await
            .expect("the Turn settles before the stream ends")
            .expect("the Turn settles without losing the Session");
        let settles = matches!(
            event,
            ProviderEvent::TurnCompleted
                | ProviderEvent::TurnInterrupted
                | ProviderEvent::TurnFailed { .. }
        );
        events.push(event);
        if settles {
            return events;
        }
    }
}

/// Runs one Turn of `script`'s Provider, answering every event it brought.
async fn one_turn(script: Script) -> Vec<ProviderEvent> {
    let fake = Fake::new();
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    let events = settled(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
    events
}

fn prompt(rule: Rule) -> Script {
    Script::acp(json!({})).rule(rule)
}

fn chunk(message_id: &str, text: &str) -> Value {
    update(json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": message_id,
        "content": { "type": "text", "text": text }
    }))
}

fn thought(text: &str) -> Value {
    update(json!({
        "sessionUpdate": "agent_thought_chunk",
        "content": { "type": "text", "text": text }
    }))
}

fn tool_call(call: Value) -> Value {
    let mut call = call;
    call["sessionUpdate"] = json!("tool_call");
    update(call)
}

fn tool_call_update(call: Value) -> Value {
    let mut call = call;
    call["sessionUpdate"] = json!("tool_call_update");
    update(call)
}

fn usage_update(used: u64, size: u64, cost: Option<(f64, &str)>) -> Value {
    let mut usage = json!({ "sessionUpdate": "usage_update", "used": used, "size": size });
    if let Some((amount, currency)) = cost {
        usage["cost"] = json!({ "amount": amount, "currency": currency });
    }
    update(usage)
}

fn compaction(id: &str, status: &str) -> Value {
    update(json!({ "sessionUpdate": "compaction_update", "compactionId": id, "status": status }))
}

fn summary_chunk(id: &str, text: &str) -> Value {
    update(json!({
        "sessionUpdate": "compaction_summary_chunk",
        "compactionId": id,
        "content": { "type": "text", "text": text }
    }))
}

fn activity(id: &str) -> ProviderActivityId {
    ProviderActivityId::new(id)
}

fn delta(content: &str) -> ProviderEvent {
    ProviderEvent::AgentMessageDelta {
        content: content.to_owned(),
    }
}

/// A path rooted as the platform roots one.
fn rooted(path: &str) -> String {
    if cfg!(windows) {
        format!("C:/{path}")
    } else {
        format!("/{path}")
    }
}

// --- Messages and Reasoning ---------------------------------------------------------------------

#[tokio::test]
async fn message_chunks_stream_messages_opening_anew_on_another_message_id_or_after_an_activity() {
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(chunk("m1", "Hel"))
            .send(chunk("m1", "lo"))
            .send(update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "m1",
                "content": { "type": "image", "data": "AQID", "mimeType": "image/png" }
            })))
            .send(chunk("m2", "Second"))
            .send(tool_call(json!({
                "toolCallId": "think-1", "kind": "think", "title": "Thinking", "status": "completed"
            })))
            .send(chunk("m2", "After"))
            .send(message_chunk(" and on"))
            .result(end_turn()),
    ))
    .await;

    assert_eq!(
        events,
        vec![
            ProviderEvent::AgentMessageStarted,
            delta("Hel"),
            delta("lo"),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::AgentMessageStarted,
            delta("Second"),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::ToolCallStarted {
                activity_id: activity("think-1"),
                name: "Thinking".to_owned(),
                server: None,
                input: None,
                read: None,
            },
            ProviderEvent::ToolCallCompleted {
                activity_id: activity("think-1"),
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            },
            ProviderEvent::AgentMessageStarted,
            delta("After"),
            delta(" and on"),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
        "an image chunk opens nothing, and a chunk naming no message carries on the open one"
    );
}

#[tokio::test]
async fn thought_chunks_stream_reasoning_titled_by_its_bold_head_until_another_update_stands() {
    let reasoning = activity("acp-reasoning-1");
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(thought("**Planning the change**\n\nFirst "))
            .send(thought("I look."))
            .send(message_chunk("Done."))
            .send(thought("Then I check."))
            .result(end_turn()),
    ))
    .await;

    assert_eq!(
        events,
        vec![
            ProviderEvent::ReasoningStarted {
                activity_id: reasoning.clone(),
            },
            ProviderEvent::ReasoningTitleChanged {
                activity_id: reasoning.clone(),
                title: "Planning the change".to_owned(),
            },
            ProviderEvent::ReasoningDelta {
                activity_id: reasoning.clone(),
                content: "First ".to_owned(),
            },
            ProviderEvent::ReasoningDelta {
                activity_id: reasoning.clone(),
                content: "I look.".to_owned(),
            },
            ProviderEvent::ReasoningCompleted {
                activity_id: reasoning,
            },
            ProviderEvent::AgentMessageStarted,
            delta("Done."),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::ReasoningStarted {
                activity_id: activity("acp-reasoning-2"),
            },
            ProviderEvent::ReasoningDelta {
                activity_id: activity("acp-reasoning-2"),
                content: "Then I check.".to_owned(),
            },
            ProviderEvent::ReasoningCompleted {
                activity_id: activity("acp-reasoning-2"),
            },
            ProviderEvent::TurnCompleted,
        ]
    );
}

// --- Tool calls ---------------------------------------------------------------------------------

#[tokio::test]
async fn an_execute_call_is_a_command_kept_so_whatever_its_updates_say_its_output_streaming_as_it_grows()
 {
    let cwd = rooted("w");
    let text =
        |text: &str| json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(tool_call(json!({
                "toolCallId": "run-1",
                "kind": "execute",
                "title": "Run the tests",
                "status": "pending",
                "rawInput": { "command": "cargo test", "cwd": cwd }
            })))
            .send(tool_call_update(json!({
                "toolCallId": "run-1", "status": "in_progress", "kind": "edit",
                "content": text("line 1\n")
            })))
            .send(tool_call_update(json!({
                "toolCallId": "run-1", "content": text("line 1\nline 2\n")
            })))
            .send(tool_call_update(json!({
                "toolCallId": "run-1", "content": text("rewritten")
            })))
            .send(tool_call_update(json!({
                "toolCallId": "run-1", "status": "completed",
                "content": text("line 1\nline 2\nok\n"),
                "rawOutput": { "exitCode": 0 }
            })))
            .send(tool_call(json!({
                "toolCallId": "run-2", "kind": "execute", "title": "git status --short"
            })))
            .send(tool_call_update(
                json!({ "toolCallId": "run-2", "status": "failed" }),
            ))
            .result(end_turn()),
    ))
    .await;

    let output = |content: &str| ProviderEvent::CommandOutputDelta {
        activity_id: activity("run-1"),
        content: content.to_owned(),
    };
    assert_eq!(
        events,
        vec![
            ProviderEvent::CommandStarted {
                activity_id: activity("run-1"),
                command: "cargo test".to_owned(),
                cwd: Some(PathBuf::from(&cwd)),
                read: None,
            },
            output("line 1\n"),
            output("line 2\n"),
            output("ok\n"),
            ProviderEvent::CommandCompleted {
                activity_id: activity("run-1"),
                status: ProviderCommandStatus::Completed,
                exit_status: Some(0),
            },
            ProviderEvent::CommandStarted {
                activity_id: activity("run-2"),
                command: "git status --short".to_owned(),
                cwd: None,
                read: None,
            },
            ProviderEvent::CommandCompleted {
                activity_id: activity("run-2"),
                status: ProviderCommandStatus::Failed,
                exit_status: None,
            },
            ProviderEvent::TurnCompleted,
        ],
        "the rewrite streams nothing, and a command with no arguments stands as its title"
    );
}

#[tokio::test]
async fn an_edit_call_is_a_file_change_proposing_its_diff_before_it_completes() {
    let path = rooted("w/a.rs");
    let gone = rooted("w/gone.rs");
    let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
    let new = "1\n2\n3\n4\nfive\n6\n7\n8\n";
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(tool_call(json!({
                "toolCallId": "edit-1", "kind": "edit", "title": "Edit a.rs", "status": "pending"
            })))
            .send(tool_call_update(json!({
                "toolCallId": "edit-1", "locations": [{ "path": path }]
            })))
            .send(tool_call_update(json!({
                "toolCallId": "edit-1", "status": "in_progress", "kind": "execute",
                "content": [{ "type": "diff", "path": path, "oldText": old, "newText": new }]
            })))
            .send(tool_call_update(
                json!({ "toolCallId": "edit-1", "status": "completed" }),
            ))
            .send(tool_call(json!({
                "toolCallId": "delete-1", "kind": "delete", "title": "Delete gone.rs",
                "content": [{ "type": "diff", "path": gone, "oldText": "bye\n", "newText": "" }]
            })))
            .send(tool_call_update(
                json!({ "toolCallId": "delete-1", "status": "failed" }),
            ))
            .result(end_turn()),
    ))
    .await;

    let updated = FileChange::Update {
        path: PathBuf::from(&path),
        moved_to: None,
    };
    let hunks = vec![ReportedFileDiff {
        change: updated.clone(),
        body: ReportedDiffBody::Hunks(
            "@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n".to_owned(),
        ),
    }];
    let deleted = FileChange::Delete {
        path: PathBuf::from(&gone),
    };
    assert_eq!(
        events,
        vec![
            ProviderEvent::FileChangeStarted {
                activity_id: activity("edit-1"),
                changes: Vec::new(),
            },
            ProviderEvent::FileChangeUpdated {
                activity_id: activity("edit-1"),
                changes: vec![updated],
            },
            ProviderEvent::FileChangeProposed {
                activity_id: activity("edit-1"),
                diffs: hunks.clone(),
            },
            ProviderEvent::FileChangeCompleted {
                activity_id: activity("edit-1"),
                status: ProviderFileChangeStatus::Completed,
                diffs: Some(hunks),
            },
            ProviderEvent::FileChangeStarted {
                activity_id: activity("delete-1"),
                changes: vec![deleted.clone()],
            },
            ProviderEvent::FileChangeProposed {
                activity_id: activity("delete-1"),
                diffs: vec![ReportedFileDiff {
                    change: deleted,
                    body: ReportedDiffBody::WholeText("bye\n".to_owned()),
                }],
            },
            ProviderEvent::FileChangeCompleted {
                activity_id: activity("delete-1"),
                status: ProviderFileChangeStatus::Failed,
                diffs: None,
            },
            ProviderEvent::TurnCompleted,
        ],
        "a change that failed keeps the diff it proposed"
    );
}

#[tokio::test]
async fn any_other_call_is_a_tool_call_named_by_its_mcp_tool_with_its_pictures_kept_as_it_settles()
{
    let file = rooted("w/a.rs");
    let image = "iVBORw0KGgo=";
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(tool_call(json!({
                "toolCallId": "mcp-1",
                "kind": "other",
                "title": "Search the docs",
                "_meta": { "gemini-cli": { "mcp": { "server_name": "docs", "tool_name": "search" } } }
            })))
            .send(tool_call_update(json!({
                "toolCallId": "mcp-1", "rawInput": { "query": "acp" }
            })))
            .send(tool_call_update(json!({
                "toolCallId": "mcp-1",
                "status": "completed",
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "found" } },
                    { "type": "content", "content": { "type": "image", "data": image, "mimeType": "image/png" } },
                    { "type": "content", "content": { "type": "resource_link", "uri": "file:///x", "name": "x" } },
                    { "type": "content", "content": { "type": "audio", "data": "AA==", "mimeType": "audio/wav" } }
                ]
            })))
            .send(tool_call(json!({
                "toolCallId": "read-1",
                "kind": "read",
                "title": "Read a.rs",
                "status": "completed",
                "locations": [{ "path": file, "line": 3 }],
                "rawInput": { "path": file },
                "content": [{ "type": "content", "content": { "type": "text", "text": "fn main() {}" } }]
            })))
            .result(end_turn()),
    ))
    .await;

    let mut pictures = ToolCallPictures::new();
    pictures.push_image(image);
    let read = Some(FileRead {
        path: PathBuf::from(&file),
        layout: ReadLayout::Plain,
    });
    assert_eq!(
        events,
        vec![
            ProviderEvent::ToolCallStarted {
                activity_id: activity("mcp-1"),
                name: "search".to_owned(),
                server: Some("docs".to_owned()),
                input: Some(ToolCallInput::described("Search the docs")),
                read: None,
            },
            ProviderEvent::ToolCallInputKnown {
                activity_id: activity("mcp-1"),
                input: ToolCallInput::of(Some("docs"), "search", &json!({ "query": "acp" })),
                read: None,
            },
            ProviderEvent::ToolCallOutputDelta {
                activity_id: activity("mcp-1"),
                content: "found".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                activity_id: activity("mcp-1"),
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 3,
                pictures,
            },
            ProviderEvent::ToolCallStarted {
                activity_id: activity("read-1"),
                name: "Read a.rs".to_owned(),
                server: None,
                input: Some(ToolCallInput::of(
                    None,
                    "Read a.rs",
                    &json!({ "path": file })
                )),
                read,
            },
            ProviderEvent::ToolCallOutputDelta {
                activity_id: activity("read-1"),
                content: "fn main() {}".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                activity_id: activity("read-1"),
                status: ProviderToolCallStatus::Completed,
                omitted_parts: 0,
                pictures: ToolCallPictures::new(),
            },
            ProviderEvent::TurnCompleted,
        ]
    );
}

// --- Attachments --------------------------------------------------------------------------------

#[tokio::test]
async fn a_providers_images_are_sent_as_image_blocks_where_it_takes_them() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "promptCapabilities": { "image": true } }))
        .rule(Rule::on("session/prompt").result(end_turn()));
    let runtime = runtime(&fake, &script);
    assert!(
        !runtime.supports_image_attachments(),
        "a Provider that has not yet said is taken to take no images"
    );
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    assert!(runtime.supports_image_attachments());
    let mut input = turn("Look at [Image 1].");
    input
        .input
        .prompt
        .as_mut()
        .unwrap()
        .attachments
        .push(ProviderAttachment {
            label: "[Image 1]".to_owned(),
            mime_type: "image/png".to_owned(),
            bytes: vec![1, 2, 3],
        });

    opened.session.start_turn(input).await.expect("sent");
    settled(&mut opened).await;

    assert_eq!(
        fake.received("session/prompt")[0]["params"]["prompt"],
        json!([
            { "type": "text", "text": "Look at [Image 1]." },
            { "type": "image", "data": "AQID", "mimeType": "image/png" }
        ])
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn model_discovery_learns_whether_the_provider_takes_images() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "promptCapabilities": { "image": true } }));
    let runtime = runtime(&fake, &script);

    runtime.list_models().await.expect("the Provider starts");

    assert!(runtime.supports_image_attachments());
    assert!(runtime.capabilities().supports_image_attachments);
}

// --- Notices ------------------------------------------------------------------------------------

#[tokio::test]
async fn a_notice_in_a_turn_is_a_status_or_an_error_and_one_outside_any_is_dropped() {
    let notice = |severity: &str, title: &str, description: Option<&str>| {
        update(json!({
            "sessionUpdate": "notice", "severity": severity, "title": title,
            "description": description
        }))
    };
    let long = "x".repeat(2_000);
    let fake = Fake::new();
    let script = prompt(
        Rule::on("session/prompt")
            .send(notice("info", "Retrying", Some("rate limited")))
            .send(notice("error", "A tool failed", None))
            .send(notice("warning", "", Some("Low disk")))
            .send(notice("catastrophic", &long, None))
            .send(update(json!({
                "sessionUpdate": "plan",
                "entries": [{ "content": "Step", "priority": "high", "status": "pending" }]
            })))
            .send(update(
                json!({ "sessionUpdate": "session_info_update", "title": "A title" }),
            ))
            .result(end_turn())
            .then_send(notice("info", "Between turns", None))
            .then_send(usage_update(10, 100, None)),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();

    let events = settled(&mut opened).await;

    let status = |text: &str| ProviderEvent::StatusMessage {
        text: text.to_owned(),
    };
    assert_eq!(
        events,
        vec![
            status("Retrying: rate limited"),
            ProviderEvent::ErrorMessage {
                text: "A tool failed".to_owned()
            },
            status("Low disk"),
            status(&format!("{}\u{2026}", "x".repeat(1_024))),
            ProviderEvent::TurnCompleted,
        ],
        "plans and titles are passed over"
    );
    assert!(
        matches!(
            next_event(&mut opened.events).await.unwrap().unwrap(),
            ProviderEvent::ContextFill { .. }
        ),
        "the notice between turns is dropped"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

// --- Settlement ---------------------------------------------------------------------------------

#[tokio::test]
async fn each_stop_reason_settles_its_turn_as_it_says() {
    let fake = Fake::new();
    let reasons = [
        "max_tokens",
        "max_turn_requests",
        "refusal",
        "cancelled",
        "ran_out_of_coffee",
    ];
    let mut script = Script::acp(json!({}));
    for reason in reasons.iter().rev() {
        script = script.rule(
            Rule::on("session/prompt")
                .once()
                .result(json!({ "stopReason": reason })),
        );
    }
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    let mut settlements = Vec::new();
    for _ in reasons {
        opened.session.start_turn(turn("Go.")).await.unwrap();
        settlements.push(settled(&mut opened).await);
    }

    let stopped = |limit: &str| ProviderEvent::StatusMessage {
        text: format!("{NAME} stopped: {limit}"),
    };
    assert_eq!(
        settlements,
        vec![
            vec![
                stopped("it reached the most tokens it may write in one turn"),
                ProviderEvent::TurnCompleted,
            ],
            vec![
                stopped("it reached the most requests it may make in one turn"),
                ProviderEvent::TurnCompleted,
            ],
            vec![ProviderEvent::TurnFailed {
                message: format!("{NAME} refused to continue"),
            }],
            vec![ProviderEvent::TurnInterrupted],
            vec![ProviderEvent::TurnCompleted],
        ]
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_prompt_needing_sign_in_fails_its_turn_and_the_provider_is_asked_after_again() {
    let fake = Fake::new();
    // A Provider naming a Model, whose clean verdict stands.
    let script =
        prompt(Rule::on("session/prompt").error(-32000, "Authentication required: sign in first"))
            .rule(Rule::on("session/new").result(json!({
                "sessionId": "acp-session",
                "models": { "currentModelId": "pro", "availableModels": [{ "modelId": "pro" }] }
            })));
    let runtime = runtime(&fake, &script);
    runtime.list_models().await.expect("the Provider starts");
    runtime.list_models().await.expect("the Provider starts");
    assert_eq!(
        fake.launches().len(),
        1,
        "a clean verdict stands, and is not asked again"
    );
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened.session.start_turn(turn("Go.")).await.unwrap();
    let events = settled(&mut opened).await;

    let Some(ProviderEvent::TurnFailed { message }) = events.last() else {
        panic!("the Turn fails: {events:?}");
    };
    assert!(
        message.contains(&format!("sign in to {NAME} outside Shaman")),
        "{message}"
    );
    runtime.list_models().await.expect("the Provider starts");
    assert_eq!(
        fake.launches().len(),
        3,
        "the verdict that it was usable no longer stands"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

// --- Metering -----------------------------------------------------------------------------------

fn fill(sequence: u64, occupied_tokens: u64, capacity_tokens: Option<u64>) -> ProviderEvent {
    ProviderEvent::ContextFill {
        report: ContextFillReport {
            turn_id: None,
            sequence,
            fill: ContextFill {
                occupied_tokens,
                capacity_tokens,
            },
        },
    }
}

fn costing(usage: Usage, usd: f64) -> ProviderEvent {
    costing_in(usage, usd, "acp:fake-acp:acp-session")
}

fn costing_in(usage: Usage, usd: f64, lifetime: &str) -> ProviderEvent {
    ProviderEvent::Usage {
        usage,
        cost: Some(MeteredCost::reported_subtree(
            Cost::from_usd(usd).unwrap(),
            lifetime,
        )),
        model_shares: Vec::new(),
    }
}

/// The Resume State a Session of the fake in `workspace` keeps, with `cost` its running total.
fn resume_state(workspace: &Workspace, resumable: bool, cost: Option<(u32, f64)>) -> Value {
    let mut state = json!({
        "acp_session_id": "acp-session",
        "cwd": workspace.cwd(),
        "resumable": resumable,
    });
    if let Some((restarts, usd)) = cost {
        state["cost"] = json!({
            "restarts": restarts,
            "nano_usd": Cost::from_usd(usd).unwrap().nano_usd(),
        });
    }
    state
}

fn resumed(state: Value) -> ProviderEvent {
    ProviderEvent::ResumeStateChanged {
        resume_state: ProviderResumeState::new(state),
    }
}

#[tokio::test]
async fn usage_updates_fill_the_context_and_report_a_running_usd_cost_a_later_turn_carries() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(Rule::on("session/prompt").result(end_turn()))
        .rule(
            Rule::on("session/prompt")
                .once()
                .send(usage_update(1_000, 200_000, Some((0.5, "USD"))))
                .send(usage_update(1_100, 0, Some((3.0, "credits"))))
                .send(usage_update(1_150, 200_000, Some((0.25, "USD"))))
                .result(json!({
                    "stopReason": "end_turn",
                    "usage": {
                        "totalTokens": 160, "inputTokens": 100, "outputTokens": 60,
                        "thoughtTokens": 20, "cachedReadTokens": 30, "cachedWriteTokens": 10
                    }
                }))
                .then_send(usage_update(1_200, 200_000, Some((0.75, "usd")))),
        );
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();
    let mut opened = open(&runtime, workspace.request(None)).await;

    opened.session.start_turn(turn("Go.")).await.unwrap();
    let first = settled(&mut opened).await;
    let between = [
        next_event(&mut opened.events).await.unwrap().unwrap(),
        next_event(&mut opened.events).await.unwrap().unwrap(),
    ];
    opened.session.start_turn(turn("Again.")).await.unwrap();
    let second = settled(&mut opened).await;

    assert_eq!(
        first,
        vec![
            fill(1, 1_000, Some(200_000)),
            resumed(resume_state(&workspace, false, Some((0, 0.5)))),
            costing(Usage::default(), 0.5),
            fill(2, 1_100, None),
            fill(3, 1_150, Some(200_000)),
            costing(
                Usage {
                    fresh_input_tokens: Some(60),
                    cache_read_tokens: Some(30),
                    cache_write_tokens: Some(10),
                    output_tokens: Some(40),
                    reasoning_tokens: Some(20),
                    native_meter: None,
                },
                0.5
            ),
            ProviderEvent::TurnCompleted,
        ],
        "a cost in credits, or one lower than the total before it, is not read"
    );
    assert_eq!(
        between,
        [
            fill(4, 1_200, Some(200_000)),
            resumed(resume_state(&workspace, false, Some((0, 0.75)))),
        ],
        "a cost reported between Turns opens nothing"
    );
    assert_eq!(
        second,
        vec![
            costing(Usage::default(), 0.75),
            ProviderEvent::TurnCompleted
        ],
        "the next Turn carries it"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

/// Antigravity's answer, as `agy acp` gave it: its `totalTokens` adds the cache reads to the input
/// rather than counting them within it, so its input is fresh input already.
#[tokio::test]
async fn a_turns_input_holds_no_cache_reads_where_its_total_counts_them_beside_it() {
    let events = one_turn(prompt(Rule::on("session/prompt").result(json!({
        "stopReason": "end_turn",
        "usage": {
            "inputTokens": 77_802, "outputTokens": 939, "cachedReadTokens": 89_917,
            "cachedWriteTokens": 0, "thoughtTokens": 669, "totalTokens": 168_658
        }
    }))))
    .await;

    assert_eq!(
        events,
        vec![
            ProviderEvent::Usage {
                usage: Usage {
                    fresh_input_tokens: Some(77_802),
                    cache_read_tokens: Some(89_917),
                    cache_write_tokens: Some(0),
                    output_tokens: Some(270),
                    reasoning_tokens: Some(669),
                    native_meter: None,
                },
                cost: None,
                model_shares: Vec::new(),
            },
            ProviderEvent::TurnCompleted,
        ]
    );
}

/// A table pricing `pro` as its maker, Google, does: $3 a million fresh input tokens, $0.15 cache
/// reads and $15 output.
fn priced_pro() -> std::sync::Arc<PricingSource> {
    std::sync::Arc::new(PricingSource::holding(&json!({
        "google": { "models": { "pro": {
            "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.15 }
        } } }
    })))
}

/// A turn as [`turn`] makes one, run on `pro`.
fn turn_on_pro(text: &str) -> crate::provider::ProviderTurnInput {
    let mut input = turn(text);
    input.selection.model = ModelId::new("pro");
    input
}

/// A Provider whose session runs `pro`, answering each prompt as `prompt` does.
fn running_pro(prompt: Rule) -> Script {
    Script::acp(json!({}))
        .rule(prompt)
        .rule(Rule::on("session/new").result(json!({
            "sessionId": "acp-session",
            "configOptions": [{
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": "pro", "options": [{ "value": "pro" }]
            }],
        })))
}

/// What a Turn of a million fresh input tokens, a million cache reads and a hundred thousand
/// output tokens answers, its cache reads beside its input as Antigravity counts them.
fn answered_with_a_million_of_each() -> Value {
    json!({
        "stopReason": "end_turn",
        "usage": {
            "inputTokens": 1_000_000, "cachedReadTokens": 1_000_000, "outputTokens": 100_000,
            "totalTokens": 2_100_000
        }
    })
}

async fn one_priced_turn(script: Script) -> Vec<ProviderEvent> {
    let fake = Fake::new();
    let runtime = runtime(&fake, &script).with_pricing_source(priced_pro());
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn_on_pro("Go.")).await.unwrap();
    let events = settled(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
    events
}

#[tokio::test]
async fn a_turn_whose_provider_reports_no_cost_is_estimated_at_its_models_rates() {
    let events = one_priced_turn(running_pro(
        Rule::on("session/prompt").result(answered_with_a_million_of_each()),
    ))
    .await;

    let [
        ProviderEvent::Usage {
            cost: Some(cost), ..
        },
        ProviderEvent::TurnCompleted,
    ] = events.as_slice()
    else {
        panic!("a priced Usage, then the Turn completes: {events:?}");
    };
    assert_eq!(
        (
            cost.cost(),
            cost.basis(),
            cost.coverage(),
            cost.is_partial()
        ),
        (
            Cost::from_usd(4.65).unwrap(),
            CostBasis::Estimated,
            &CostCoverage::Turn,
            false
        ),
        "$3 of fresh input, $0.15 of cache reads and $1.50 of output, this Turn's alone"
    );
}

#[tokio::test]
async fn a_cost_the_provider_reports_stands_over_an_estimate() {
    let events = one_priced_turn(running_pro(
        Rule::on("session/prompt")
            .send(usage_update(1_000, 200_000, Some((0.5, "USD"))))
            .result(answered_with_a_million_of_each()),
    ))
    .await;

    let costs: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::Usage { cost, .. } => Some(cost.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        costs,
        vec![
            Some(MeteredCost::reported_subtree(
                Cost::from_usd(0.5).unwrap(),
                "acp:fake-acp:acp-session"
            ));
            2
        ]
    );
}

/// A Provider that has reported a cost reports its own: a later Turn it reports none of is left
/// unpriced rather than estimated, as a running total it reports later would count that Turn's
/// work again on top of the estimate (ADR 0054).
#[tokio::test]
async fn a_provider_that_has_reported_a_cost_is_never_estimated_after() {
    let fake = Fake::new();
    let script = running_pro(Rule::on("session/prompt").result(answered_with_a_million_of_each()))
        .rule(
            Rule::on("session/prompt")
                .matching("Report.")
                .send(usage_update(1_000, 200_000, Some((0.5, "USD"))))
                .result(answered_with_a_million_of_each()),
        );
    let runtime = runtime(&fake, &script).with_pricing_source(priced_pro());
    let mut reporting = open(&runtime, Workspace::new().request(None)).await;
    reporting
        .session
        .start_turn(turn_on_pro("Report."))
        .await
        .unwrap();
    settled(&mut reporting).await;
    reporting
        .session
        .shutdown()
        .await
        .expect("the Session stops");

    let mut later = open(&runtime, Workspace::new().request(None)).await;
    later.session.start_turn(turn_on_pro("Go.")).await.unwrap();
    let events = settled(&mut later).await;
    later.session.shutdown().await.expect("the Session stops");

    assert!(
        matches!(
            events.as_slice(),
            [
                ProviderEvent::Usage { cost: None, .. },
                ProviderEvent::TurnCompleted
            ]
        ),
        "{events:?}"
    );
}

// --- Compaction ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_compaction_in_a_turn_is_recorded_there_with_its_summary_and_the_fill_either_side() {
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(usage_update(9_000, 10_000, None))
            .send(compaction("c1", "in_progress"))
            .send(compaction("c1", "in_progress"))
            .send(summary_chunk("c1", "Kept "))
            .send(summary_chunk("c1", "the plan."))
            .send(usage_update(2_000, 10_000, None))
            .send(compaction("c1", "completed"))
            .result(end_turn()),
    ))
    .await;

    assert_eq!(
        events,
        vec![
            fill(1, 9_000, Some(10_000)),
            ProviderEvent::CompactionStarted,
            fill(2, 2_000, Some(10_000)),
            ProviderEvent::CompactionCompleted {
                before_tokens: Some(9_000),
                after_tokens: Some(2_000),
                summary: Some("Kept the plan.".to_owned()),
            },
            ProviderEvent::TurnCompleted,
        ],
        "a compaction restating that it runs is the same one"
    );
}

#[tokio::test]
async fn a_compaction_between_turns_runs_in_a_continuation_of_its_own() {
    let fake = Fake::new();
    let script = prompt(
        Rule::on("session/prompt")
            .result(end_turn())
            .then_send(compaction("c2", "in_progress"))
            .then_send(update(json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "c2",
                "status": "completed",
                "summary": [{ "type": "text", "text": "What was done." }]
            })))
            .then_send(compaction("c3", "in_progress"))
            .then_send(update(json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "c3",
                "status": "failed",
                "error": "context too small"
            }))),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    settled(&mut opened).await;

    let completed = settled(&mut opened).await;
    let failed = settled(&mut opened).await;

    let continuation = ProviderEvent::ContinuationStarted {
        selection: turn("Go.").selection,
    };
    assert_eq!(
        completed,
        vec![
            continuation.clone(),
            ProviderEvent::CompactionStarted,
            ProviderEvent::CompactionCompleted {
                before_tokens: None,
                after_tokens: None,
                summary: Some("What was done.".to_owned()),
            },
            ProviderEvent::TurnCompleted,
        ]
    );
    assert_eq!(
        failed,
        vec![
            continuation,
            ProviderEvent::CompactionStarted,
            ProviderEvent::CompactionFailed {
                error: Some("context too small".to_owned()),
            },
            ProviderEvent::TurnFailed {
                message: format!(
                    "{NAME} could not compact this session's context: context too small"
                ),
            },
        ]
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn an_interrupt_settles_a_compactions_continuation_and_what_it_later_says_is_passed_over() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(
            Rule::on("session/prompt")
                .send(compaction("c4", "completed"))
                .send(message_chunk("Hi."))
                .result(end_turn()),
        )
        .rule(
            Rule::on("session/prompt")
                .once()
                .result(end_turn())
                .then_send(compaction("c4", "in_progress")),
        );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    settled(&mut opened).await;
    assert!(matches!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::ContinuationStarted { .. }
    ));
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::CompactionStarted
    );

    let interruption = opened.session.interrupt_turn().await.unwrap();

    assert_eq!(interruption, ProviderInterruption::Stopped);
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::TurnInterrupted
    );
    assert!(fake.received("session/cancel").is_empty());
    opened.session.start_turn(turn("Again.")).await.unwrap();
    assert_eq!(
        settled(&mut opened).await,
        vec![
            ProviderEvent::AgentMessageStarted,
            delta("Hi."),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ]
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_compaction_cancelled_settles_with_its_interrupted_turn_and_fails_where_nothing_asked() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(
            Rule::on("session/prompt")
                .send(compaction("c6", "in_progress"))
                .send(compaction("c6", "cancelled"))
                .result(end_turn()),
        )
        .rule(
            Rule::on("session/prompt")
                .once()
                .send(compaction("c5", "in_progress"))
                .hold(),
        )
        .rule(
            Rule::on("session/cancel")
                .send(compaction("c5", "cancelled"))
                .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
        );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        ProviderEvent::CompactionStarted
    );

    opened.session.interrupt_turn().await.unwrap();
    let interrupted = settled(&mut opened).await;
    opened.session.start_turn(turn("Again.")).await.unwrap();
    let cancelled = settled(&mut opened).await;

    assert_eq!(interrupted, vec![ProviderEvent::TurnInterrupted]);
    assert_eq!(
        cancelled,
        vec![
            ProviderEvent::CompactionStarted,
            ProviderEvent::CompactionFailed {
                error: Some(format!("{NAME} cancelled the compaction")),
            },
            ProviderEvent::TurnCompleted,
        ]
    );
    opened.session.shutdown().await.expect("the Session stops");
}

// --- Output between Turns -----------------------------------------------------------------------

/// Runs a Turn, after which the Provider writes `stray` and then a Context Fill reading, and
/// another Turn that writes a message: what was written between them opens nothing in either.
async fn stray_between_turns(stray: Value) {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(
            Rule::on("session/prompt")
                .send(message_chunk("Next."))
                .result(end_turn()),
        )
        .rule(
            Rule::on("session/prompt")
                .once()
                .result(end_turn())
                .then_send(stray)
                .then_send(usage_update(10, 100, None)),
        );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    assert_eq!(
        settled(&mut opened).await,
        vec![ProviderEvent::TurnCompleted]
    );
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        fill(1, 10, Some(100)),
        "what was written between Turns is passed over"
    );

    opened.session.start_turn(turn("Again.")).await.unwrap();

    assert_eq!(
        settled(&mut opened).await,
        vec![
            ProviderEvent::AgentMessageStarted,
            delta("Next."),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::TurnCompleted,
        ],
        "and nothing of it is closed in the next Turn"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_message_chunk_between_turns_is_passed_over() {
    stray_between_turns(message_chunk("Late words.")).await;
}

#[tokio::test]
async fn a_thought_chunk_between_turns_is_passed_over() {
    stray_between_turns(thought("Late thought.")).await;
}

#[tokio::test]
async fn a_tool_call_between_turns_is_passed_over() {
    stray_between_turns(tool_call(json!({
        "toolCallId": "late-1", "kind": "other", "title": "Late", "status": "in_progress"
    })))
    .await;
}

// --- Commands, File Changes and interrupts ------------------------------------------------------

#[tokio::test]
async fn a_command_opened_before_its_arguments_stands_once_they_name_its_command() {
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(message_chunk("Running "))
            .send(tool_call(json!({
                "toolCallId": "run-1", "kind": "execute", "title": "Terminal", "status": "pending"
            })))
            .send(message_chunk("it."))
            .send(tool_call_update(json!({
                "toolCallId": "run-1", "rawInput": { "command": "ls -la" }
            })))
            .send(tool_call_update(
                json!({ "toolCallId": "run-1", "status": "completed" }),
            ))
            .result(end_turn()),
    ))
    .await;

    assert_eq!(
        events,
        vec![
            ProviderEvent::AgentMessageStarted,
            delta("Running "),
            delta("it."),
            ProviderEvent::AgentMessageCompleted,
            ProviderEvent::CommandStarted {
                activity_id: activity("run-1"),
                command: "ls -la".to_owned(),
                cwd: None,
                read: None,
            },
            ProviderEvent::CommandCompleted {
                activity_id: activity("run-1"),
                status: ProviderCommandStatus::Completed,
                exit_status: None,
            },
            ProviderEvent::TurnCompleted,
        ],
        "a command waiting for its arguments stands nowhere until they come"
    );
}

#[tokio::test]
async fn a_move_naming_two_locations_and_a_diff_creating_a_file_are_the_changes_they_say() {
    let from = rooted("w/old.rs");
    let to = rooted("w/new.rs");
    let created = rooted("w/fresh.rs");
    let events = one_turn(prompt(
        Rule::on("session/prompt")
            .send(tool_call(json!({
                "toolCallId": "move-1", "kind": "move", "title": "Move old.rs",
                "status": "completed",
                "locations": [{ "path": from }, { "path": to }]
            })))
            .send(tool_call(json!({
                "toolCallId": "create-1", "kind": "edit", "title": "Create fresh.rs",
                "status": "in_progress",
                "content": [{ "type": "diff", "path": created, "newText": "fn fresh() {}\n" }]
            })))
            .send(tool_call_update(
                json!({ "toolCallId": "create-1", "status": "completed" }),
            ))
            .result(end_turn()),
    ))
    .await;

    let added = FileChange::Add {
        path: PathBuf::from(&created),
    };
    let whole = vec![ReportedFileDiff {
        change: added.clone(),
        body: ReportedDiffBody::WholeText("fn fresh() {}\n".to_owned()),
    }];
    assert_eq!(
        events,
        vec![
            ProviderEvent::FileChangeStarted {
                activity_id: activity("move-1"),
                changes: vec![FileChange::Update {
                    path: PathBuf::from(&from),
                    moved_to: Some(PathBuf::from(&to)),
                }],
            },
            ProviderEvent::FileChangeCompleted {
                activity_id: activity("move-1"),
                status: ProviderFileChangeStatus::Completed,
                diffs: None,
            },
            ProviderEvent::FileChangeStarted {
                activity_id: activity("create-1"),
                changes: vec![added],
            },
            ProviderEvent::FileChangeProposed {
                activity_id: activity("create-1"),
                diffs: whole.clone(),
            },
            ProviderEvent::FileChangeCompleted {
                activity_id: activity("create-1"),
                status: ProviderFileChangeStatus::Completed,
                diffs: Some(whole),
            },
            ProviderEvent::TurnCompleted,
        ]
    );
}

#[tokio::test]
async fn an_interrupt_settles_a_file_change_still_open_keeping_the_diff_it_proposed() {
    let path = rooted("w/a.rs");
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(
            Rule::on("session/prompt")
                .send(tool_call(json!({
                    "toolCallId": "edit-1", "kind": "edit", "title": "Edit a.rs",
                    "status": "in_progress",
                    "content": [{ "type": "diff", "path": path, "oldText": "a\n", "newText": "b\n" }]
                })))
                .hold(),
        )
        .rule(
            Rule::on("session/cancel")
                .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
        );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    let proposed = [
        next_event(&mut opened.events).await.unwrap().unwrap(),
        next_event(&mut opened.events).await.unwrap().unwrap(),
    ];
    assert!(matches!(
        proposed,
        [
            ProviderEvent::FileChangeStarted { .. },
            ProviderEvent::FileChangeProposed { .. }
        ]
    ));

    opened.session.interrupt_turn().await.unwrap();

    assert_eq!(
        settled(&mut opened).await,
        vec![
            ProviderEvent::FileChangeCompleted {
                activity_id: activity("edit-1"),
                status: ProviderFileChangeStatus::Interrupted,
                diffs: None,
            },
            ProviderEvent::TurnInterrupted,
        ],
        "a change cut off keeps the diff it proposed (ADR-0085)"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

// --- Cost across processes ----------------------------------------------------------------------

/// Runs one Turn reporting `usd` on a resumable Session begun from `stored`, answering its
/// events.
async fn costed_turn(workspace: &Workspace, stored: Option<Value>, usd: f64) -> Vec<ProviderEvent> {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true })).rule(
        Rule::on("session/prompt")
            .send(usage_update(10, 100, Some((usd, "USD"))))
            .result(end_turn()),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(
        &runtime,
        workspace.request(stored.map(ProviderResumeState::new)),
    )
    .await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    let events = settled(&mut opened).await;
    opened.session.shutdown().await.expect("the Session stops");
    events
}

#[tokio::test]
async fn a_running_cost_carries_into_the_next_process_and_one_counted_afresh_begins_a_new_lifetime()
{
    let workspace = Workspace::new();
    let first = costed_turn(&workspace, None, 2.0).await;
    let carried = resume_state(&workspace, true, Some((0, 2.0)));
    assert_eq!(
        first,
        vec![
            fill(1, 10, Some(100)),
            resumed(carried.clone()),
            costing(Usage::default(), 2.0),
            costing(Usage::default(), 2.0),
            ProviderEvent::TurnCompleted,
        ]
    );

    let going_on = costed_turn(&workspace, Some(carried.clone()), 2.5).await;
    assert_eq!(
        going_on[1..3],
        [
            resumed(resume_state(&workspace, true, Some((0, 2.5)))),
            costing(Usage::default(), 2.5),
        ],
        "a total going on from the one carried in stays in its lifetime"
    );

    let afresh = costed_turn(&workspace, Some(carried), 0.5).await;
    assert_eq!(
        afresh[1..3],
        [
            resumed(resume_state(&workspace, true, Some((1, 0.5)))),
            costing_in(Usage::default(), 0.5, "acp:fake-acp:acp-session#1"),
        ],
        "a first report lower than the total carried in counts afresh, in a lifetime of its own"
    );
}

// --- Compactions outlasting their Turn ----------------------------------------------------------

#[tokio::test]
async fn a_compaction_outlasting_its_turn_settles_with_it_and_its_later_end_is_passed_over() {
    let fake = Fake::new();
    let script = prompt(
        Rule::on("session/prompt")
            .send(compaction("c1", "in_progress"))
            .result(end_turn())
            .then_send(compaction("c1", "completed"))
            .then_send(usage_update(10, 100, None)),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();

    assert_eq!(
        settled(&mut opened).await,
        vec![
            ProviderEvent::CompactionStarted,
            ProviderEvent::TurnCompleted
        ]
    );
    assert_eq!(
        next_event(&mut opened.events).await.unwrap().unwrap(),
        fill(1, 10, Some(100)),
        "its end opens no Continuation to record it a second time"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_compaction_begun_while_another_runs_is_passed_over_whole() {
    let fake = Fake::new();
    let script = prompt(
        Rule::on("session/prompt")
            .result(end_turn())
            .then_send(compaction("c1", "in_progress"))
            .then_send(compaction("c2", "in_progress"))
            .then_send(compaction("c2", "completed"))
            .then_send(compaction("c1", "completed")),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();
    settled(&mut opened).await;

    assert_eq!(
        settled(&mut opened).await,
        vec![
            ProviderEvent::ContinuationStarted {
                selection: turn("Go.").selection,
            },
            ProviderEvent::CompactionStarted,
            ProviderEvent::CompactionCompleted {
                before_tokens: None,
                after_tokens: None,
                summary: None,
            },
            ProviderEvent::TurnCompleted,
        ],
        "the second's end does not settle the first's Continuation"
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn an_acp_provider_declares_no_manual_compaction_no_prompt_cache_and_no_steer() {
    let fake = Fake::new();
    let runtime = runtime(&fake, &Script::acp(json!({})));
    let capabilities = runtime.capabilities();
    assert_eq!(
        capabilities.manual_compaction,
        crate::protocol::ManualCompaction::Unsupported
    );
    assert!(!capabilities.supports_steer);
    assert_eq!(
        runtime.cache_lifetime(),
        crate::provider::CacheLifetime::None
    );
}
