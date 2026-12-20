//! A Context Breakdown asked of a Session's Provider through the server, whatever the Provider.
use crate::session_integration::support::{
    WorkingTurn, controlled_selection, read_session_until, the_subagent_row, working_turn,
};
use crate::support::provider::ControlledProvider;
use shaman::{
    protocol::{
        Activity, AdmitPromptRequest, AgentSelectionOperationId, ContextBreakdown, ContextFill,
        ContextPart, ContextSource, InitialPrompt, PromptDelivery, PromptId, SessionError,
        SessionErrorCode, SessionId, TurnStatus, UpdateAgentSelectionRequest,
    },
    provider::{ContextBreakdownReport, ProviderEvent, ProviderSubagentId},
    server::{RunningServer, ServerConfig, ServerTimings},
};
use tokio::task::JoinHandle;

fn breakdown() -> ContextBreakdown {
    ContextBreakdown {
        fill: ContextFill {
            occupied_tokens: 9_000,
            capacity_tokens: Some(200_000),
        },
        reserved_tokens: Some(30_000),
        parts: vec![ContextPart {
            source: ContextSource::Messages,
            tokens: 9_000,
            items: Vec::new(),
        }],
        recorded: false,
    }
}

async fn restart_server(
    state_dir: &std::path::Path,
    channel: &str,
) -> (RunningServer, ControlledProvider) {
    let (runtime, provider) = ControlledProvider::new();
    let config = ServerConfig::new(state_dir, channel).expect("configure restarted server");
    let server = crate::support::enabled_server::spawn_with_provider_and_timings(
        config,
        runtime,
        ServerTimings::default(),
    )
    .await
    .expect("spawn restarted server");
    (server, provider)
}

async fn ask_server(
    client: &reqwest::Client,
    server: &RunningServer,
    session_id: SessionId,
) -> reqwest::Response {
    let descriptor = server.descriptor();
    client
        .get(format!(
            "{}/v1/sessions/{session_id}/context",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .expect("send the Context Breakdown request")
}

/// Asks for `session_id`'s Context Breakdown on a task of its own, so a test
/// can answer for the Provider while the request waits.
fn ask(fixture: &WorkingTurn, session_id: SessionId) -> JoinHandle<reqwest::Response> {
    let client = fixture.client.clone();
    let descriptor = fixture.server.descriptor().clone();
    tokio::spawn(async move {
        client
            .get(format!(
                "{}/v1/sessions/{session_id}/context",
                descriptor.base_url
            ))
            .bearer_auth(&descriptor.token)
            .send()
            .await
            .expect("send the Context Breakdown request")
    })
}

async fn refusal(response: reqwest::Response) -> SessionError {
    assert!(!response.status().is_success(), "{}", response.status());
    response.json().await.expect("a refusal is a Session error")
}

#[tokio::test]
async fn a_working_sessions_provider_answers_without_holding_up_the_turn() {
    let state = tempfile::tempdir().unwrap();
    let mut fixture = working_turn(state.path(), "context-breakdown-working").await;
    let asked = ask(&fixture, fixture.session_id);
    let held = fixture.provider_session.next_context_breakdown().await;

    // The Turn's own output is taken while the Provider has yet to answer.
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("reader"),
            name: "Reader".into(),
            description: "Read".into(),
            delegation: None,
        })
        .await;
    held.answer(breakdown());

    let response = asked.await.unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    assert_eq!(
        response.json::<ContextBreakdown>().await.unwrap(),
        breakdown()
    );
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_provider_that_attributes_nothing_is_refused_without_being_asked() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "context-breakdown-unsupported").await;
    fixture.runtime.withdraw_context_breakdown();

    let refused = refusal(ask(&fixture, fixture.session_id).await.unwrap()).await;

    assert_eq!(refused.code, SessionErrorCode::ContextBreakdownUnsupported);
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_failed_provider_request_is_refused_with_its_reason() {
    let state = tempfile::tempdir().unwrap();
    let mut fixture = working_turn(state.path(), "context-breakdown-failed").await;
    let asked = ask(&fixture, fixture.session_id);
    fixture
        .provider_session
        .next_context_breakdown()
        .await
        .fail("the native request timed out");

    let refused = refusal(asked.await.unwrap()).await;

    assert_eq!(refused.code, SessionErrorCode::ContextBreakdownFailed);
    assert!(
        refused.message.contains("the native request timed out"),
        "{}",
        refused.message
    );
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_native_subagents_session_is_refused_since_its_parents_provider_holds_it() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "context-breakdown-subagent").await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("reader"),
            name: "Reader".into(),
            description: "Read".into(),
            delegation: None,
        })
        .await;
    let parent = read_session_until(
        &fixture.client,
        fixture.server.descriptor(),
        fixture.session_id,
        "the Subagent opens",
        |s| !s.activities.is_empty(),
    )
    .await;
    let Activity::Subagent {
        session_id: child, ..
    } = the_subagent_row(&parent)
    else {
        unreachable!()
    };

    let refused = refusal(ask(&fixture, *child).await.unwrap()).await;

    assert_eq!(refused.code, SessionErrorCode::ContextBreakdownUnavailable);
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unknown_session_is_not_found() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "context-breakdown-unknown").await;

    let refused = refusal(ask(&fixture, SessionId::new()).await.unwrap()).await;

    assert_eq!(refused.code, SessionErrorCode::SessionNotFound);
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_reopened_after_restart_serves_its_recorded_breakdown_marked_as_recorded() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "context-breakdown-recorded").await;
    let session_id = fixture.session_id;
    let client = fixture.client.clone();

    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::ContextBreakdown {
            report: ContextBreakdownReport {
                turn_id: None,
                sequence: 1,
                breakdown: breakdown(),
            },
        })
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_session_until(
        &client,
        fixture.server.descriptor(),
        session_id,
        "Turn settles",
        |s| {
            s.turns
                .last()
                .is_some_and(|t| t.status == TurnStatus::Completed)
        },
    )
    .await;
    fixture.server.shutdown().await.unwrap();

    let (server, _provider) = restart_server(state.path(), "context-breakdown-recorded").await;
    let response = ask_server(&client, &server, session_id).await;
    assert!(response.status().is_success(), "{}", response.status());
    let mut expected = breakdown();
    expected.recorded = true;
    assert_eq!(response.json::<ContextBreakdown>().await.unwrap(), expected);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_live_context_breakdown_read_is_kept_across_a_restart() {
    let state = tempfile::tempdir().unwrap();
    let mut fixture = working_turn(state.path(), "context-breakdown-live-kept").await;
    let session_id = fixture.session_id;
    let client = fixture.client.clone();

    let asked = ask(&fixture, session_id);
    fixture
        .provider_session
        .next_context_breakdown()
        .await
        .answer(breakdown());
    let live = asked
        .await
        .unwrap()
        .json::<ContextBreakdown>()
        .await
        .unwrap();
    assert!(!live.recorded, "live read is not marked recorded");
    fixture.server.shutdown().await.unwrap();

    let (server, _provider) = restart_server(state.path(), "context-breakdown-live-kept").await;
    let response = ask_server(&client, &server, session_id).await;
    assert!(response.status().is_success(), "{}", response.status());
    let mut expected = breakdown();
    expected.recorded = true;
    assert_eq!(response.json::<ContextBreakdown>().await.unwrap(), expected);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_reopened_with_no_recorded_breakdown_is_refused_as_unavailable() {
    let state = tempfile::tempdir().unwrap();
    let fixture = working_turn(state.path(), "context-breakdown-unrecorded").await;
    let session_id = fixture.session_id;
    let client = fixture.client.clone();

    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_session_until(
        &client,
        fixture.server.descriptor(),
        session_id,
        "Turn settles",
        |s| {
            s.turns
                .last()
                .is_some_and(|t| t.status == TurnStatus::Completed)
        },
    )
    .await;
    fixture.server.shutdown().await.unwrap();

    let (server, _provider) = restart_server(state.path(), "context-breakdown-unrecorded").await;
    let refused = refusal(ask_server(&client, &server, session_id).await).await;
    assert_eq!(refused.code, SessionErrorCode::ContextBreakdownUnavailable);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn switching_to_another_model_clears_a_sessions_recorded_breakdown() {
    let state = tempfile::tempdir().unwrap();
    let mut fixture = working_turn(state.path(), "context-breakdown-model-change").await;
    let session_id = fixture.session_id;
    let client = fixture.client.clone();
    let descriptor = fixture.server.descriptor().clone();

    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::ContextBreakdown {
            report: ContextBreakdownReport {
                turn_id: None,
                sequence: 1,
                breakdown: breakdown(),
            },
        })
        .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_session_until(
        &client,
        &descriptor,
        session_id,
        "first Turn settles",
        |s| {
            s.turns
                .last()
                .is_some_and(|t| t.status == TurnStatus::Completed)
        },
    )
    .await;

    // Select a different Model and begin a second Turn on it, which clears the
    // first Model's recorded breakdown.
    let updated = client
        .post(format!(
            "{}/v1/sessions/{session_id}/agent-selection",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .json(&UpdateAgentSelectionRequest {
            operation_id: AgentSelectionOperationId::new(),
            selection: controlled_selection("controlled-mini", "low", "fast"),
        })
        .send()
        .await
        .expect("update selection");
    assert!(updated.status().is_success(), "{}", updated.status());

    let submitted = client
        .post(format!(
            "{}/v1/sessions/{session_id}/prompts",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .json(&AdmitPromptRequest {
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Second turn on another model".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            delivery: PromptDelivery::Queue,
        })
        .send()
        .await
        .expect("submit second prompt");
    assert!(submitted.status().is_success(), "{}", submitted.status());
    fixture.provider_session.next_turn().await.succeed();
    read_session_until(&client, &descriptor, session_id, "second Turn opens", |s| {
        s.turns.len() == 2
    })
    .await;
    fixture
        .provider_session
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    read_session_until(
        &client,
        &descriptor,
        session_id,
        "second Turn settles",
        |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed,
    )
    .await;
    fixture.server.shutdown().await.unwrap();

    let (server, _provider) = restart_server(state.path(), "context-breakdown-model-change").await;
    let refused = refusal(ask_server(&client, &server, session_id).await).await;
    assert_eq!(refused.code, SessionErrorCode::ContextBreakdownUnavailable);
    server.shutdown().await.unwrap();
}
