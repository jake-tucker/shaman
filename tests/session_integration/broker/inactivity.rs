//! ADR-0126 through the broker and the input the delegating provider receives.

use super::*;
use shaman::protocol::SubagentInactivityTimeout;
use shaman::provider::{ProviderActivityId, Report};

#[tokio::test]
async fn adjusting_an_interval_changes_only_the_countdown() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = delegating(dir.path(), "broker-inactivity-adjust", None).await;
    let (id, _child) = spawn_working_child(&mut parent).await;
    let before = read_session(&parent.descriptor, id).await;
    let reading = parent.client.read_subagent(id).await;
    assert_eq!(reading["inactivity_timeout_seconds"], 300);
    assert!(reading["progress"]["quiet_ms"].is_u64());

    let refused = parent
        .client
        .call_tool(
            "send_to_subagent",
            json!({"id":id, "inactivity_timeout_seconds":59}),
        )
        .await;
    assert_eq!(refused["isError"], true);
    assert_eq!(
        parent.client.read_subagent(id).await["inactivity_timeout_seconds"],
        300
    );

    let changed = parent
        .client
        .call_tool(
            "send_to_subagent",
            json!({"id":id, "inactivity_timeout_seconds":60}),
        )
        .await;
    assert_eq!(changed["structuredContent"]["adjusted"], true);
    assert_eq!(
        parent.client.read_subagent(id).await["inactivity_timeout_seconds"],
        60
    );
    let after = read_session(&parent.descriptor, id).await;
    assert_eq!(after.turns.len(), before.turns.len());
    assert_eq!(after.messages, before.messages);
    assert_eq!(after.queued_delegations, 0);
    parent.hosted.server.shutdown().await.unwrap();
}

async fn supervised(dir: &Path, channel: &str) -> Delegating {
    start_delegating(
        host_providers_with_timings(
            dir,
            channel,
            None,
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                ..ServerTimings::default()
            }
            .with_subagent_inactivity_second(Duration::from_millis(1)),
        )
        .await,
    )
    .await
}

#[tokio::test]
async fn a_silent_command_wakes_an_idle_parent_then_repeats_without_settling_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = supervised(dir.path(), "broker-inactivity-wake").await;
    let (id, child) = spawn_working_child(&mut parent).await;
    let command = ProviderActivityId::new("test");
    child
        .emit_and_wait_until_observed(ProviderEvent::CommandStarted {
            activity_id: command.clone(),
            command: "cargo test".into(),
            cwd: None,
            read: None,
        })
        .await;
    let tail = format!("{}\n", "界".repeat(499));
    child
        .emit_and_wait_until_observed(ProviderEvent::CommandOutputDelta {
            activity_id: command,
            content: format!("discarded{tail}"),
        })
        .await;
    settle_callers_turn(&parent, "the parent is idle").await;
    let wake = timeout(PROGRESS_DEADLINE, parent.caller_provider.next_turn())
        .await
        .expect("a silent child wakes the parent");
    let [Report::SubagentInactivity(notice)] = wake.reports() else {
        panic!("one inactivity notice: {:?}", wake.reports());
    };
    assert_eq!(notice.subagent, id);
    let notice = notice.to_string();
    assert!(
        notice.contains("cargo test") && notice.contains(&tail),
        "{notice}"
    );
    assert!(!notice.contains("discarded"));
    wake.succeed();
    let reading = parent.client.read_subagent(id).await;
    assert_eq!(reading["status"], "working");
    assert_eq!(reading["progress"]["command"], "cargo test");
    assert!(reading["progress"]["command_duration_ms"].is_u64());
    assert_eq!(reading["progress"]["output"], tail);
    let repeat = timeout(PROGRESS_DEADLINE, parent.caller_provider.next_steer())
        .await
        .expect("silence continues");
    assert!(
        matches!(repeat.reports(), [Report::SubagentInactivity(notice)] if notice.subagent == id)
    );
    repeat.succeed();
    let snapshot = read_session(&parent.descriptor, parent.caller).await;
    assert_eq!(
        reports::held_in(&snapshot, snapshot.turns.last().unwrap().id),
        0
    );
    child
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let result = timeout(PROGRESS_DEADLINE, parent.caller_provider.next_steer())
        .await
        .expect("completion remains owed");
    assert_eq!(as_subagent(&result.reports()[0]).subagent, id);
    result.succeed();
    parent.hosted.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_wait_returns_an_inactivity_notice_and_the_final_report_still_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = supervised(dir.path(), "broker-inactivity-wait").await;
    let mut spawn = researcher("codex", "gpt-5.5", json!({}));
    spawn["inactivity_timeout_seconds"] = json!(450);
    let id = parent.client.spawn_subagent(spawn).await;
    let (child, _) = run_child(&mut parent.hosted.codex, codex_selection("high")).await;
    assert_eq!(
        parent.client.read_subagent(id).await["inactivity_timeout_seconds"],
        450
    );
    let answer = timeout(
        PROGRESS_DEADLINE,
        parent.client.wait_subagents(json!({"ids":[id]})),
    )
    .await
    .expect("the notice releases the blocked wait");
    assert_eq!(answer["timed_out"], false);
    assert_eq!(answer["settled"], json!([]));
    assert!(
        answer["inactivity"][0]
            .as_str()
            .unwrap()
            .contains(&id.to_string())
    );
    child
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let steer = timeout(PROGRESS_DEADLINE, parent.caller_provider.next_steer())
        .await
        .expect("a single settlement steer");
    assert_eq!(as_subagent(&steer.reports()[0]).subagent, id);
    steer.succeed();
    parent.hosted.server.shutdown().await.unwrap();
}

async fn notice_continuation(
    parent: &mut Delegating,
) -> (
    SessionId,
    ControlledProviderSession,
    SessionId,
    ControlledProviderSession,
) {
    let id = parent
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (mut child, handoff) =
        stops::run_handed_child(&mut parent.hosted.codex, codex_selection("high")).await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    let leaf = client
        .spawn_subagent(researcher("claude", "haiku", json!({})))
        .await;
    let (leaf_provider, _) = run_child(&mut parent.hosted.claude, stops::haiku_selection()).await;
    settle_callers_turn(parent, "the grandparent is idle").await;
    child
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let first = timeout(PROGRESS_DEADLINE, parent.caller_provider.next_turn())
        .await
        .unwrap();
    assert!(as_subagent(&first.reports()[0]).promises_another());
    first.succeed();
    parent
        .caller_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    let check = timeout(PROGRESS_DEADLINE, child.next_turn())
        .await
        .expect("the child checks its own delegation");
    assert!(
        matches!(check.reports(), [Report::SubagentInactivity(notice)] if notice.subagent == leaf)
    );
    check.succeed();
    (id, child, leaf, leaf_provider)
}

#[tokio::test]
async fn a_new_delegation_interrupts_the_notice_continuation_and_begins_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = supervised(dir.path(), "broker-inactivity-steered").await;
    let (id, mut child, leaf, _leaf_provider) = notice_continuation(&mut parent).await;
    say(&parent.descriptor, id, &child, "Checking progress").await;
    let (answer, ()) = tokio::join!(
        parent.client.send_to_subagent(id, "Tell me what you found"),
        async {
            timeout(PROGRESS_DEADLINE, child.next_interrupt())
                .await
                .unwrap()
                .succeed();
            child
                .emit_and_wait_until_observed(ProviderEvent::TurnInterrupted)
                .await;
            let resumed = timeout(PROGRESS_DEADLINE, child.next_turn()).await.unwrap();
            assert!(resumed.prompt().contains("Tell me what you found"));
            resumed.succeed();
        }
    );
    assert_eq!(answer["delivered"], "resumed");
    let snapshot = read_session(&parent.descriptor, id).await;
    assert_eq!(snapshot.turns[1].status, TurnStatus::Interrupted);
    assert_eq!(snapshot.turns[2].status, TurnStatus::Active);
    assert_eq!(parent.client.read_subagent(leaf).await["status"], "working");
    parent.hosted.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_notice_only_continuation_does_not_wake_the_grandparent() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = supervised(dir.path(), "broker-inactivity-nested").await;
    let (id, mut child, leaf, leaf_provider) = notice_continuation(&mut parent).await;
    child
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;

    leaf_provider
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let final_turn = timeout(PROGRESS_DEADLINE, child.next_turn())
        .await
        .expect("the leaf's completion reaches the child");
    assert_eq!(as_subagent(&final_turn.reports()[0]).subagent, leaf);
    final_turn.succeed();
    assert!(parent.caller_provider.try_next_turn().is_none());
    child
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    let last = timeout(PROGRESS_DEADLINE, parent.caller_provider.next_turn())
        .await
        .expect("the grandparent hears the final result");
    let report = as_subagent(&last.reports()[0]);
    assert_eq!(report.subagent, id);
    assert!(!report.promises_another());
    last.succeed();
    parent.hosted.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn disabling_notices_overrides_an_agents_choice_until_the_user_reenables_them() {
    let dir = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let mut parent = delegating(dir.path(), "broker-inactivity-off", Some(config.path())).await;
    let mut spawn = researcher("codex", "gpt-5.5", json!({}));
    spawn["inactivity_timeout_seconds"] = json!(900);
    let id = parent.client.spawn_subagent(spawn).await;
    let (_child, _) = run_child(&mut parent.hosted.codex, codex_selection("high")).await;
    for (value, expected) in [
        (
            Some(SubagentInactivityTimeout::Seconds(120.try_into().unwrap())),
            json!(900),
        ),
        (Some(SubagentInactivityTimeout::Off), Value::Null),
        (None, json!(300)),
    ] {
        mutate_setting(
            &parent.descriptor,
            SettingMutation::BrokerSubagentInactivityTimeout { value },
        )
        .await;
        let reading = parent.client.read_subagent(id).await;
        assert_eq!(reading.get("inactivity_timeout_seconds"), Some(&expected));
        if expected.is_null() {
            let refused = parent
                .client
                .call_tool(
                    "send_to_subagent",
                    json!({"id":id, "inactivity_timeout_seconds":60}),
                )
                .await;
            assert_eq!(refused["isError"], true);
        }
    }
    parent.hosted.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn progress_includes_redacted_tool_output_and_excludes_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = delegating(dir.path(), "broker-inactivity-redaction", None).await;
    let (id, child) = spawn_working_child(&mut parent).await;
    let tool = ProviderActivityId::new("tool");
    let reasoning = ProviderActivityId::new("reasoning");
    for event in [
        ProviderEvent::ToolCallStarted {
            activity_id: tool.clone(),
            name: "read_logs".into(),
            server: None,
            input: None,
            read: None,
        },
        ProviderEvent::ToolCallOutputDelta {
            activity_id: tool,
            content: "Authorization: Bearer abcdef0123456789\n".into(),
        },
        ProviderEvent::ReasoningStarted {
            activity_id: reasoning.clone(),
        },
        ProviderEvent::ReasoningDelta {
            activity_id: reasoning,
            content: "private thoughts".into(),
        },
    ] {
        child.emit_and_wait_until_observed(event).await;
    }
    let reading = parent.client.read_subagent(id).await;
    assert_eq!(reading["progress"]["activity"], "read_logs");
    assert_eq!(reading["progress"]["output"], "Authorization: Bearer ***\n");
    assert!(!reading.to_string().contains("private thoughts"));
    assert!(!reading.to_string().contains("abcdef0123456789"));
    parent.hosted.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_ancestor_steering_a_leaf_adjusts_the_live_delegations_interval() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = delegating(dir.path(), "broker-inactivity-ancestor", None).await;
    parent
        .client
        .spawn_subagent(researcher("codex", "gpt-5.5", json!({})))
        .await;
    let (_child, handoff) =
        stops::run_handed_child(&mut parent.hosted.codex, codex_selection("high")).await;
    let mut client = McpClient::handed(&handoff);
    client.initialize().await;
    let mut spawn = researcher("claude", "haiku", json!({}));
    spawn["inactivity_timeout_seconds"] = json!(750);
    let leaf = client.spawn_subagent(spawn).await;
    let (mut provider, _) = run_child(&mut parent.hosted.claude, stops::haiku_selection()).await;
    let before = parent.client.read_subagent(leaf).await;
    let (answer, ()) = tokio::join!(
        parent.client.call_tool(
            "send_to_subagent",
            json!({"id":leaf, "message":"Run the long suite", "inactivity_timeout_seconds":1200})
        ),
        async {
            timeout(PROGRESS_DEADLINE, provider.next_steer())
                .await
                .unwrap()
                .succeed()
        }
    );
    assert_eq!(answer["structuredContent"]["delivered"], "steered");
    let effective = client.read_subagent(leaf).await;
    assert_eq!(
        (
            &before["inactivity_timeout_seconds"],
            &effective["inactivity_timeout_seconds"]
        ),
        (&json!(750), &json!(1200))
    );
    parent.hosted.server.shutdown().await.unwrap();
}
