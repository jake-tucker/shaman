//! A Copilot Session surviving a Shaman restart: the Copilot Session identifier persists as the Shaman
//! Session's Resume State, and the Session that reopens carries on through Copilot's native resume
//! rather than opening a new Copilot Session.

use std::{path::Path, sync::Arc};

use crate::copilot_integration::support::{
    ScriptedCopilot, agent_messages, connect_in, conversation_arms, conversation_arms_with_version,
    forgotten_session_arm, resumable_conversation_fixture, resume_session_arm, send_arm,
    settled_session_on, skills_reload_arm,
};
use serde_json::Value;
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig, SessionSubscription},
    protocol::{
        AdmitPromptRequest, Cost, CostBasis, CreateSessionRequest, InitialPrompt, MoveDestination,
        MoveSessionRequest, NativeMeter, PromptDelivery, PromptId, SessionId, SessionSnapshot,
        TurnStatus, Usage,
    },
    provider::CopilotRuntime,
    server::{RunningServer, ServerConfig},
};

/// One agent Message and the loop going idle — enough for a Turn to settle either side of a
/// restart.
const STREAMED_MESSAGE: &str = r#"      event e1 assistant.message_start '{"messageId":"m1"}'
      event e2 assistant.message_delta '{"messageId":"m1","deltaContent":"Still here"}'
      event e3 assistant.message '{"messageId":"m1","content":"Still here"}'
      if [ "$attempt" -eq 1 ]; then
        event u1 assistant.usage '{"model":"claude-fixture","inputTokens":100,"outputTokens":20,"cost":0.5}'
      else
        event u2 assistant.usage '{"model":"claude-fixture","inputTokens":40,"outputTokens":10,"cost":0.25}'
      fi
      event e4 session.idle '{}'
"#;

/// A CLI that creates a Session but no longer holds it when Shaman comes back for it.
fn forgetful_fixture() -> ScriptedCopilot {
    ScriptedCopilot::new(&format!(
        "{}{}{}",
        conversation_arms(),
        forgotten_session_arm(),
        send_arm(STREAMED_MESSAGE),
    ))
}

/// A Shaman Session established on one server and reopened on its replacement, holding everything the
/// reopened Session runs on for as long as the test does — the state and data directories and the
/// Workspace included, which are only alive while this is.
struct RestartedSession {
    _state_dir: tempfile::TempDir,
    _data_dir: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    server: RunningServer,
    client: ManagedClient,
    feed: SessionSubscription,
    session_id: SessionId,
}

impl RestartedSession {
    /// Opens a Session on `copilot` under `channel`, runs its first Turn to completion, stops the
    /// server, and comes back subscribed to the same Session on a replacement server. `channel` is
    /// the client channel, so each test needs its own.
    async fn establish(copilot: &ScriptedCopilot, channel: &'static str) -> Self {
        let state_dir = tempfile::tempdir().expect("create isolated state directory");
        let data_dir = tempfile::tempdir().expect("create isolated data directory");
        let workspace = tempfile::tempdir().expect("create valid Workspace");
        let execution_directory = workspace.path().join("packages/nested agent directory");
        std::fs::create_dir_all(&execution_directory).unwrap();
        let execution_directory = shaman::paths::canonical(execution_directory).unwrap();
        let config = ServerConfig::new(state_dir.path(), channel)
            .expect("configure server")
            .with_data_dir(data_dir.path());

        let original = spawn(config.clone(), copilot).await;
        let client = connect_in(client_config(state_dir.path(), data_dir.path(), channel)).await;
        let created = client
            .create_session(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: shaman::protocol::ExecutionDirectory {
                    path: execution_directory.clone(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Establish durable Copilot context".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .await
            .expect("create original Session");
        let session_id = created.session.id;
        let mut feed = client
            .subscribe_session(session_id)
            .await
            .expect("subscribe to original Session");
        let settled = settled_session_on(&client, &mut feed, session_id, 0).await;
        assert_eq!(settled.turns[0].status, TurnStatus::Completed);
        drop(feed);
        drop(client);
        original.shutdown().await.expect("stop original server");
        // The CLI the Session was created on is gone before the replacement asks for it back, so
        // only a process the replacement spawned itself can serve the resume.
        copilot.wait_for_exit().await;

        let server = spawn(config, copilot).await;
        let client = connect_in(client_config(state_dir.path(), data_dir.path(), channel)).await;
        let feed = client
            .subscribe_session(session_id)
            .await
            .expect("subscribe to reopened Session");
        Self {
            _state_dir: state_dir,
            _data_dir: data_dir,
            _workspace: workspace,
            server,
            client,
            feed,
            session_id,
        }
    }

    /// Delivers `prompt` to the reopened Session and comes back once the Turn it began settles.
    async fn continue_with(&mut self, prompt: &str) -> SessionSnapshot {
        self.client
            .admit_prompt(
                self.session_id,
                AdmitPromptRequest {
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: prompt.to_owned(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                    delivery: PromptDelivery::Steer,
                },
            )
            .await
            .expect("admit Prompt to reopened Session");
        settled_session_on(&self.client, &mut self.feed, self.session_id, 1).await
    }

    async fn shutdown(self) {
        let Self {
            server,
            client,
            feed,
            ..
        } = self;
        drop(feed);
        drop(client);
        server.shutdown().await.expect("stop replacement server");
    }
}

async fn spawn(config: ServerConfig, copilot: &ScriptedCopilot) -> RunningServer {
    crate::support::enabled_server::spawn_with_provider(
        config,
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .expect("spawn server")
}

fn client_config(state_dir: &Path, data_dir: &Path, channel: &str) -> ManagedClientConfig {
    ManagedClientConfig::new(state_dir, channel)
        .expect("configure client")
        .with_data_dir(data_dir)
}

#[tokio::test]
async fn a_reopened_session_resumes_its_persisted_copilot_session_after_a_restart() {
    let copilot = resumable_conversation_fixture(STREAMED_MESSAGE);
    let mut restarted =
        RestartedSession::establish(&copilot, "copilot-persisted-resume-state").await;

    let settled = restarted
        .continue_with("Continue durable Copilot context")
        .await;

    assert_eq!(
        settled.turns[1].status,
        TurnStatus::Completed,
        "the Turn after the restart runs on the resumed Copilot Session: {:?}",
        settled.activities
    );
    assert_eq!(
        agent_messages(&settled).len(),
        2,
        "the restored Transcript keeps its first agent Message and gains the second"
    );
    assert_eq!(
        settled.turns[0].usage,
        Some(Usage {
            fresh_input_tokens: Some(100),
            output_tokens: Some(20),
            native_meter: NativeMeter::from_units(0.5),
            ..Usage::default()
        }),
        "the original Turn's recorded Usage survives the restart"
    );
    assert_eq!(settled.turns[0].cost, Cost::from_usd(0.0036));
    assert_eq!(settled.turns[0].cost_basis, Some(CostBasis::Reported));
    assert_eq!(
        settled.turns[1].usage,
        Some(Usage {
            fresh_input_tokens: Some(40),
            output_tokens: Some(10),
            native_meter: NativeMeter::from_units(0.25),
            ..Usage::default()
        }),
        "ephemeral events after resume belong only to the new Turn"
    );
    assert_eq!(settled.turns[1].cost, Cost::from_usd(0.0016));
    assert_eq!(settled.turns[1].cost_basis, Some(CostBasis::Reported));

    assert_eq!(
        copilot.launches(),
        2,
        "the resume demand spawns a harness process of its own"
    );
    assert_eq!(
        copilot
            .methods()
            .into_iter()
            .filter(|method| {
                (method.starts_with("session.") || method == "connect")
                    && method != "session.metadata.getContextAttribution"
            })
            .collect::<Vec<_>>(),
        [
            "connect",
            "session.create",
            "session.permissions.setMode",
            "session.model.getCurrent",
            "session.send",
            "connect",
            "session.resume",
            "session.skills.reload",
            "session.permissions.setMode",
            "session.model.getCurrent",
            "session.send",
        ],
        "the replacement server handshakes a fresh process and resumes rather than creating"
    );
    let requests = copilot.requests();
    let expected = shaman::paths::canonical(
        restarted
            ._workspace
            .path()
            .join("packages/nested agent directory"),
    )
    .unwrap();
    for method in ["session.create", "session.resume"] {
        let request = requests
            .iter()
            .find(|request| request["method"] == method)
            .unwrap();
        assert_eq!(
            request["params"]["workingDirectory"],
            expected.to_string_lossy().as_ref()
        );
        assert_eq!(
            request["params"]["tools"]["search"],
            serde_json::json!({"enabled": true}),
            "{method} turns tool search on rather than leaving it to the CLI's rollout"
        );
        assert_eq!(
            request["params"]["tools"]["programmaticToolCalling"],
            serde_json::json!({"enabled": true}),
            "{method} opts in to run_program"
        );
    }
    assert_eq!(
        session_parameter(&requests, "session.create"),
        session_parameter(&requests, "session.resume"),
        "the resume names the Copilot Session the Shaman Session was created under"
    );

    restarted.shutdown().await;
}

#[tokio::test]
async fn older_clis_receive_no_programmatic_tool_calling_option() {
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}{}",
        conversation_arms_with_version("1.0.122"),
        resume_session_arm(),
        skills_reload_arm(),
        send_arm(STREAMED_MESSAGE),
    ));
    let mut restarted = RestartedSession::establish(&copilot, "copilot-before-run-program").await;
    let settled = restarted.continue_with("Continue").await;
    assert_eq!(settled.turns[1].status, TurnStatus::Completed);
    let requests = copilot.requests();
    for method in ["session.create", "session.resume"] {
        let request = requests
            .iter()
            .find(|request| request["method"] == method)
            .unwrap();
        assert!(
            request["params"]["tools"]
                .get("programmaticToolCalling")
                .is_none()
        );
    }
    restarted.shutdown().await;
}

#[tokio::test]
async fn a_session_copilot_can_no_longer_resume_stays_viewable_and_says_why() {
    let copilot = forgetful_fixture();
    let mut restarted =
        RestartedSession::establish(&copilot, "copilot-unusable-resume-state").await;

    let settled = restarted
        .continue_with("Continue a Session Copilot has lost")
        .await;

    assert_eq!(
        settled.turns[1].status,
        TurnStatus::Failed,
        "a Session Copilot cannot resume fails to continue rather than starting over"
    );
    assert_eq!(
        agent_messages(&settled).len(),
        1,
        "the Transcript the Session was restored with stays readable"
    );
    let failure = settled
        .activities
        .iter()
        .map(|activity| format!("{activity:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        failure.contains("Copilot Session resume failed"),
        "the failure names the resume as what went wrong: {failure}"
    );
    assert_eq!(
        copilot
            .methods()
            .iter()
            .filter(|method| *method == "session.send")
            .count(),
        1,
        "no Prompt reaches a Copilot Session that never resumed"
    );

    restarted.shutdown().await;
}

/// The `sessionId` the first `method` request carried.
fn session_parameter(requests: &[Value], method: &str) -> String {
    requests
        .iter()
        .find(|request| request["method"] == method)
        .and_then(|request| request["params"]["sessionId"].as_str())
        .unwrap_or_else(|| panic!("the scripted Copilot received a {method} naming a Session"))
        .to_owned()
}

#[tokio::test]
async fn resumed_copilot_sessions_register_and_answer_native_questionnaires() {
    use shaman::protocol::{Activity, QuestionnaireSubmission};
    let timeline = format!(
        "      if [ \"$attempt\" -eq 1 ]; then\n        event first session.idle '{{}}'\n      else\n{}      fi\n",
        crate::copilot_integration::questionnaires::ASK
    );
    let fixture = ScriptedCopilot::new(&format!(
        "{}{}{}{}{}",
        conversation_arms(),
        crate::copilot_integration::support::resume_session_arm(),
        crate::copilot_integration::support::skills_reload_arm(),
        send_arm(&timeline),
        crate::copilot_integration::questionnaires::ANSWERED
    ));
    let mut live = RestartedSession::establish(&fixture, "copilot-resume-question").await;
    live.client
        .admit_prompt(
            live.session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Ask me".into(),
                    references: Vec::new(),
                    skill_invocations: vec![],
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Steer,
            },
        )
        .await
        .unwrap();
    let snapshot = crate::copilot_integration::support::session_where(
        &live.client,
        &mut live.feed,
        live.session_id,
        "resumed Questionnaire",
        |s| {
            s.activities
                .iter()
                .any(|a| matches!(a, Activity::Questionnaire { .. }))
        },
    )
    .await;
    let id = snapshot
        .activities
        .iter()
        .find_map(|a| match a {
            Activity::Questionnaire { questionnaire, .. } => Some(questionnaire.id),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        fixture.wait_for_request("session.resume").await["params"]["interaction"]["requestUserInput"],
        true
    );
    live.client
        .submit_questionnaire(live.session_id, id, QuestionnaireSubmission::Decline)
        .await
        .unwrap();
    settled_session_on(&live.client, &mut live.feed, live.session_id, 1).await;
    assert!(
        fixture
            .requests()
            .iter()
            .any(|r| r["id"] == 9001 && r["result"]["noResponse"] == true)
    );
    live.shutdown().await;
}

/// A Session Moved to another directory keeps the shared Copilot process but lets go of its own
/// connection, and its next Turn resumes the same Copilot Session with the new directory as its
/// working directory (ADR 0059).
#[tokio::test]
async fn a_moved_sessions_next_turn_resumes_its_copilot_session_in_the_new_directory() {
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}{}{}",
        conversation_arms(),
        crate::copilot_integration::support::resume_session_arm(),
        crate::copilot_integration::support::skills_reload_arm(),
        crate::copilot_integration::support::detach_session_arm(),
        send_arm(STREAMED_MESSAGE),
    ));
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let origin = tempfile::tempdir().expect("create the origin");
    let destination = tempfile::tempdir().expect("create the destination");
    let destination_path = shaman::paths::canonical(destination.path()).unwrap();
    let server = spawn(
        ServerConfig::new(state_dir.path(), "copilot-moved-resume").expect("configure server"),
        &copilot,
    )
    .await;
    let client = connect_in(
        ManagedClientConfig::new(state_dir.path(), "copilot-moved-resume")
            .expect("configure client"),
    )
    .await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: origin.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Begin where the work first was".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .expect("create Session");
    let session_id = created.session.id;
    let mut feed = client
        .subscribe_session(session_id)
        .await
        .expect("subscribe to the Session");
    settled_session_on(&client, &mut feed, session_id, 0).await;

    client
        .move_session(
            session_id,
            &MoveSessionRequest {
                destination: MoveDestination::Directory {
                    path: destination_path.clone(),
                },
            },
        )
        .await
        .expect("Move the idle Session");
    client
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Carry on where the work is now".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("admit a Prompt");
    let settled = settled_session_on(&client, &mut feed, session_id, 1).await;

    assert_eq!(
        settled.turns[1].status,
        TurnStatus::Completed,
        "{:?}",
        settled.activities
    );
    assert_eq!(copilot.launches(), 1, "the shared Copilot process stays");
    let requests = copilot.requests();
    let resumed = requests
        .iter()
        .find(|request| request["method"] == "session.resume")
        .expect("the next Turn resumes the Copilot Session");
    assert_eq!(
        resumed["params"]["workingDirectory"],
        destination_path.to_string_lossy().as_ref(),
        "in the directory the Session Moved to"
    );
    assert_eq!(
        session_parameter(&requests, "session.create"),
        session_parameter(&requests, "session.resume"),
        "the resume names the Copilot Session the Shaman Session began under"
    );
    let note = shaman::provider::MoveNote {
        from: shaman::protocol::ExecutionDirectory {
            path: shaman::paths::canonical(origin.path()).unwrap(),
        },
        to: shaman::protocol::ExecutionDirectory {
            path: destination_path.clone(),
        },
        continues: false,
    };
    let sent = requests
        .iter()
        .rfind(|request| request["method"] == "session.send")
        .expect("the next Turn sends to the resumed Copilot Session");
    assert_eq!(
        sent["params"]["prompt"],
        format!("{note}\n\nCarry on where the work is now"),
        "Copilot is told of the Move ahead of the Prompt"
    );
    assert_eq!(
        settled
            .messages
            .iter()
            .filter(|message| message.role == shaman::protocol::MessageRole::User)
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        [
            "Begin where the work first was",
            "Carry on where the work is now"
        ],
        "while the Transcript shows the user's words alone"
    );
    drop(feed);
    drop(client);
    server.shutdown().await.expect("shut down server");
}
