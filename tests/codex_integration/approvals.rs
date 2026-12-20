//! Codex app-server Approval callbacks through the public Session seam.

use crate::codex_integration::{
    server_support::{
        PROGRESS_DEADLINE,
        paired_servers::{REMOTE, peer_of},
    },
    support::{ScriptedCodex, receive_initial_state},
};
use serde_json::{Value, json};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Activity, AdmitPromptRequest, ApprovalOutcome, ApprovalPosture, ApprovalPostureApplication,
        ApprovalSubject, CodexApprovalPolicy, CodexSandboxMode, CommandAction,
        CreateSessionRequest, Decision, InitialPrompt, PeerCapability, PeerGrant, PostureCeiling,
        PromptDelivery, PromptId, SessionError, SessionErrorCode, TurnStatus,
        UpdateApprovalPostureRequest, UpdatePeerRequest,
    },
    provider::CodexRuntime,
    server::ServerConfig,
};
use std::{collections::HashMap, sync::Arc};
use tokio::time::{Duration, timeout};

const APPROVALS: &str = r#"#!/bin/sh
while IFS= read -r line; do
  append_line "$CODEX_FIXTURE_LOG" "$line"
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"id":1,"result":{}}'
      ;;
    *'"method":"config/read"'*)
      printf '%s\n' '{"id":2,"result":{"config":{},"origins":{}}}'
      ;;
    *'"method":"thread/start"'*)
      printf '%s\n' '{"id":3,"result":{"thread":{"id":"native-thread"},"model":"gpt-fixture"}}'
      ;;
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":4,"result":{"turn":{"id":"native-turn"}}}'
      printf '%s\n' '{"method":"item/started","params":{"threadId":"native-thread","turnId":"native-turn","item":{"type":"commandExecution","id":"command-item","command":"cargo check","cwd":"project","status":"inProgress"}}}'
      printf '%s\n' '{"id":"command-accept","method":"item/commandExecution/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","startedAtMs":1,"reason":"verify workspace","command":"cargo check --tests","cwd":"project/client","commandActions":[{"type":"read","command":"cat Cargo.toml","name":"Cargo.toml","path":"project/Cargo.toml"},{"type":"listFiles","command":"rg --files src","path":"src"},{"type":"search","command":"rg Approval src","query":"Approval","path":"src"},{"type":"unknown","command":"custom-tool"}]}}'
      printf '%s\n' '{"id":"command-decline","method":"item/commandExecution/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","approvalId":"second-callback","startedAtMs":2,"reason":"repeat callback","command":"cargo check"}}'
      printf '%s\n' '{"id":"network-decline","method":"item/commandExecution/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","approvalId":"network-callback","startedAtMs":2,"reason":"connect to registry","networkApprovalContext":{"host":"registry.example.test","protocol":"https"}}}'
      printf '%s\n' '{"method":"item/started","params":{"threadId":"native-thread","turnId":"native-turn","item":{"type":"fileChange","id":"file-item","changes":[{"path":"old.rs","kind":{"type":"update","move_path":"new.rs"},"diff":"private"},{"path":"added.rs","kind":{"type":"add"},"diff":"private"}],"status":"inProgress"}}}'
      printf '%s\n' '{"id":"file-session","method":"item/fileChange/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"file-item","startedAtMs":3,"reason":"apply generated files","grantRoot":"generated"}}'
      printf '%s\n' '{"id":"permissions-accept","method":"item/permissions/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","startedAtMs":4,"cwd":"project","reason":"download metadata","permissions":{"network":{"enabled":true},"fileSystem":{"read":["cache"],"write":["generated"]}}}}'
      printf '%s\n' '{"id":"permissions-cancel","method":"item/permissions/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","startedAtMs":5,"cwd":"project","reason":"stop instead","permissions":{"network":{"enabled":true}}}}'
      printf '%s\n' '{"id":"elicitation","method":"mcpServer/elicitation/request","params":{"message":"unsupported"}}'
      printf '%s\n' '{"id":"dynamic-tool","method":"item/tool/call","params":{"tool":"unsupported"}}'
      ;;
    *'"method":"turn/interrupt"'*)
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"native-turn","status":"interrupted","items":[]}}}'
      printf '%s\n' '{"id":5,"result":{}}'
      ;;
  esac
done
"#;

const IMMEDIATE_COMPLETION: &str = r#"#!/bin/sh
while IFS= read -r line; do
  append_line "$CODEX_FIXTURE_LOG" "$line"
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"config/read"'*) printf '%s\n' '{"id":2,"result":{"config":{},"origins":{}}}' ;;
    *'"method":"thread/start"'*) printf '%s\n' '{"id":3,"result":{"thread":{"id":"native-thread"},"model":"gpt-fixture"}}' ;;
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":4,"result":{"turn":{"id":"native-turn"}}}'
      printf '%s\n' '{"id":"immediate","method":"item/commandExecution/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","command":"cargo check"}}'
      ;;
    *'"id":"immediate","result"'*)
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"native-turn","status":"$STATUS","items":[]}}}'
      ;;
  esac
done
"#;

const PERMISSION_INTERRUPT_FAILURE: &str = r#"#!/bin/sh
while IFS= read -r line; do
  append_line "$CODEX_FIXTURE_LOG" "$line"
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"config/read"'*) printf '%s\n' '{"id":2,"result":{"config":{},"origins":{}}}' ;;
    *'"method":"thread/start"'*) printf '%s\n' '{"id":3,"result":{"thread":{"id":"native-thread"},"model":"gpt-fixture"}}' ;;
    *'"method":"turn/start"'*)
      printf '%s\n' '{"id":4,"result":{"turn":{"id":"native-turn"}}}'
      printf '%s\n' '{"id":"permission","method":"item/permissions/requestApproval","params":{"threadId":"native-thread","turnId":"native-turn","itemId":"command-item","permissions":{"network":{"enabled":true}}}}'
      ;;
    *'"method":"turn/interrupt"'*) $INTERRUPT_RESPONSE ;;
  esac
done
"#;

const TWO_TURN_POSTURE: &str = r#"#!/bin/sh
turns=0
while IFS= read -r line; do
  append_line "$CODEX_FIXTURE_LOG" "$line"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":'"$id"',"result":{}}' ;;
    *'"method":"config/read"'*) printf '%s\n' '{"id":'"$id"',"result":{"config":{},"origins":{}}}' ;;
    *'"method":"thread/start"'*) printf '%s\n' '{"id":'"$id"',"result":{"thread":{"id":"native-thread"},"model":"gpt-fixture"}}' ;;
    *'"method":"turn/start"'*)
      turns=$((turns + 1))
      current_turn="native-turn-$turns"
      printf '%s\n' '{"id":'"$id"',"result":{"turn":{"id":"'"$current_turn"'"}}}'
      ;;
    *'"method":"turn/interrupt"'*)
      printf '%s\n' '{"id":'"$id"',"result":{}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"'"$current_turn"'","status":"interrupted","items":[]}}}'
      ;;
  esac
done
"#;

async fn snapshot_until(
    client: &ManagedClient,
    session_id: shaman::protocol::SessionId,
    predicate: impl Fn(&shaman::protocol::SessionSnapshot) -> bool,
) -> shaman::protocol::SessionSnapshot {
    let mut feed = client.subscribe_session(session_id).await.unwrap();
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = client.read_session(session_id).await.unwrap();
            if predicate(&snapshot) {
                return snapshot;
            }
            feed.next().await.unwrap().unwrap();
        }
    })
    .await
    .expect("Session reaches expected Approval state")
}

#[tokio::test]
async fn an_existing_thread_receives_the_current_policy_and_sandbox_on_every_turn() {
    let fixture = ScriptedCodex::new(TWO_TURN_POSTURE);
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "codex-two-turn-posture").unwrap(),
        Arc::new(CodexRuntime::new(fixture.executable())),
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "codex-two-turn-posture").unwrap(),
    )
    .await
    .unwrap();
    receive_initial_state(&mut client).await;
    let session_id = client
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
                text: "First".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap()
        .session
        .id;
    snapshot_until(&client, session_id, |snapshot| {
        snapshot
            .turns
            .first()
            .is_some_and(|turn| turn.status == TurnStatus::Active)
    })
    .await;
    let updated = client
        .update_approval_posture(
            session_id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::Never,
                    sandbox_mode: CodexSandboxMode::WorkspaceWrite,
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.application, ApprovalPostureApplication::NextTurn);
    client.interrupt_session(session_id).await.unwrap();
    snapshot_until(&client, session_id, |snapshot| {
        snapshot
            .turns
            .first()
            .is_some_and(|turn| turn.status == TurnStatus::Interrupted)
    })
    .await;

    client
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Second".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    snapshot_until(&client, session_id, |snapshot| {
        snapshot.turns.len() == 2 && snapshot.turns[1].status == TurnStatus::Active
    })
    .await;

    let starts = fixture
        .requests()
        .into_iter()
        .filter(|request| request["method"] == "turn/start")
        .collect::<Vec<_>>();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0]["params"]["approvalPolicy"], "on-request");
    assert_eq!(
        starts[0]["params"]["sandboxPolicy"]["type"],
        "workspaceWrite"
    );
    assert_eq!(starts[1]["params"]["approvalPolicy"], "never");
    assert_eq!(
        starts[1]["params"]["sandboxPolicy"]["type"],
        "workspaceWrite"
    );
    server.shutdown().await.unwrap();
}

/// Codex with no sandbox reaches the whole machine, whatever it asks first, so
/// a Peer has it run so only where it is held to nothing (ADR-0107): asked for,
/// it is refused below that; left to the Server's Setting, or inherited, the
/// sandbox is put back; and a Turn at work without one is stopped as the
/// ceiling is lowered, since Codex takes another sandbox only from its next.
#[tokio::test]
async fn a_peer_runs_codex_without_its_sandbox_only_where_it_is_held_to_nothing() {
    let fixture = ScriptedCodex::new(TWO_TURN_POSTURE);
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    crate::support::write_config_enabling(
        config.path(),
        r#"{"provider":{"codex":{"approvalPolicy":"on-request","sandboxMode":"danger-full-access"}}}"#,
        "codex",
    );
    let workspace = tempfile::tempdir().unwrap();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "codex-peer-sandbox")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CodexRuntime::new(fixture.executable())),
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "codex-peer-sandbox").unwrap(),
    )
    .await
    .unwrap();
    receive_initial_state(&mut client).await;
    let peer = peer_of(
        &server,
        "codex-peer-sandbox-peer",
        PeerGrant::new(PeerCapability::ALL, PostureCeiling::Contained),
    )
    .await;
    let codex = |approval_policy, sandbox_mode| ApprovalPosture::Codex {
        approval_policy,
        sandbox_mode,
    };
    let unsandboxed = codex(
        CodexApprovalPolicy::OnRequest,
        CodexSandboxMode::DangerFullAccess,
    );
    let sandboxed = codex(
        CodexApprovalPolicy::OnRequest,
        CodexSandboxMode::WorkspaceWrite,
    );
    let begin = |posture: Option<&ApprovalPosture>| {
        json!({
            "execution_directory": { "path": workspace.path() },
            "prompt": { "id": PromptId::new(), "text": "First", "skill_invocations": [], "attachments": [] },
            "approval_posture": posture,
        })
    };
    let ask = async |method: reqwest::Method, path: &str, body: &Value| {
        peer.ask_remote(REMOTE, method, path, Some(body)).await
    };
    // How far each Turn was let reach, in the order they began.
    let sandboxes = || {
        fixture
            .requests()
            .into_iter()
            .filter(|request| request["method"] == "turn/start")
            .map(|request| {
                json!([
                    request["params"]["approvalPolicy"],
                    request["params"]["sandboxPolicy"]["type"]
                ])
            })
            .collect::<Vec<_>>()
    };

    let refused = ask(
        reqwest::Method::POST,
        "/v1/sessions",
        &begin(Some(&unsandboxed)),
    )
    .await;
    assert_eq!(refused.status(), reqwest::StatusCode::FORBIDDEN);
    let refused: SessionError = refused.json().await.unwrap();
    assert_eq!(refused.code, SessionErrorCode::PeerPostureCeilingExceeded);
    assert_eq!(refused.posture_ceiling, Some(PostureCeiling::Contained));

    let left = ask(reqwest::Method::POST, "/v1/sessions", &begin(None)).await;
    assert_eq!(left.status(), reqwest::StatusCode::CREATED);
    let left: shaman::protocol::SessionSnapshot = left.json().await.unwrap();
    assert_eq!(left.session.approval_posture.unwrap().value, sandboxed);
    let left = snapshot_until(&client, left.session.id, |snapshot| {
        snapshot.session.agent_selection.is_some()
    })
    .await;
    fixture.wait_for_method_count("turn/start", 1).await;
    assert_eq!(sandboxes(), [json!(["on-request", "workspaceWrite"])]);

    let hold = async |ceiling: PostureCeiling| {
        let listed = client.list_peers().await.unwrap();
        crate::support::loopback_client()
            .patch(format!(
                "{}/v1/pairing/peers/{}",
                server.descriptor().base_url,
                listed[0].fingerprint
            ))
            .bearer_auth(&server.descriptor().token)
            .json(&UpdatePeerRequest::reaching(ceiling))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    };
    hold(PostureCeiling::Unrestricted).await;
    let (subagent, parent) = (
        shaman::protocol::SessionId::new(),
        shaman::protocol::SessionId::new(),
    );
    let spawned = ask(
        reqwest::Method::POST,
        "/v1/brokered-subagents",
        &json!({
            "session_id": subagent,
            "parent_session_id": parent,
            "root_session_id": parent,
            "ancestor_depth": 1,
            "origin_max_depth": 4,
            "origin_max_concurrent": 4,
            "selection": left.session.agent_selection,
            "name": "Researcher",
            "description": "Map the seams",
            "delegation": "Map the seams.",
            "directory": workspace.path(),
            "spawner_posture": { "value": unsandboxed, "pinned": true },
        }),
    )
    .await;
    assert_eq!(spawned.status(), reqwest::StatusCode::OK);
    fixture.wait_for_method_count("turn/start", 2).await;
    assert_eq!(sandboxes()[1], json!(["on-request", "dangerFullAccess"]));
    snapshot_until(&client, subagent, |snapshot| {
        snapshot
            .session
            .approval_posture
            .as_ref()
            .is_some_and(|held| held.application == ApprovalPostureApplication::Applied)
            && snapshot.turns[0].agent.is_some()
    })
    .await;

    hold(PostureCeiling::Contained).await;
    let stopped = snapshot_until(&client, subagent, |snapshot| {
        snapshot.turns[0].status == TurnStatus::Interrupted
    })
    .await;
    let held = stopped.session.approval_posture.unwrap();
    assert_eq!((held.value, held.clamped), (sandboxed, true));

    let sent = ask(
        reqwest::Method::POST,
        &format!("/v1/sessions/{subagent}/delegations"),
        &json!({
            "act_id": shaman::protocol::ActId::new(),
            "delegator_session_id": parent,
            "message": "Now the tests.",
            "origin_max_concurrent": 4,
            "delivery": "steer",
            "spawner_posture": { "value": unsandboxed, "pinned": true },
        }),
    )
    .await;
    assert_eq!(sent.status(), reqwest::StatusCode::OK);
    fixture.wait_for_method_count("turn/start", 3).await;
    assert_eq!(sandboxes()[2], json!(["on-request", "workspaceWrite"]));

    peer.shutdown().await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn native_approvals_preserve_subjects_callback_identity_decisions_and_interrupt_order() {
    let fixture = ScriptedCodex::new(APPROVALS);
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    std::fs::write(
        config.path().join("shaman.jsonc"),
        r#"{"provider":{"codex":{"approvalPolicy":"untrusted","sandboxMode":"read-only"}}}"#,
    )
    .unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "codex-native-approvals")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CodexRuntime::new(fixture.executable())),
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "codex-native-approvals").unwrap(),
    )
    .await
    .unwrap();
    receive_initial_state(&mut client).await;
    let session_id = client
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
                text: "Exercise native Approvals".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap()
        .session
        .id;

    let snapshot = snapshot_until(&client, session_id, |snapshot| {
        snapshot.pending_approvals.len() == 6
    })
    .await;
    assert_eq!(snapshot.turns[0].status, TurnStatus::Active);
    let start = fixture
        .requests()
        .into_iter()
        .find(|request| request["method"] == "thread/start")
        .unwrap();
    assert_eq!(start["params"]["approvalPolicy"], "untrusted");
    assert_eq!(start["params"]["sandbox"], "read-only");
    let turn_start = fixture
        .requests()
        .into_iter()
        .find(|request| request["method"] == "turn/start")
        .unwrap();
    assert_eq!(turn_start["params"]["approvalPolicy"], "untrusted");
    assert_eq!(turn_start["params"]["sandboxPolicy"]["type"], "readOnly");

    let approvals = snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Approval {
                approval,
                tool_activity_id,
                ..
            } => Some((
                approval.reason.clone().unwrap(),
                (approval.clone(), *tool_activity_id),
            )),
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    let (command, command_link) = &approvals["verify workspace"];
    assert!(command_link.is_some());
    assert_eq!(
        command.subject,
        ApprovalSubject::Command {
            command: "cargo check --tests".into(),
            cwd: Some("project/client".into()),
            actions: vec![
                CommandAction::Read {
                    command: "cat Cargo.toml".into(),
                    name: "Cargo.toml".into(),
                    path: "project/Cargo.toml".into(),
                },
                CommandAction::ListFiles {
                    command: "rg --files src".into(),
                    path: Some("src".into()),
                },
                CommandAction::Search {
                    command: "rg Approval src".into(),
                    query: Some("Approval".into()),
                    path: Some("src".into()),
                },
                CommandAction::Unknown {
                    command: "custom-tool".into()
                },
            ],
        }
    );
    assert_eq!(
        approvals["apply generated files"].0.subject,
        ApprovalSubject::FileChange {
            paths: vec!["old.rs".into(), "new.rs".into(), "added.rs".into()],
            grant_root: Some("generated".into()),
        }
    );
    assert_eq!(
        approvals["connect to registry"].0.subject,
        ApprovalSubject::Network {
            host_or_url: "https://registry.example.test".into(),
        }
    );
    assert_eq!(
        approvals["download metadata"].0.subject,
        ApprovalSubject::PermissionGrant {
            profile: json!({
                "network": {"enabled": true},
                "fileSystem": {"read": ["cache"], "write": ["generated"]},
            }),
        }
    );
    for callback in ["elicitation", "dynamic-tool"] {
        let response = fixture
            .requests()
            .into_iter()
            .find(|message| message["id"] == callback)
            .expect("unsupported callback receives an error");
        assert_eq!(response["error"]["code"], -32000);
    }

    for (reason, decision) in [
        ("verify workspace", Decision::Accept),
        ("repeat callback", Decision::Decline),
        ("connect to registry", Decision::DeclineAndInterrupt),
        ("apply generated files", Decision::AcceptForSession),
        ("download metadata", Decision::Accept),
    ] {
        client
            .submit_decision(session_id, approvals[reason].0.id, decision)
            .await
            .unwrap();
    }
    client
        .submit_decision(
            session_id,
            approvals["stop instead"].0.id,
            Decision::DeclineAndInterrupt,
        )
        .await
        .unwrap();

    let settled = snapshot_until(&client, session_id, |snapshot| {
        snapshot.turns[0].status == TurnStatus::Interrupted
    })
    .await;
    for (_, (approval, _)) in approvals {
        assert!(settled.activities.iter().any(|activity| matches!(
            activity,
            Activity::Approval { approval: found, outcome: ApprovalOutcome::Decided, .. }
                if found.id == approval.id
        )));
    }
    let responses = fixture.requests();
    let result = |id: &str| -> Value {
        responses
            .iter()
            .find(|message| message["id"] == id && message.get("result").is_some())
            .unwrap_or_else(|| panic!("response for {id}: {responses:?}"))["result"]
            .clone()
    };
    assert_eq!(result("command-accept"), json!({"decision":"accept"}));
    assert_eq!(result("command-decline"), json!({"decision":"decline"}));
    assert_eq!(result("network-decline"), json!({"decision":"cancel"}));
    assert_eq!(
        result("file-session"),
        json!({"decision":"acceptForSession"})
    );
    assert_eq!(
        result("permissions-accept"),
        json!({
            "permissions": {
                "network": {"enabled": true},
                "fileSystem": {"read": ["cache"], "write": ["generated"]},
            },
            "scope": "turn",
        })
    );
    assert_eq!(
        result("permissions-cancel"),
        json!({"permissions": {}, "scope": "turn"})
    );
    assert_eq!(
        fixture
            .methods()
            .iter()
            .filter(|method| method.as_str() == "turn/interrupt")
            .count(),
        1
    );

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn immediate_native_completion_waits_for_definitive_decision_history() {
    for (decision, native, status, expected) in [
        (
            Decision::Accept,
            "accept",
            "completed",
            TurnStatus::Completed,
        ),
        (
            Decision::DeclineAndInterrupt,
            "cancel",
            "interrupted",
            TurnStatus::Interrupted,
        ),
    ] {
        let fixture = ScriptedCodex::new(&IMMEDIATE_COMPLETION.replace("$STATUS", status));
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let channel = format!("codex-immediate-{native}");
        let server = crate::support::enabled_server::spawn_with_provider(
            ServerConfig::new(state.path(), &channel).unwrap(),
            Arc::new(CodexRuntime::new(fixture.executable())),
        )
        .await
        .unwrap();
        let mut client =
            ManagedClient::connect(ManagedClientConfig::new(state.path(), &channel).unwrap())
                .await
                .unwrap();
        receive_initial_state(&mut client).await;
        let session_id = client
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
                    text: "Complete immediately".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .await
            .unwrap()
            .session
            .id;
        let pending = snapshot_until(&client, session_id, |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
        let Activity::Approval { approval, .. } = pending
            .activities
            .iter()
            .find(|activity| matches!(activity, Activity::Approval { .. }))
            .unwrap()
        else {
            unreachable!()
        };
        client
            .submit_decision(session_id, approval.id, decision)
            .await
            .unwrap();
        let settled = snapshot_until(&client, session_id, |snapshot| {
            snapshot.turns[0].status == expected
        })
        .await;
        assert!(settled.activities.iter().any(|activity| matches!(
            activity,
            Activity::Approval {
                outcome: ApprovalOutcome::Decided,
                decision: Some(found),
                follow_up_error: None,
                ..
            } if *found == decision
        )));
        let callback = fixture
            .requests()
            .into_iter()
            .find(|message| message["id"] == "immediate" && message.get("result").is_some())
            .unwrap();
        assert_eq!(callback["result"], json!({"decision": native}));
        server.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn permission_interrupt_rejection_and_timeout_remain_visible_after_delivery() {
    for (label, response, expected_error) in [
        (
            "rejected",
            "printf '%s\\n' '{\"id\":5,\"error\":{\"code\":-32001,\"message\":\"interrupt refused\"}}'",
            "interrupt refused",
        ),
        ("timeout", ":", "timed out"),
    ] {
        let fixture = ScriptedCodex::new(
            &PERMISSION_INTERRUPT_FAILURE.replace("$INTERRUPT_RESPONSE", response),
        );
        let state = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let channel = format!("codex-permission-interrupt-{label}");
        let runtime = CodexRuntime::new(fixture.executable())
            .with_interrupt_request_timeout(Duration::from_millis(20))
            .with_shutdown_interrupt_timeout(Duration::from_millis(20))
            .with_process_exit_grace(Duration::from_millis(20));
        let server = crate::support::enabled_server::spawn_with_provider(
            ServerConfig::new(state.path(), &channel).unwrap(),
            Arc::new(runtime),
        )
        .await
        .unwrap();
        let mut client =
            ManagedClient::connect(ManagedClientConfig::new(state.path(), &channel).unwrap())
                .await
                .unwrap();
        receive_initial_state(&mut client).await;
        let session_id = client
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
                    text: "Reject then interrupt".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .await
            .unwrap()
            .session
            .id;
        let pending = snapshot_until(&client, session_id, |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
        let (approval_id, activity_id) = pending
            .activities
            .iter()
            .find_map(|activity| match activity {
                Activity::Approval { id, approval, .. } => Some((approval.id, *id)),
                _ => None,
            })
            .unwrap();
        let error = client
            .submit_decision(session_id, approval_id, Decision::DeclineAndInterrupt)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected_error), "{error}");
        let snapshot = client.read_session(session_id).await.unwrap();
        assert_eq!(snapshot.turns[0].status, TurnStatus::Active);
        assert!(snapshot.activities.iter().any(|activity| matches!(
            activity,
            Activity::Approval {
                id,
                outcome: ApprovalOutcome::Decided,
                decision: Some(Decision::DeclineAndInterrupt),
                follow_up_error: Some(error),
                ..
            } if *id == activity_id && error.contains(expected_error)
        )));
        server.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn beginning_a_codex_session_under_a_posture_starts_with_it_and_survives_restart_until_reset()
{
    use shaman::protocol::{SessionApprovalPosture, SettingMutation};

    let script = r#"#!/bin/sh
turns=0
while IFS= read -r line; do
  append_line "$CODEX_FIXTURE_LOG" "$line"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":'"$id"',"result":{}}' ;;
    *'"method":"config/read"'*) printf '%s\n' '{"id":'"$id"',"result":{"config":{},"origins":{}}}' ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      printf '%s\n' '{"id":'"$id"',"result":{"thread":{"id":"native-thread"},"model":"gpt-fixture"}}'
      ;;
    *'"method":"turn/start"'*)
      turns=$((turns + 1))
      current_turn="native-turn-$turns"
      printf '%s\n' '{"id":'"$id"',"result":{"turn":{"id":"'"$current_turn"'"}}}'
      printf '%s\n' '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"'"$current_turn"'","status":"completed","items":[]}}}'
      ;;
  esac
done
"#;
    let fixture = ScriptedCodex::new(script);
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let pinned = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::DangerFullAccess,
    };

    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "codex-begin-under-posture")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CodexRuntime::new(fixture.executable())),
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "codex-begin-under-posture").unwrap(),
    )
    .await
    .unwrap();
    receive_initial_state(&mut client).await;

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
                text: "First under pinned posture".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: Some(pinned.clone()),
        })
        .await
        .unwrap();
    assert_eq!(
        created.session.approval_posture,
        Some(SessionApprovalPosture {
            value: pinned.clone(),
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    let session_id = created.session.id;
    snapshot_until(&client, session_id, |snapshot| {
        snapshot
            .turns
            .first()
            .is_some_and(|turn| turn.status == TurnStatus::Completed)
    })
    .await;

    let requests = fixture.requests();
    let thread_start = requests
        .iter()
        .find(|request| request["method"] == "thread/start")
        .expect("Codex received thread/start");
    assert_eq!(thread_start["params"]["approvalPolicy"], "never");
    assert_eq!(thread_start["params"]["sandbox"], "danger-full-access");
    let first_turn = requests
        .iter()
        .find(|request| request["method"] == "turn/start")
        .expect("Codex received turn/start");
    assert_eq!(first_turn["params"]["approvalPolicy"], "never");
    assert_eq!(
        first_turn["params"]["sandboxPolicy"]["type"],
        "dangerFullAccess"
    );

    // Mutate Codex's Setting and restart; the resumed Session keeps its pin.
    client
        .mutate_setting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Untrusted),
        })
        .await
        .unwrap();
    server.shutdown().await.unwrap();

    let restarted = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "codex-begin-under-posture")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CodexRuntime::new(fixture.executable())),
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "codex-begin-under-posture").unwrap(),
    )
    .await
    .unwrap();
    receive_initial_state(&mut client).await;
    assert_eq!(
        client
            .read_session(session_id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: pinned,
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    client
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Second after restart".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    snapshot_until(&client, session_id, |snapshot| {
        snapshot
            .turns
            .get(1)
            .is_some_and(|turn| turn.status == TurnStatus::Completed)
    })
    .await;

    let requests = fixture.requests();
    let resumed_turn = requests
        .iter()
        .filter(|request| request["method"] == "turn/start")
        .nth(1)
        .expect("Codex received second turn/start");
    assert_eq!(resumed_turn["params"]["approvalPolicy"], "never");
    assert_eq!(
        resumed_turn["params"]["sandboxPolicy"]["type"],
        "dangerFullAccess"
    );

    // Resetting returns the Session to following Codex's Setting.
    let reset = client
        .update_approval_posture(session_id, UpdateApprovalPostureRequest { posture: None })
        .await
        .unwrap();
    assert_eq!(
        reset,
        SessionApprovalPosture {
            value: ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::Untrusted,
                sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        }
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn codex_server_refuses_mismatched_or_unknown_posture_without_creating_a_session() {
    use shaman::protocol::{
        AgentSelection, ClaudePermissionMode, ModelId, ProviderId, SessionError, SessionErrorCode,
        TOO_OLD_FOR_THIS,
    };

    let fixture = ScriptedCodex::new(TWO_TURN_POSTURE);
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "codex-begin-posture-refusal").unwrap(),
        Arc::new(CodexRuntime::new(fixture.executable())),
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "codex-begin-posture-refusal").unwrap(),
    )
    .await
    .unwrap();
    receive_initial_state(&mut client).await;
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();
    let wrong = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };

    for selection in [
        Some(AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-fixture"),
            options: Vec::new(),
        }),
        None,
    ] {
        let refused = http
            .post(format!("{}/v1/sessions", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: selection,
                execution_directory: shaman::protocol::ExecutionDirectory {
                    path: workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Should be refused".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: Some(wrong.clone()),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::CONFLICT);
        assert_eq!(
            refused.json::<SessionError>().await.unwrap().code,
            SessionErrorCode::InvalidCommand
        );
    }

    let unknown = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&json!({
            "execution_directory": { "path": workspace.path() },
            "prompt": {
                "id": PromptId::new(),
                "text": "Unknown posture",
                "skill_invocations": [],
            },
            "approval_posture": {
                "provider": "codex",
                "approval_policy": "always",
                "sandbox_mode": "workspace-write"
            },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::BAD_REQUEST);
    let refused: SessionError = unknown.json().await.unwrap();
    assert_eq!(
        (refused.code, refused.message.as_str()),
        (SessionErrorCode::ServerTooOld, TOO_OLD_FOR_THIS)
    );

    assert!(client.list_sessions(None).await.unwrap().is_empty());
    assert!(
        fixture
            .requests()
            .into_iter()
            .all(|request| request["method"] != "thread/start"),
        "Codex never opened a thread"
    );
    server.shutdown().await.unwrap();
}
