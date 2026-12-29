//! Copilot Turns: a delivered Prompt streaming an agent Message into the Transcript, the Turn
//! settling, and what happens to it when Copilot reports an error or its harness process dies.

use std::sync::Arc;

use crate::copilot_integration::support::{
    COPILOT_MODELS, ScriptedCopilot, agent_messages, cold_switch_refusing_arm, connect,
    connect_arm, conversation_fixture, create_session_arm, modelless_current_model_arm, models_arm,
    permission_decision_arm, resumable_conversation_fixture, send_arm, session_models_arm,
    session_where, settled_session, settled_session_on, signed_in_arm, switch_model_arm,
    titling_turned_off,
};
use serde_json::Value;
use shaman::{
    protocol::{
        Activity, ActivityStatus, AdmitPromptRequest, AgentSelection, Cost, CostBasis,
        CreateSessionRequest, InitialPrompt, MessageStatus, ModelId, ModelOptionChoiceId,
        ModelOptionId, ModelOptionSelection, ModelOptionValue, NativeMeter, PromptDelivery,
        PromptId, PromptStatus, ProviderId, SessionSnapshot, TurnStatus, Usage,
    },
    provider::CopilotRuntime,
    server::{self, ServerConfig},
};

/// Two Turns whose native per-call usage has no Turn identity of its own. The first carries two
/// calls under a priced Model; the second carries one call under a Model Copilot did not publish
/// prices for. `sends` belongs to the fixture process, so the same `session.send` arm can play the
/// two distinct stretches in order.
const METERED_TURNS: &str = r#"      sends=$(( ${sends:-0} + 1 ))
      if [ "$sends" -eq 1 ]; then
        event u1 assistant.usage '{"model":"claude-fixture","inputTokens":1000,"cacheReadTokens":100,"cacheWriteTokens":50,"cacheTtlSeconds":3600,"outputTokens":200,"reasoningTokens":50,"cost":1.5,"maxPromptTokens":128000,"maxOutputTokens":32000}'
        event u2 assistant.usage '{"model":"claude-fixture","inputTokens":500,"cacheReadTokens":50,"cacheWriteTokens":0,"outputTokens":100,"reasoningTokens":0,"cost":0.5}'
        event u_sparse assistant.usage '{"model":"unpriced-fixture","inputTokens":0,"cacheReadTokens":0,"cacheWriteTokens":0,"outputTokens":0,"reasoningTokens":0}'
        event m1 assistant.message '{"messageId":"m1","content":"First answer"}'
        event i1 session.idle '{}'
      else
        event u4 assistant.usage '{"model":"unpriced-fixture","inputTokens":100,"outputTokens":20,"cost":0.25,"maxPromptTokens":100000,"maxOutputTokens":20000}'
        event m2 assistant.message '{"messageId":"m2","content":"Second answer"}'
        event i2 session.idle '{}'
      fi
"#;

const USAGE_WITH_UNPRICED_CACHE: &str = r#"      event u1 assistant.usage '{"model":"incomplete-cache-fixture","inputTokens":1000,"cacheReadTokens":100,"outputTokens":200,"cost":1}'
      event m1 assistant.message '{"messageId":"m1","content":"Answer"}'
      event i1 session.idle '{}'
"#;

/// One agent Message arriving as Copilot produces it, then the loop going idle.
const STREAMED_MESSAGE: &str = r#"      event e1 assistant.message_start '{"messageId":"m1"}'
      event e2 assistant.message_delta '{"messageId":"m1","deltaContent":"Hello"}'
      event e3 assistant.message_delta '{"messageId":"m1","deltaContent":" from Copilot"}'
      event e4 assistant.message '{"messageId":"m1","content":"Hello from Copilot"}'
      event e5 session.idle '{}'
"#;

const AUTO_MODEL_MESSAGE: &str = r#"      event r1 session.auto_mode_resolved '{"chosenModel":"claude-fixture"}'
      event m1 assistant.message_start '{"messageId":"m1"}'
      event d1 assistant.message_delta '{"messageId":"m1","deltaContent":"Hello"}'
      event m2 assistant.message '{"messageId":"m1","content":"Hello","model":"claude-fixture"}'
      event u1 assistant.usage '{"model":"claude-fixture","isAuto":true,"inputTokens":10,"outputTokens":2}'
      event i1 session.idle '{}'
"#;

const AUTO_MODEL_CALLS: &str = r#"      event r1 session.auto_mode_resolved '{"chosenModel":"claude-fixture"}'
      event u1 assistant.usage '{"apiCallId":"c1","model":"claude-fixture","isAuto":true,"inputTokens":10,"outputTokens":2}'
      event u2 assistant.usage '{"apiCallId":"c2","model":"other-fixture","isAuto":true,"inputTokens":10,"outputTokens":2}'
      event m1 assistant.message '{"messageId":"m1","apiCallId":"c3","content":"Done","model":"other-fixture"}'
      event u3 assistant.usage '{"apiCallId":"c3","model":"other-fixture","inputTokens":10,"outputTokens":2}'
      event i1 session.idle '{}'
"#;

const AUTO_CORRELATED_MESSAGES: &str = r#"      event u1 assistant.usage '{"apiCallId":"c1","model":"claude-fixture","isAuto":true,"inputTokens":1}'
      event u2 assistant.usage '{"apiCallId":"c2","model":"other-fixture","isAuto":true,"inputTokens":1}'
      event m1 assistant.message '{"messageId":"m1","apiCallId":"c1","content":"First"}'
      event m2 assistant.message '{"messageId":"m2","apiCallId":"c3","content":"Second"}'
      event u3 assistant.usage '{"apiCallId":"c3","model":"third-fixture","isAuto":true,"inputTokens":1}'
      event m3 assistant.message '{"messageId":"m3","content":"Unattributed"}'
      event u4 assistant.usage '{"apiCallId":"c4","model":"fourth-fixture","isAuto":true,"inputTokens":1}'
      event i1 session.idle '{}'
"#;

const AUTO_LIVE_MODELS: &str = r#"      event r1 session.auto_mode_resolved '{"chosenModel":"claude-fixture"}'
      event c1 model.call_start '{"turnId":"t1","model":"claude-fixture"}'
      event m1 assistant.message_start '{"messageId":"m1"}'
      event d1 assistant.message_delta '{"messageId":"m1","deltaContent":"running"}'
      (
        wait_for "$COPILOT_FIXTURE_RELEASE"
        event f1 model.call_finished '{"turnId":"t1","dispatchDurationMs":10,"editClassifierVersion":1,"outcome":"success"}'
        event e1 assistant.turn_end '{"turnId":"t1"}'
        event s2 assistant.turn_start '{"turnId":"t2"}'
        event d2 assistant.message_delta '{"messageId":"m1","deltaContent":" waiting"}'
        wait_for "$COPILOT_FIXTURE_RELEASE-next"
        event c2 model.call_start '{"turnId":"t2","model":"other-fixture"}'
        event d3 assistant.message_delta '{"messageId":"m1","deltaContent":" next"}'
        wait_for "$COPILOT_FIXTURE_RELEASE-finish"
        event f2 model.call_finished '{"turnId":"t2","dispatchDurationMs":10,"editClassifierVersion":1,"outcome":"success"}'
        event m2 assistant.message '{"messageId":"m1","content":"running waiting next","model":"other-fixture"}'
        event i1 session.idle '{}'
      ) &
"#;

const AUTO_FUSION_LIVE_MODELS: &str = r#"      event r1 session.auto_mode_resolved '{"chosenModel":"claude-fixture"}'
      event p1 assistant.fusion_phase_started '{"fusionId":"r","phaseId":"p1","phaseKind":"primary","role":"solver","conversationScope":"root","pattern":"single","model":"claude-fixture"}'
      event m1 assistant.message_start '{"messageId":"m1"}'
      event d1 assistant.message_delta '{"messageId":"m1","deltaContent":"running"}'
      (
        wait_for "$COPILOT_FIXTURE_RELEASE"
        event u1 assistant.usage '{"apiCallId":"c1","model":"claude-fixture","isAuto":true,"inputTokens":1}'
        event d2 assistant.message_delta '{"messageId":"m1","deltaContent":" waiting"}'
        wait_for "$COPILOT_FIXTURE_RELEASE-tool"
        event t1 tool.execution_start '{"toolCallId":"tool","toolName":"custom","arguments":{}}'
        event d3 assistant.message_delta '{"messageId":"m1","deltaContent":" tool"}'
        wait_for "$COPILOT_FIXTURE_RELEASE-next"
        event t2 tool.execution_complete '{"toolCallId":"tool","success":true,"result":{"content":"ok"}}'
        event c2 model.call_start '{"turnId":"t2","model":"other-fixture"}'
        event d4 assistant.message_delta '{"messageId":"m1","deltaContent":" next"}'
        wait_for "$COPILOT_FIXTURE_RELEASE-finish"
        event f2 model.call_finished '{"turnId":"t2","dispatchDurationMs":10,"editClassifierVersion":1,"outcome":"success"}'
        event m2 assistant.message '{"messageId":"m1","content":"running waiting tool next","model":"other-fixture"}'
        event i1 session.idle '{}'
      ) &
"#;

const AUTO_SUBAGENT: &str = r#"      agent_event s1 agent-1 subagent.started '{"toolCallId":"t-spawn","agentName":"researcher","agentDisplayName":"Researcher","agentDescription":"Scout"}'
      agent_event r1 agent-1 session.auto_mode_resolved '{"chosenModel":"claude-fixture"}'
      agent_event u1 agent-1 assistant.usage '{"apiCallId":"child-call","model":"claude-fixture","isAuto":true,"inputTokens":1}'
      agent_event m1 agent-1 assistant.message '{"messageId":"child-message","apiCallId":"child-call","content":"Child answer"}'
      agent_event s2 agent-1 subagent.completed '{"toolCallId":"t-spawn","agentName":"researcher","agentDisplayName":"Researcher"}'
      event m2 assistant.message '{"messageId":"parent-message","content":"Parent answer"}'
      event i1 session.idle '{}'
"#;

const AUTO_FUSION_LATE_USAGE: &str = r#"      event e1 session.fusion_resolved '{"contractVersion":1,"fusionId":"r","turnId":"r:turn","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","primaryModel":"solver","fallbackModel":"fallback","followUpModel":"solver"}'
      event e2 assistant.message '{"messageId":"m1","apiCallId":"c1","content":"Attempt","fusion":{"fusionId":"r","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","phaseId":"r:primary","phaseKind":"primary","role":"solver"}}'
      event e3 assistant.usage '{"apiCallId":"c2","model":"repair-model","isAuto":true,"inputTokens":1}'
      event e4 assistant.message '{"messageId":"m2","apiCallId":"c2","content":"Repair","fusion":{"fusionId":"r","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","phaseId":"r:repair","phaseKind":"repair","role":"solver"}}'
      event e5 session.fusion_commit_started '{"fusionId":"r","commitId":"r:commit","sourcePhaseId":"r:repair","sourceModel":"repair-model","kind":"text"}'
      event e6 assistant.usage '{"apiCallId":"c1","model":"solver-model","isAuto":true,"inputTokens":1}'
      event e7 assistant.message '{"messageId":"m2","apiCallId":"c2","content":"Repair","fusion":{"fusionId":"r","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","phaseId":"r:repair","phaseKind":"repair","role":"solver","commitId":"r:commit"}}'
      event e8 session.idle '{}'
"#;

const AUTO_FUSION_COMMITTED_AUTHOR_AND_FAILURE: &str = r#"      event e1 session.fusion_resolved '{"contractVersion":1,"fusionId":"r","turnId":"r:turn","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","primaryModel":"solver","fallbackModel":"fallback","followUpModel":"solver"}'
      event e2 model.call_start '{"turnId":"t1","model":"failed-model"}'
      event e3 model.call_failure '{"source":"top_level","model":"failed-model","apiCallId":"failed","isAuto":true}'
      event e4 model.call_finished '{"turnId":"t1","dispatchDurationMs":10,"editClassifierVersion":1,"outcome":"error"}'
      event e5 assistant.usage '{"apiCallId":"failed","model":"failed-model","isAuto":true,"inputTokens":1}'
      event e6 assistant.message '{"messageId":"m1","apiCallId":"answer","content":"Answer","fusion":{"fusionId":"r","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","phaseId":"r:primary","phaseKind":"primary","role":"solver"}}'
      event e7 assistant.message '{"messageId":"m1","content":"Answer","fusion":{"fusionId":"r","syntheticModel":"hydrafusion","policy":"standard","pattern":"cascade","phaseId":"r:primary","phaseKind":"primary","role":"solver","commitId":"r:commit","sourceModel":"author-model"}}'
      event e8 assistant.usage '{"apiCallId":"answer","model":"call-model","isAuto":true,"inputTokens":1}'
      event e9 session.idle '{}'
"#;

const AUTO_WITH_FIXED_CALLS: &str = r#"      event e1 assistant.usage '{"apiCallId":"c1","model":"fixed-model","isAuto":false,"inputTokens":1}'
      event e2 assistant.message '{"messageId":"m1","apiCallId":"c1","model":"fixed-model","content":"First"}'
      event e3 assistant.message '{"messageId":"m2","apiCallId":"c2","model":"fixed-model","content":"Second"}'
      event e4 assistant.usage '{"apiCallId":"c2","model":"fixed-model","isAuto":false,"inputTokens":1}'
      event e5 assistant.usage '{"model":"fixed-model","isAuto":false,"inputTokens":1}'
      event e6 assistant.message '{"messageId":"m3","model":"fixed-model","content":"Third"}'
      event e7 model.call_start '{"turnId":"t4","model":"fixed-model"}'
      event e8 assistant.message '{"messageId":"m4","model":"fixed-model","content":"Fourth"}'
      event e9 assistant.usage '{"model":"fixed-model","isAuto":false,"inputTokens":1}'
      event e10 session.idle '{}'
"#;

fn selection(model: &str, effort: &str, tier: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("copilot"),
        model: ModelId::new(model),
        options: vec![
            ModelOptionSelection {
                id: ModelOptionId::new("reasoning_effort"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new(effort),
                },
            },
            ModelOptionSelection {
                id: ModelOptionId::new("context_tier"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new(tier),
                },
            },
        ],
    }
}

async fn auto_snapshots(
    timeline: &str,
    channel: &'static str,
) -> (SessionSnapshot, Option<SessionSnapshot>) {
    let copilot = conversation_fixture(timeline);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let titling = titling_turned_off();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), channel)
            .expect("configure server")
            .with_config_dir(titling.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), channel).await;
    client.list_models().await.expect("discover Copilot Models");

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new("copilot"),
                model: ModelId::new("auto"),
                options: Vec::new(),
            }),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Say hello".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session on Auto");
    let settled = settled_session(&client, created.session.id, 0).await;
    let child_id = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Subagent { session_id, .. } => Some(*session_id),
            _ => None,
        });
    let child = if let Some(id) = child_id {
        Some(settled_session(&client, id, 0).await)
    } else {
        None
    };
    drop(client);
    server.shutdown().await.expect("shut the server down");
    (settled, child)
}

async fn auto_snapshot(timeline: &str, channel: &'static str) -> SessionSnapshot {
    auto_snapshots(timeline, channel).await.0
}

#[tokio::test]
async fn copilot_auto_message_records_the_reported_model_without_changing_the_selection() {
    let settled = auto_snapshot(AUTO_MODEL_MESSAGE, "copilot-auto-message-model").await;
    let messages = agent_messages(&settled);
    let [message] = messages.as_slice() else {
        panic!("one Agent Message was expected: {messages:?}");
    };

    assert_eq!(
        serde_json::to_value(message).expect("serialize Message")["model"],
        serde_json::json!({
            "provider": "copilot",
            "selected": "auto",
            "actual": "claude-fixture"
        }),
        "the Message keeps the concrete Model Copilot reported"
    );
    assert_eq!(
        settled
            .session
            .agent_selection
            .as_ref()
            .expect("Agent Selection")
            .model
            .as_str(),
        "auto",
        "attribution never changes what the user selected"
    );
}

#[tokio::test]
async fn copilot_auto_child_model_reports_do_not_replace_agent_selections() {
    let (parent, child) = auto_snapshots(AUTO_SUBAGENT, "copilot-auto-child-selection").await;
    let child = child.expect("the native Subagent has a Session");
    assert_eq!(
        parent
            .session
            .agent_selection
            .as_ref()
            .map(|selection| selection.model.as_str()),
        Some("auto")
    );
    assert!(
        child.session.agent_selection.is_none(),
        "a native Subagent's Session does not acquire a user selection"
    );
    assert_eq!(
        child.turns[0]
            .agent
            .as_ref()
            .map(|agent| agent.selection.model.as_str()),
        Some("claude-fixture"),
        "the child Turn retains its confirmed Model for cost estimation"
    );
    let messages = agent_messages(&child);
    let [message] = messages.as_slice() else {
        panic!("one child Agent Message was expected: {messages:?}");
    };
    assert_eq!(
        message.model.as_ref().map(|model| model.actual.as_str()),
        Some("claude-fixture")
    );
}

#[tokio::test]
async fn copilot_auto_correlates_messages_only_with_their_own_model_calls() {
    let settled = auto_snapshot(AUTO_CORRELATED_MESSAGES, "copilot-auto-correlation").await;
    let messages = agent_messages(&settled);
    let models = messages
        .iter()
        .map(|message| message.model.as_ref().map(|model| model.actual.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        models,
        [Some("claude-fixture"), Some("third-fixture"), None],
        "call IDs associate Usage before or after a Message; unrelated calls never do"
    );
}

#[tokio::test]
async fn copilot_auto_attributes_late_usage_to_a_superseded_fusion_message() {
    let settled = auto_snapshot(AUTO_FUSION_LATE_USAGE, "copilot-auto-fusion").await;
    let messages = agent_messages(&settled);
    assert_eq!(messages.len(), 2, "the committed twin is not duplicated");
    assert_eq!(messages[0].content, "Attempt");
    assert_eq!(messages[0].status, MessageStatus::Superseded);
    assert_eq!(
        messages[0]
            .model
            .as_ref()
            .map(|model| model.actual.as_str()),
        Some("solver-model"),
        "late call evidence still reaches the superseded Message"
    );
    assert_eq!(messages[1].content, "Repair");
    assert_eq!(
        messages[1]
            .model
            .as_ref()
            .map(|model| model.actual.as_str()),
        Some("repair-model")
    );
    let calls = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::ModelCalls { calls, .. } => Some(calls),
            _ => None,
        })
        .expect("actual calls are recorded independently of the Route's plan");
    assert_eq!(
        calls
            .iter()
            .map(|call| call.actual.as_str())
            .collect::<Vec<_>>(),
        ["repair-model", "solver-model"]
    );
    assert!(
        settled
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Route { .. }))
    );
}

#[tokio::test]
async fn copilot_auto_keeps_a_committed_author_and_records_a_failed_call_once() {
    let settled = auto_snapshot(
        AUTO_FUSION_COMMITTED_AUTHOR_AND_FAILURE,
        "copilot-auto-committed-author",
    )
    .await;
    let messages = agent_messages(&settled);
    let [message] = messages.as_slice() else {
        panic!("one staged Agent Message was expected: {messages:?}");
    };
    assert_eq!(
        message.model.as_ref().map(|model| model.actual.as_str()),
        Some("author-model")
    );
    let calls = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::ModelCalls { calls, .. } => Some(calls),
            _ => None,
        })
        .expect("reported calls");
    assert_eq!(
        calls
            .iter()
            .map(|call| call.actual.as_str())
            .collect::<Vec<_>>(),
        ["failed-model", "call-model"]
    );
}

#[tokio::test]
async fn copilot_auto_does_not_label_calls_explicitly_reported_as_fixed() {
    let settled = auto_snapshot(AUTO_WITH_FIXED_CALLS, "copilot-auto-fixed-calls").await;
    let messages = agent_messages(&settled);
    assert_eq!(messages.len(), 4);
    assert!(messages.iter().all(|message| message.model.is_none()));
    let calls = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::ModelCalls { calls, .. } => Some(calls),
            _ => None,
        })
        .expect("fixed calls still belong to the routed Turn");
    assert_eq!(
        calls
            .iter()
            .map(|call| call.actual.as_str())
            .collect::<Vec<_>>(),
        ["fixed-model"; 4]
    );
}

async fn assert_live_models(timeline: &str, channel: &'static str, tool_gate: bool) {
    let copilot = conversation_fixture(timeline);
    let state = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let titling = titling_turned_off();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), channel)
            .expect("configure server")
            .with_config_dir(titling.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state.path(), channel).await;
    client.list_models().await.expect("discover Copilot Models");
    let id = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new("copilot"),
                model: ModelId::new("auto"),
                options: Vec::new(),
            }),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Work in stages".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session on Auto")
        .session
        .id;
    let mut feed = client
        .subscribe_session(id)
        .await
        .expect("subscribe to Session");
    let wait_for_text = |snapshot: &SessionSnapshot, text: &str| {
        agent_messages(snapshot)
            .iter()
            .any(|message| message.content.contains(text))
    };
    let first = session_where(&client, &mut feed, id, "the first call is running", |s| {
        wait_for_text(s, "running")
    })
    .await;
    copilot.release();
    let between = session_where(&client, &mut feed, id, "the first call ended", |s| {
        wait_for_text(s, "waiting")
    })
    .await;
    if tool_gate {
        copilot.release_gate("tool");
        let tool = session_where(&client, &mut feed, id, "the tool is running", |s| {
            wait_for_text(s, "tool")
        })
        .await;
        assert_eq!(
            tool.current_model
                .as_ref()
                .map(|current| current.model.actual.as_str()),
            Some("claude-fixture"),
            "nothing contradicts the phase's Model while its tool runs"
        );
    }
    copilot.release_gate("next");
    let second = session_where(&client, &mut feed, id, "the second call is running", |s| {
        wait_for_text(s, "next")
    })
    .await;
    copilot.release_gate("finish");
    let settled = settled_session(&client, id, 0).await;

    drop(feed);
    drop(client);
    server.shutdown().await.expect("shut the server down");
    assert_eq!(
        first
            .current_model
            .as_ref()
            .map(|current| current.model.actual.as_str()),
        Some("claude-fixture"),
        "the live Model is based on the current dispatch or Fusion phase"
    );
    assert_eq!(
        between
            .current_model
            .as_ref()
            .map(|current| current.model.actual.as_str()),
        Some("claude-fixture"),
        "the Model stands between dispatches until one contradicts it"
    );
    assert_eq!(
        second
            .current_model
            .as_ref()
            .map(|current| current.model.actual.as_str()),
        Some("other-fixture"),
        "a later dispatch replaces the current Model"
    );
    assert!(settled.current_model.is_none());
}

#[tokio::test]
async fn copilot_auto_current_model_tracks_dispatches_and_holds_between_them() {
    assert_live_models(AUTO_LIVE_MODELS, "copilot-auto-live-model", false).await;
}

#[tokio::test]
async fn copilot_auto_fusion_phase_holds_its_model_after_usage_and_during_tools() {
    assert_live_models(
        AUTO_FUSION_LIVE_MODELS,
        "copilot-auto-fusion-live-model",
        true,
    )
    .await;
}

#[tokio::test]
async fn copilot_auto_records_each_reported_model_call_and_restores_it() {
    let copilot = conversation_fixture(AUTO_MODEL_CALLS);
    let state = tempfile::tempdir().expect("create isolated state directory");
    let data = tempfile::tempdir().expect("create isolated data directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let titling = titling_turned_off();
    let host = async || {
        let server = crate::support::enabled_server::spawn_with_provider(
            ServerConfig::new(state.path(), "copilot-auto-calls")
                .expect("configure server")
                .with_data_dir(data.path())
                .with_config_dir(titling.path()),
            Arc::new(CopilotRuntime::new(copilot.executable())),
        )
        .await
        .expect("spawn server");
        let client = crate::copilot_integration::support::connect_in(
            shaman::managed_client::ManagedClientConfig::new(state.path(), "copilot-auto-calls")
                .expect("configure client")
                .with_data_dir(data.path()),
        )
        .await;
        (server, client)
    };

    let (server, client) = host().await;
    client.list_models().await.expect("discover Copilot Models");
    let id = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new("copilot"),
                model: ModelId::new("auto"),
                options: Vec::new(),
            }),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Do the work".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session on Auto")
        .session
        .id;
    let settled = settled_session(&client, id, 0).await;
    let activities = serde_json::to_value(&settled.activities).expect("serialize Activities");
    let groups = activities
        .as_array()
        .expect("Activities array")
        .iter()
        .filter(|activity| activity["kind"] == "model_calls")
        .collect::<Vec<_>>();
    let [group] = groups.as_slice() else {
        panic!("one Model Calls Activity was expected: {activities}");
    };
    assert_eq!(
        group["calls"],
        serde_json::json!([
            {"provider":"copilot","selected":"auto","actual":"claude-fixture"},
            {"provider":"copilot","selected":"auto","actual":"other-fixture"},
            {"provider":"copilot","selected":"auto","actual":"other-fixture"}
        ]),
        "each reported call is recorded in order, even when Models repeat"
    );
    assert_eq!(
        group["turn_id"],
        serde_json::to_value(settled.turns[0].id).unwrap()
    );
    assert_eq!(
        settled.turns[0].usage.as_ref().unwrap().fresh_input_tokens,
        Some(30),
        "call attribution leaves Usage accounting intact"
    );

    drop(client);
    server.shutdown().await.expect("stop the original server");
    copilot.wait_for_exit().await;
    let (server, client) = host().await;
    let restored = client
        .read_session(id)
        .await
        .expect("read restored Session");
    assert_eq!(restored.messages, settled.messages);
    assert_eq!(restored.activities, settled.activities);
    assert_eq!(restored.transcript, settled.transcript);
    drop(client);
    server
        .shutdown()
        .await
        .expect("stop the replacement server");
}

#[tokio::test]
async fn copilot_per_call_usage_is_bracketed_into_turns_with_reported_catalog_cost() {
    let copilot = conversation_fixture(METERED_TURNS);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-metered-turns").expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-metered-turns").await;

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
                text: "Measure two Turns".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");
    let mut feed = client
        .subscribe_session(created.session.id)
        .await
        .expect("subscribe to Session SSE");
    let first = settled_session_on(&client, &mut feed, created.session.id, 0).await;

    assert_eq!(
        first.turns[0].usage,
        Some(Usage {
            fresh_input_tokens: Some(1_300),
            cache_read_tokens: Some(150),
            cache_write_tokens: Some(50),
            output_tokens: Some(250),
            reasoning_tokens: Some(50),
            native_meter: NativeMeter::from_units(2.0),
        }),
        "both calls are summed into the first Turn with disjoint token parts"
    );
    assert_eq!(
        first.session.context_fill, None,
        "Usage is never a context fallback"
    );
    assert_eq!(first.turns[0].cost, Cost::from_usd(0.05325));
    assert_eq!(first.turns[0].cost_basis, Some(CostBasis::Reported));
    assert!(
        first.turns[0]
            .cost_details
            .as_ref()
            .is_some_and(|details| details.is_partial),
        "the known subtotal remains visible when another call has no published price"
    );
    assert_eq!(
        serde_json::to_value(first.turns[0].usage.as_ref().expect("first Turn Usage"))
            .expect("serialize Usage")["native_meter"],
        serde_json::json!(2.0),
        "fractional per-call premium-request cost is retained as the Turn's native meter"
    );

    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Measure another Turn".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("admit second Prompt");
    let second = settled_session_on(&client, &mut feed, created.session.id, 1).await;

    assert_eq!(
        second.turns[1].usage,
        Some(Usage {
            fresh_input_tokens: Some(100),
            cache_read_tokens: None,
            cache_write_tokens: None,
            output_tokens: Some(20),
            reasoning_tokens: None,
            native_meter: NativeMeter::from_units(0.25),
        }),
        "the second Turn starts its own token accumulator"
    );
    assert_eq!(
        serde_json::to_value(second.turns[1].usage.as_ref().expect("second Turn Usage"))
            .expect("serialize Usage")["native_meter"],
        serde_json::json!(0.25),
    );
    assert_eq!(second.turns[1].cost, None, "unknown pricing stays absent");
    assert_eq!(second.turns[1].cost_basis, None);
    assert_eq!(
        second.turns[0].usage, first.turns[0].usage,
        "later per-call events do not bleed into a settled Turn"
    );

    drop(feed);
    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn copilot_cost_is_absent_when_an_applicable_cache_price_is_not_published() {
    let copilot = conversation_fixture(USAGE_WITH_UNPRICED_CACHE);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-incomplete-cache-price")
            .expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-incomplete-cache-price").await;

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
                text: "Use the cache".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");
    let settled = settled_session(&client, created.session.id, 0).await;

    assert_eq!(settled.turns[0].cost, None);
    assert_eq!(settled.turns[0].cost_basis, None);
    assert_eq!(
        settled.turns[0]
            .usage
            .as_ref()
            .and_then(|usage| usage.cache_read_tokens),
        Some(100),
        "usage remains available even though its cache component cannot be priced"
    );

    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn a_prompt_streams_a_copilot_message_into_the_transcript_and_settles_the_turn() {
    let copilot = conversation_fixture(STREAMED_MESSAGE);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-streaming-turn").expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-streaming-turn").await;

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
                text: "Say hello".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session without waiting for Copilot startup");

    let settled = settled_session(&client, created.session.id, 0).await;

    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    assert_eq!(settled.prompts[0].status, PromptStatus::Delivered);
    assert!(
        settled.activities.is_empty(),
        "a Turn that ran cleanly leaves no Error Activity: {:?}",
        settled.activities
    );
    let agent = agent_messages(&settled);
    let [message] = agent.as_slice() else {
        panic!(
            "the Turn produced one agent Message, got {:?}",
            settled.messages
        );
    };
    assert_eq!(message.status, MessageStatus::Completed);
    assert_eq!(message.content, "Hello from Copilot");
    assert_eq!(
        settled.session.agent_selection,
        Some(selection("claude-fixture", "high", "default")),
        "the Session runs under the Agent Selection Copilot resolved for it"
    );

    let created_request = copilot.wait_for_request("session.create").await;
    let parameters = &created_request["params"];
    assert!(
        parameters["sessionId"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "Shaman generates the Copilot Session identifier before creation: {parameters}"
    );
    assert_eq!(parameters["events"]["streaming"], Value::Bool(true));
    assert_eq!(
        parameters["permissions"]["request"],
        Value::Bool(true),
        "Shaman installs the permission handler before opening the native Session"
    );
    assert_eq!(
        parameters["workingDirectory"].as_str(),
        shaman::paths::canonical(workspace.path())
            .expect("canonicalize Workspace")
            .to_str(),
        "the Copilot Session works in the Shaman Session's Workspace"
    );
    assert_eq!(
        copilot
            .methods()
            .into_iter()
            // Once its Turn settles the Session's context is read, whenever that is.
            .filter(|method| {
                method.starts_with("session.") && method != "session.metadata.getContextAttribution"
            })
            .collect::<Vec<_>>(),
        [
            "session.create",
            "session.permissions.setMode",
            "session.model.getCurrent",
            "session.send"
        ],
        "a Session already on Copilot's Model needs no Model switch"
    );

    server.shutdown().await.expect("shut the server down");
    copilot.wait_for_exit().await;
}

#[tokio::test]
async fn a_turn_selected_under_another_model_switches_copilot_onto_it_first() {
    let copilot = conversation_fixture(STREAMED_MESSAGE);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let titling = titling_turned_off();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-model-switch")
            .expect("configure server")
            .with_config_dir(titling.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-model-switch").await;
    // The Agent Selection is normalized against the catalog, so discover it before naming one.
    client.list_models().await.expect("discover Copilot Models");

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection("claude-fixture", "low", "long_context")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Think less, read more".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session under a chosen Agent Selection");

    let settled = settled_session(&client, created.session.id, 0).await;
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);

    let switched = copilot.wait_for_request("session.model.switchTo").await;
    assert_eq!(switched["params"]["modelId"], "claude-fixture");
    assert_eq!(switched["params"]["reasoningEffort"], "low");
    assert_eq!(switched["params"]["contextTier"], "long_context");
    assert_eq!(
        copilot
            .methods()
            .into_iter()
            // Once its Turn settles the Session's context is read, whenever that is.
            .filter(|method| {
                method.starts_with("session.") && method != "session.metadata.getContextAttribution"
            })
            .collect::<Vec<_>>(),
        [
            "session.create",
            "session.permissions.setMode",
            "session.model.getCurrent",
            "session.model.list",
            "session.model.switchTo",
            "session.send"
        ],
        "the Model switch precedes the Prompt so the Turn runs under the chosen Selection, and \
         the Session's own Models are listed before it so the CLI judges the switch against them"
    );

    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn a_switch_naming_a_reasoning_effort_is_made_only_after_the_sessions_models_are_listed() {
    // CLI 1.0.88 judges a switch's reasoning effort against the catalog it has resolved for the
    // Session, and resolves that catalog only when asked for it: switched cold, it refuses every
    // effort, `none` on a Model that lists it included, so a spawn choosing one failed at once
    // (docs/validation/copilot-cold-switch-effort.md).
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}{}{}{}{}{}{}",
        connect_arm(),
        signed_in_arm(),
        models_arm(COPILOT_MODELS),
        create_session_arm(),
        modelless_current_model_arm(),
        session_models_arm(),
        cold_switch_refusing_arm(),
        permission_decision_arm(),
        send_arm(STREAMED_MESSAGE),
    ));
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let titling = titling_turned_off();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-cold-switch")
            .expect("configure server")
            .with_config_dir(titling.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-cold-switch").await;
    client.list_models().await.expect("discover Copilot Models");

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection("claude-fixture", "low", "default")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Think less, read more".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session under a chosen reasoning effort");

    let settled = settled_session(&client, created.session.id, 0).await;
    assert_eq!(
        settled.turns[0].status,
        TurnStatus::Completed,
        "the switch is accepted, so the Turn runs: {:?}",
        settled
            .activities
            .iter()
            .filter_map(|activity| match activity {
                Activity::Error { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
    );
    let switched = copilot.wait_for_request("session.model.switchTo").await;
    assert_eq!(switched["params"]["reasoningEffort"], "low");
    assert_eq!(
        copilot
            .methods()
            .into_iter()
            .filter(|method| method.starts_with("session.model."))
            .collect::<Vec<_>>(),
        [
            "session.model.getCurrent",
            "session.model.list",
            "session.model.switchTo",
        ],
        "the Session's own Models are listed once, before the one switch"
    );

    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn a_session_whose_cli_reports_no_active_model_runs_under_the_selected_one() {
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}{}{}{}{}{}{}",
        connect_arm(),
        signed_in_arm(),
        models_arm(COPILOT_MODELS),
        create_session_arm(),
        modelless_current_model_arm(),
        session_models_arm(),
        switch_model_arm(),
        permission_decision_arm(),
        send_arm(STREAMED_MESSAGE),
    ));
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let titling = titling_turned_off();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-modelless-startup")
            .expect("configure server")
            .with_config_dir(titling.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-modelless-startup").await;
    // The Agent Selection is normalized against the catalog, so discover it before naming one.
    client.list_models().await.expect("discover Copilot Models");

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection("claude-fixture", "low", "long_context")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Say hello".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session under a chosen Agent Selection");

    let settled = settled_session(&client, created.session.id, 0).await;
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);

    let switched = copilot.wait_for_request("session.model.switchTo").await;
    assert_eq!(
        switched["params"]["modelId"], "claude-fixture",
        "with nothing in force, the first Turn switches Copilot onto its Selection"
    );

    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn a_modelless_session_with_no_chosen_selection_runs_under_the_catalog_default() {
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}{}{}{}{}{}{}",
        connect_arm(),
        signed_in_arm(),
        models_arm(COPILOT_MODELS),
        create_session_arm(),
        modelless_current_model_arm(),
        session_models_arm(),
        switch_model_arm(),
        permission_decision_arm(),
        send_arm(STREAMED_MESSAGE),
    ));
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-modelless-default").expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-modelless-default").await;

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
                text: "Say hello".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session without choosing an Agent Selection");

    let settled = settled_session(&client, created.session.id, 0).await;
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    assert_eq!(
        settled
            .session
            .agent_selection
            .as_ref()
            .map(|selection| selection.model.as_str()),
        Some("auto"),
        "with nothing in force and nothing chosen, the Session settles on the catalog default"
    );

    let switched = copilot.wait_for_request("session.model.switchTo").await;
    assert_eq!(
        switched["params"]["modelId"], "auto",
        "the first Turn puts the catalog default in force"
    );

    server.shutdown().await.expect("shut the server down");
}

/// Copilot reports a remote error part-way through the Turn.
const REMOTE_ERROR: &str = r#"      event e1 assistant.message_start '{"messageId":"m1"}'
      event e2 assistant.message_delta '{"messageId":"m1","deltaContent":"Working"}'
      event e3 session.error '{"errorType":"rate_limit","errorCode":"user_weekly_rate_limited","message":"You have exhausted this week of premium requests."}'
      event e4 session.idle '{}'
"#;

#[tokio::test]
async fn a_copilot_error_settles_the_turn_as_failed_with_a_concise_reason() {
    let copilot = conversation_fixture(REMOTE_ERROR);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-remote-error").expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-remote-error").await;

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
                text: "Spend the quota".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");

    let settled = settled_session(&client, created.session.id, 0).await;

    assert_eq!(settled.turns[0].status, TurnStatus::Failed);
    let [Activity::Error { text, .. }] = settled.activities.as_slice() else {
        panic!(
            "a Copilot error settles the Turn with an Error Activity, got {:?}",
            settled.activities
        );
    };
    assert_eq!(
        text, "Copilot rate limit error: You have exhausted this week of premium requests.",
        "the failure names the category Copilot typed it as"
    );
    assert!(!text.contains('\n'));
    assert_eq!(
        agent_messages(&settled)[0].content,
        "Working",
        "what Copilot did stream before failing stays in the Transcript"
    );

    server.shutdown().await.expect("shut the server down");
}

/// A harness that dies part-way through its first Turn and serves the next Prompt normally.
const CRASH_MID_TURN: &str = r#"      if [ "$attempt" -gt 1 ]; then
        event e1 assistant.message '{"messageId":"m2","content":"Back again"}'
        event e2 session.idle '{}'
      else
        event e1 assistant.message_start '{"messageId":"m1"}'
        event e2 assistant.message_delta '{"messageId":"m1","deltaContent":"Half a"}'
        event e3 tool.execution_start '{"toolCallId":"t1","toolName":"bash","arguments":{"command":"cargo build"}}'
        exit 9
      fi
"#;

#[tokio::test]
async fn a_harness_crash_mid_turn_loses_the_session_and_the_next_prompt_resumes_it() {
    // The replacement process is asked to resume rather than create, because the Session it lost
    // has Resume State by the time the crash takes it.
    let copilot = resumable_conversation_fixture(CRASH_MID_TURN);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-harness-crash-mid-turn")
            .expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-harness-crash-mid-turn").await;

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
                text: "Start something the harness will not finish".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");

    let lost = settled_session(&client, created.session.id, 0).await;
    assert_eq!(lost.turns[0].status, TurnStatus::Failed);
    let [
        Activity::Command { status, .. },
        Activity::Error { text, .. },
    ] = lost.activities.as_slice()
    else {
        panic!(
            "a lost harness settles the Turn's command and adds an Error Activity, got {:?}",
            lost.activities
        );
    };
    assert_eq!(
        *status,
        ActivityStatus::Failed,
        "a command still running when a crash fails its Turn settles failed, not interrupted"
    );
    assert!(
        text.contains("Copilot CLI server exited unexpectedly"),
        "the failure says the harness process is what went, got: {text}"
    );
    assert_eq!(
        agent_messages(&lost)[0].content,
        "Half a",
        "what the lost Turn had already streamed survives it"
    );

    let mut feed = client
        .subscribe_session(created.session.id)
        .await
        .expect("re-subscribe to the surviving Session");
    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Try again".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("the Session survives its lost harness");

    let recovered = settled_session_on(&client, &mut feed, created.session.id, 1).await;

    assert_eq!(recovered.turns[1].status, TurnStatus::Completed);
    assert_eq!(agent_messages(&recovered)[1].content, "Back again");
    assert_eq!(
        copilot.launches(),
        2,
        "the demand after a crash launches a fresh process, with no restart in between"
    );
    assert!(
        copilot.methods().contains(&"session.resume".to_owned()),
        "the respawned harness picks the lost Copilot Session back up rather than opening one: {:?}",
        copilot.methods()
    );

    drop(feed);
    server.shutdown().await.expect("shut the server down");
}

/// A first Turn that fails only once the test has queued a second Prompt behind it, and a second
/// Turn that answers normally.
const QUEUED_PROMPT_AFTER_ERROR: &str = r#"      sends=$(( ${sends:-0} + 1 ))
      if [ "$sends" -eq 1 ]; then
        wait_for "$COPILOT_FIXTURE_RELEASE"
        event e1 session.error '{"errorType":"quota","message":"Out of premium requests."}'
        event e2 session.idle '{}'
      else
        event e3 assistant.message '{"messageId":"m2","content":"Second answer"}'
        event e4 session.idle '{}'
      fi
"#;

#[tokio::test]
async fn a_prompt_queued_behind_a_failed_turn_runs_rather_than_settling_on_its_idle() {
    let copilot = conversation_fixture(QUEUED_PROMPT_AFTER_ERROR);
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let workspace = tempfile::tempdir().expect("create valid Workspace");
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state_dir.path(), "copilot-queued-after-error")
            .expect("configure server"),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server");
    let client = connect(state_dir.path(), "copilot-queued-after-error").await;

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
                text: "Spend the quota".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");
    let mut feed = client
        .subscribe_session(created.session.id)
        .await
        .expect("subscribe to Session SSE");

    // Queue the second Prompt while the first Turn is still running, so the failed Turn's settle
    // is what delivers it — the moment a stale idle would land on the wrong Turn.
    copilot.wait_for_request("session.send").await;
    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Try again".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("queue a Prompt behind the running Turn");
    copilot.release();

    let recovered = settled_session_on(&client, &mut feed, created.session.id, 1).await;

    assert_eq!(recovered.turns[0].status, TurnStatus::Failed);
    assert_eq!(
        recovered.turns[1].status,
        TurnStatus::Completed,
        "the queued Turn settles on its own idle, not the failed Turn's"
    );
    assert_eq!(
        agent_messages(&recovered)
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["Second answer"],
        "the queued Turn runs to an answer rather than completing empty"
    );

    drop(feed);
    server.shutdown().await.expect("shut the server down");
}

#[tokio::test]
async fn managed_worktree_native_copilot_starts_at_prepared_root() {
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}{}{}{}{}",
        crate::copilot_integration::support::conversation_arms(),
        crate::copilot_integration::support::resume_session_arm(),
        crate::copilot_integration::support::skills_reload_arm(),
        crate::copilot_integration::support::detach_session_arm(),
        crate::copilot_integration::support::delete_session_arm(),
        r#"
    *'"method":"session.commands.list"'*) reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"commands":[]}}' ;;
    *'"method":"session.skills.list"'*) reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"skills":[]}}' ;;
"#,
        send_arm(STREAMED_MESSAGE)
    ));
    let state = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let server = crate::support::enabled_server::spawn_with_provider_and_timings(
        ServerConfig::new(state.path(), "prepared-copilot").unwrap(),
        Arc::new(CopilotRuntime::new(copilot.executable())),
        // This scripted harness answers no Errand, and what the Worktree is
        // called is not what this checks: wait on its name no longer than this.
        server::ServerTimings::default()
            .with_checkout_skill_timeout(tokio::time::Duration::from_secs(2))
            .with_worktree_naming_timeout(tokio::time::Duration::from_millis(50)),
    )
    .await
    .unwrap();
    let client = connect(state.path(), "prepared-copilot").await;
    let prepared =
        crate::support::managed_worktree::prepare(&client, source.path(), "copilot").await;
    assert!(
        !copilot
            .requests()
            .iter()
            .any(|r| r["method"] == "session.send")
    );
    let created = client
        .create_session(crate::support::managed_worktree::creation(&prepared))
        .await
        .unwrap();
    settled_session(&client, created.session.id, 0).await;
    let request = copilot
        .requests()
        .into_iter()
        .find(|r| r["method"] == "session.create" && r["params"]["events"]["streaming"] == true)
        .unwrap();
    assert_eq!(
        request["params"]["workingDirectory"].as_str(),
        prepared.destination.path.to_str()
    );
    crate::support::managed_worktree::recover(
        &client,
        created.session.id,
        &prepared.destination.path,
    )
    .await;
    let resumed = copilot
        .requests()
        .into_iter()
        .find(|r| r["method"] == "session.resume")
        .expect("recovered native connection resumes");
    assert_eq!(
        resumed["params"]["workingDirectory"].as_str(),
        prepared.destination.path.to_str()
    );
    server.shutdown().await.unwrap();
}
