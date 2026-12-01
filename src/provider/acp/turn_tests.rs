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
    protocol::{ContextFill, Cost, FileChange, FileRead, ReadLayout, Usage},
    provider::{
        ContextFillReport, MeteredCost, ProviderActivityId, ProviderAttachment,
        ProviderCommandStatus, ProviderEvent, ProviderFileChangeStatus, ProviderInterruption,
        ProviderRuntime, ProviderToolCallStatus, ReportedDiffBody, ReportedFileDiff, ToolCallInput,
        ToolCallPictures,
    },
};

/// Every event up to and including the one that settles the Turn or Continuation running.
async fn settled(opened: &mut Opened) -> Vec<ProviderEvent> {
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
    let script =
        prompt(Rule::on("session/prompt").error(-32000, "Authentication required: sign in first"));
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

    let [ProviderEvent::TurnFailed { message }] = events.as_slice() else {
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
    ProviderEvent::Usage {
        usage,
        cost: Some(MeteredCost::reported_subtree(
            Cost::from_usd(usd).unwrap(),
            "acp:fake-acp:acp-session",
        )),
        model_shares: Vec::new(),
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
    let mut opened = open(&runtime, Workspace::new().request(None)).await;

    opened.session.start_turn(turn("Go.")).await.unwrap();
    let first = settled(&mut opened).await;
    let between = next_event(&mut opened.events).await.unwrap().unwrap();
    opened.session.start_turn(turn("Again.")).await.unwrap();
    let second = settled(&mut opened).await;

    assert_eq!(
        first,
        vec![
            fill(1, 1_000, Some(200_000)),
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
        fill(4, 1_200, Some(200_000)),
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
