//! Copilot permission callbacks through the public Session seam.

use crate::copilot_integration::{
    server_support::PROGRESS_DEADLINE,
    support::{
        LiveTurn, ScriptedCopilot, abort_arm, conversation_arms, hosting, permission_decision_arm,
        send_arm, session_where, settled_session,
    },
};
use serde_json::Value;
use shaman::{
    protocol::{
        Activity, ActivityStatus, AdmitPromptRequest, ApprovalOutcome, ApprovalPosture,
        ApprovalSubject, CopilotPermissions, CreateSessionRequest, Decision, FileChange,
        InitialPrompt, PromptDelivery, PromptId, TurnStatus, UpdateApprovalPostureRequest,
    },
    provider::CopilotRuntime,
};
use tokio::time::timeout;

fn permission_response_arm(timeline: &str) -> String {
    format!(
        r#"    *'"method":"session.permissions.handlePendingPermissionRequest"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"success":true}}}}'
{timeline}      ;;
"#,
    )
}

fn fixture(requests: &str, response_timeline: &str) -> ScriptedCopilot {
    let arms = conversation_arms().replace(
        &permission_decision_arm(),
        &permission_response_arm(response_timeline),
    );
    ScriptedCopilot::new(&format!("{}{}", arms, send_arm(requests)))
}

fn approval(
    snapshot: &shaman::protocol::SessionSnapshot,
    request: &str,
) -> (shaman::protocol::ApprovalId, ApprovalSubject) {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Approval {
                approval,
                outcome: ApprovalOutcome::Pending,
                ..
            } if approval.reason.as_deref() == Some(request) => {
                Some((approval.id, approval.subject.clone()))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("pending Approval for {request}"))
}

/// A fixture whose CLI raises `request` — a `permission.requested` event's data — once Shaman asks it
/// for `mode`: the moment a posture change has reached Copilot, and so the moment Shaman has adopted
/// it.
fn on_permission_mode(mode: &str, request: &str) -> ScriptedCopilot {
    let mode_arm = format!(
        r#"    *'"method":"session.permissions.setMode"'*'"mode":"{mode}"'*)
      reply '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"mode":"{mode}","success":true}}}}'
      event live permission.requested '{request}'
      ;;
"#
    );
    ScriptedCopilot::new(&format!(
        "{mode_arm}{}{}",
        conversation_arms(),
        send_arm("")
    ))
}

#[tokio::test]
async fn an_active_permission_handler_uses_the_changed_posture_on_its_next_request() {
    let copilot = on_permission_mode(
        "manual",
        r#"{"requestId":"live-update","permissionRequest":{"kind":"read","path":"next.txt","intention":"Use changed posture"}}"#,
    );
    let live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-live-posture",
        "Wait",
    )
    .await;
    live.client
        .update_approval_posture(
            live.session_id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::AllowAll,
                }),
            },
        )
        .await
        .unwrap();
    let response = native_response(&copilot, "live-update").await;
    assert_eq!(response["result"]["kind"], "approve-once");
    live.shutdown().await;
}

#[tokio::test]
async fn the_next_turn_adopts_the_sessions_current_permission_posture() {
    let timeline = r#"      sends=$(( ${sends:-0} + 1 ))
      if [ "$sends" -eq 1 ]; then
        event first_idle session.idle '{}'
      else
        event next permission.requested '{"requestId":"next-turn","permissionRequest":{"kind":"read","path":"next.txt","intention":"Use the new posture"}}'
      fi
"#;
    let arms = conversation_arms().replace(
        &permission_decision_arm(),
        &permission_response_arm("      event second_idle session.idle '{}'\n"),
    );
    let copilot = ScriptedCopilot::new(&format!("{}{}", arms, send_arm(timeline)));
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (server, client) = hosting(&copilot, "copilot-next-turn-posture", state.path()).await;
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
                text: "First".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    settled_session(&client, created.session.id, 0).await;

    client
        .update_approval_posture(
            created.session.id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::AllowAll,
                }),
            },
        )
        .await
        .unwrap();
    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Second".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    settled_session(&client, created.session.id, 1).await;

    let response = native_response(&copilot, "next-turn").await;
    assert_eq!(response["result"]["kind"], "approve-once");
    server.shutdown().await.unwrap();
}

/// The modes Shaman has asked Copilot's permission service for, in the order it asked.
fn permission_modes(fixture: &ScriptedCopilot) -> Vec<String> {
    fixture
        .requests()
        .into_iter()
        .filter(|request| request["method"] == "session.permissions.setMode")
        .map(|request| request["params"]["mode"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn auto_approves_what_copilots_judge_recommends_and_asks_for_the_rest() {
    let copilot = fixture(
        r#"      event judged permission.requested '{"requestId":"judged","permissionRequest":{"kind":"read","path":"src/lib.rs","intention":"Read the library"},"promptRequest":{"kind":"read","path":"src/lib.rs","intention":"Read the library","assistedApproval":{"recommendation":"approve","reason":"Reading inside the workspace","model":"gpt-5.5"}},"assistedApprovalAssessment":{"status":"completed","recommendation":"approve","rationale":"Reading inside the workspace"}}'
      event doubted permission.requested '{"requestId":"doubted","permissionRequest":{"kind":"shell","fullCommandText":"rm -rf build","intention":"Clear the build","commands":[{"identifier":"rm","readOnly":false}]},"assistedApprovalAssessment":{"status":"completed","recommendation":"requireApproval","rationale":"Deletes files"}}'
"#,
        "",
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-auto-judge",
        "Tidy up",
    )
    .await;

    assert_eq!(permission_modes(&copilot), ["assisted"]);
    let judged = native_response(&copilot, "judged").await;
    assert_eq!(judged["result"]["kind"], "approve-once");
    assert_eq!(judged["decisionContext"]["source"], "assisted_approval");
    assert_eq!(judged["decisionContext"]["outcome"], "auto_approved");
    let pending = live
        .wait_for("the doubted request asks", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    approval(&pending, "Clear the build");
    assert!(
        pending.activities.iter().all(|activity| !matches!(
            activity,
            Activity::Approval { approval, .. }
                if approval.reason.as_deref() == Some("Read the library")
        )),
        "what the judge approved never asks"
    );
    live.shutdown().await;
}

#[tokio::test]
async fn leaving_auto_returns_copilot_to_manual_and_asks_despite_the_judge() {
    let copilot = on_permission_mode(
        "manual",
        r#"{"requestId":"stale","permissionRequest":{"kind":"read","path":"src/lib.rs","intention":"Read after leaving auto"},"assistedApprovalAssessment":{"status":"completed","recommendation":"approve"}}"#,
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-leave-auto",
        "Wait",
    )
    .await;
    live.client
        .update_approval_posture(
            live.session_id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::Ask,
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(permission_modes(&copilot), ["assisted", "manual"]);

    let pending = live
        .wait_for("the request asks under ask", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    approval(&pending, "Read after leaving auto");
    live.shutdown().await;
}

async fn native_response(fixture: &ScriptedCopilot, request_id: &str) -> Value {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let Some(request) = fixture.requests().into_iter().find(|request| {
                request["method"] == "session.permissions.handlePendingPermissionRequest"
                    && request["params"]["requestId"] == request_id
            }) {
                return request["params"].clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("native permission response arrives")
}

#[tokio::test]
async fn ask_projects_a_typed_command_and_native_completion_waits_for_decision_history() {
    let copilot = fixture(
        r#"      event tool tool.execution_start '{"toolCallId":"t1","toolName":"bash","arguments":{"command":"cd /srv/app && cargo check"}}'
      event p permission.requested '{"requestId":"p1","permissionRequest":{"kind":"shell","toolCallId":"t1","fullCommandText":"cd /srv/app && cargo check","intention":"Check the project","commands":[{"identifier":"cargo","readOnly":true}]}}'
"#,
        r#"      event done permission.completed '{"requestId":"p1","result":{"kind":"approved"},"toolCallId":"t1"}'
      event idle session.idle '{}'
"#,
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-approval-command",
        "Check",
    )
    .await;
    let pending = live
        .wait_for("Copilot Approval is pending", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let (id, subject) = approval(&pending, "Check the project");
    let ApprovalSubject::Command {
        command,
        cwd,
        actions,
    } = subject
    else {
        panic!("shell request was not a Command")
    };
    assert_eq!(
        (command.as_str(), cwd.as_deref()),
        ("cargo check", Some(std::path::Path::new("/srv/app"))),
        "a leading change of directory is where the approved command runs, not part of it"
    );
    assert_eq!(actions.len(), 1);
    let command_id = pending
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Command { id, .. } => Some(*id),
            _ => None,
        })
        .expect("the shell execution stands as a Command");
    assert_eq!(
        linked_activity(&pending, id),
        Some(command_id),
        "native toolCallId links the Approval to its Command"
    );

    live.client
        .submit_decision(live.session_id, id, Decision::Accept)
        .await
        .unwrap();
    let settled = live
        .wait_for("native completion follows durable Decision", |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
        })
        .await;
    assert!(settled.activities.iter().any(|activity| matches!(activity,
        Activity::Approval { approval, outcome: ApprovalOutcome::Decided, decision: Some(Decision::Accept), .. }
            if approval.id == id)));
    let response = native_response(&copilot, "p1").await;
    assert_eq!(response["result"]["kind"], "approve-once");
    live.shutdown().await;
}

/// The Tool row the Approval `id` links to.
fn linked_activity(
    snapshot: &shaman::protocol::SessionSnapshot,
    id: shaman::protocol::ApprovalId,
) -> Option<shaman::protocol::ActivityId> {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Approval {
                approval,
                tool_activity_id,
                ..
            } if approval.id == id => Some(*tool_activity_id),
            _ => None,
        })
        .expect("the Approval stands in the Transcript")
}

#[tokio::test]
async fn an_approval_for_a_tool_that_became_a_tool_call_links_to_it() {
    let copilot = fixture(
        r#"      event tool tool.execution_start '{"toolCallId":"tm","toolName":"docs-search","mcpServerName":"docs","mcpToolName":"search","arguments":{"query":"rust"}}'
      event p permission.requested '{"requestId":"p1","permissionRequest":{"kind":"mcp","toolCallId":"tm","serverName":"docs","toolName":"docs-search","toolTitle":"search","args":{"query":"rust"},"readOnly":true,"intention":"Search docs"}}'
"#,
        r#"      event done permission.completed '{"requestId":"p1","result":{"kind":"approved"},"toolCallId":"tm"}'
      event complete tool.execution_complete '{"toolCallId":"tm","success":true,"result":{"content":"3 results"}}'
      event idle session.idle '{}'
"#,
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-approval-tool-call",
        "Search the docs",
    )
    .await;
    let pending = live
        .wait_for("Copilot Approval is pending", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let (id, _) = approval(&pending, "Search docs");
    let tool_call_id = pending
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::ToolCall {
                id, status, name, ..
            } => {
                assert_eq!(*status, ActivityStatus::Active, "the gated Tool waits");
                assert_eq!(name, "search");
                Some(*id)
            }
            _ => None,
        })
        .expect("the MCP Tool's execution stands as a Tool Call");
    assert_eq!(
        linked_activity(&pending, id),
        Some(tool_call_id),
        "native toolCallId links the Approval to the Tool Call its Tool became"
    );

    live.client
        .submit_decision(live.session_id, id, Decision::Accept)
        .await
        .unwrap();
    let settled = live
        .wait_for("the approved Tool Call completes", |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
        })
        .await;
    assert!(settled.activities.iter().any(|activity| matches!(activity,
        Activity::ToolCall { id, status: ActivityStatus::Completed, output, .. }
            if *id == tool_call_id && output == "3 results")));
    live.shutdown().await;
}

#[tokio::test]
async fn an_approval_for_a_write_links_to_the_file_change_its_tool_became() {
    let copilot = fixture(
        r#"      event tool tool.execution_start '{"toolCallId":"te","toolName":"edit","arguments":{"path":"src/main.rs","old_str":"teh","new_str":"the"}}'
      event p permission.requested '{"requestId":"p1","permissionRequest":{"kind":"write","toolCallId":"te","fileName":"src/main.rs","diff":"-teh\n+the\n","intention":"Edit file"}}'
"#,
        r#"      event done permission.completed '{"requestId":"p1","result":{"kind":"approved"},"toolCallId":"te"}'
      event complete tool.execution_complete '{"toolCallId":"te","success":true,"result":{"content":"File src/main.rs updated with changes."}}'
      event idle session.idle '{}'
"#,
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-approval-file-change",
        "Fix the typo",
    )
    .await;
    let pending = live
        .wait_for("Copilot Approval is pending", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let (id, _) = approval(&pending, "Edit file");
    let file_change_id = pending
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::FileChange {
                id,
                status,
                changes,
                ..
            } => {
                assert_eq!(*status, ActivityStatus::Active, "the gated edit waits");
                assert_eq!(
                    changes,
                    &[FileChange::Update {
                        path: "src/main.rs".into(),
                        moved_to: None,
                    }]
                );
                Some(*id)
            }
            _ => None,
        })
        .expect("the edit stands as a File Change");
    assert_eq!(
        linked_activity(&pending, id),
        Some(file_change_id),
        "native toolCallId links the Approval to the File Change its Tool became"
    );

    live.client
        .submit_decision(live.session_id, id, Decision::Accept)
        .await
        .unwrap();
    let settled = live
        .wait_for("the approved edit completes", |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
        })
        .await;
    assert!(settled.activities.iter().any(|activity| matches!(activity,
        Activity::FileChange { id, status: ActivityStatus::Completed, .. } if *id == file_change_id)));
    assert!(
        !settled.activities.iter().any(|activity| matches!(
            activity,
            Activity::Command { .. } | Activity::ToolCall { .. }
        )),
        "the edit is recorded as its File Change alone: {:?}",
        settled.activities
    );
    live.shutdown().await;
}

#[tokio::test]
async fn native_permission_families_keep_their_typed_detail_and_all_decisions() {
    let requests = r#"      event p1 permission.requested '{"requestId":"write","permissionRequest":{"kind":"write","toolCallId":"tw","fileName":"src/main.rs","diff":"secret diff","intention":"Edit file"}}'
      event p2 permission.requested '{"requestId":"read","permissionRequest":{"kind":"read","toolCallId":"tr","path":"Cargo.toml","intention":"Read manifest"}}'
      event p3 permission.requested '{"requestId":"url","permissionRequest":{"kind":"url","toolCallId":"tu","url":"https://user:pass@[2001:db8::1]:8443/path","intention":"Fetch docs"}}'
      event p4 permission.requested '{"requestId":"mcp","permissionRequest":{"kind":"mcp","toolCallId":"tm","serverName":"docs","toolName":"search","args":{"query":"rust"},"intention":"Search docs"}}'
      event p5 permission.requested '{"requestId":"custom","permissionRequest":{"kind":"custom-tool","toolCallId":"tc","toolName":"deploy","input":{"region":"test"},"intention":"Run custom"}}'
      event p6 permission.requested '{"requestId":"future","permissionRequest":{"kind":"future-kind","toolCallId":"tf","payload":{"whole":true},"intention":"Use future"}}'
"#;
    let copilot = fixture(requests, "");
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-approval-families",
        "Use tools",
    )
    .await;
    let pending = live
        .wait_for("all native permission kinds arrive", |snapshot| {
            snapshot.pending_approvals.len() == 6
        })
        .await;
    assert!(
        matches!(approval(&pending, "Edit file").1, ApprovalSubject::FileChange { paths, .. } if paths == [std::path::PathBuf::from("src/main.rs")])
    );
    assert!(
        matches!(approval(&pending, "Read manifest").1, ApprovalSubject::Read { path } if path == *"Cargo.toml")
    );
    assert!(
        matches!(approval(&pending, "Fetch docs").1, ApprovalSubject::Network { host_or_url } if host_or_url.contains("2001:db8"))
    );
    assert!(
        matches!(approval(&pending, "Search docs").1, ApprovalSubject::OtherTool { name, input } if name == "MCP docs/search" && input["query"] == "rust")
    );
    assert!(
        matches!(approval(&pending, "Run custom").1, ApprovalSubject::OtherTool { name, input } if name == "deploy" && input["region"] == "test")
    );
    assert!(
        matches!(approval(&pending, "Use future").1, ApprovalSubject::OtherTool { name, input } if name == "future-kind" && input["payload"]["whole"] == true)
    );

    for (request, decision) in [
        ("Edit file", Decision::AcceptForSession),
        ("Read manifest", Decision::Decline),
        ("Fetch docs", Decision::AcceptForSession),
        ("Search docs", Decision::Accept),
        ("Run custom", Decision::AcceptForSession),
        ("Use future", Decision::Decline),
    ] {
        let id = approval(&pending, request).0;
        live.client
            .submit_decision(live.session_id, id, decision)
            .await
            .unwrap();
    }
    // ADR-0085: a write answered Accept for Session reaches Copilot as approved once while Shaman
    // keeps the write approval itself; every other kind still carries Copilot's session rule.
    assert_eq!(
        native_response(&copilot, "write").await["result"],
        serde_json::json!({"kind":"approve-once"})
    );
    assert_eq!(
        native_response(&copilot, "read").await["result"]["kind"],
        "reject"
    );
    assert_eq!(
        native_response(&copilot, "url").await["result"]["domain"],
        "[2001:db8::1]"
    );
    assert_eq!(
        native_response(&copilot, "mcp").await["result"]["kind"],
        "approve-once"
    );
    assert_eq!(
        native_response(&copilot, "custom").await["result"]["approval"],
        serde_json::json!({"kind":"custom-tool","toolName":"deploy"})
    );
    live.shutdown().await;
}

#[tokio::test]
async fn a_child_approval_outlives_parent_idle_and_child_completion_cannot_erase_its_decision() {
    let copilot = fixture(
        r#"      wait_for "$COPILOT_FIXTURE_RELEASE"
      agent_event s agent-1 subagent.started '{"toolCallId":"spawn","agentName":"worker","agentDisplayName":"Worker","agentDescription":"Do child work"}'
      agent_event p agent-1 permission.requested '{"requestId":"child","permissionRequest":{"kind":"read","toolCallId":"child-tool","path":"child.txt","intention":"Child read"}}'
      event idle session.idle '{}'
"#,
        r#"      agent_event done agent-1 permission.completed '{"requestId":"child","result":{"kind":"approved"},"toolCallId":"child-tool"}'
      agent_event settled agent-1 subagent.completed '{"toolCallId":"spawn","agentName":"worker","agentDisplayName":"Worker","durationMs":1}'
"#,
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-child-approval",
        "Delegate",
    )
    .await;
    copilot.release();
    let parent = live
        .wait_for("parent settles while child remains", |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
                && snapshot
                    .activities
                    .iter()
                    .any(|activity| matches!(activity, Activity::Subagent { .. }))
        })
        .await;
    let child_id = parent
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Subagent { session_id, .. } => Some(*session_id),
            _ => None,
        })
        .expect("child Session exists");
    let mut child_feed = live.client.subscribe_session(child_id).await.unwrap();
    let child = session_where(
        &live.client,
        &mut child_feed,
        child_id,
        "child Approval remains pending after parent idle",
        |snapshot| snapshot.pending_approvals.len() == 1,
    )
    .await;
    let id = child.pending_approvals[0];
    live.client
        .submit_decision(child_id, id, Decision::Accept)
        .await
        .unwrap();
    let child = session_where(
        &live.client,
        &mut child_feed,
        child_id,
        "child completion follows durable Decision",
        |snapshot| snapshot.turns[0].status == TurnStatus::Completed,
    )
    .await;
    assert!(child.activities.iter().any(|activity| matches!(activity,
        Activity::Approval { approval, outcome: ApprovalOutcome::Decided, decision: Some(Decision::Accept), .. }
            if approval.id == id)));
    live.shutdown().await;
}

#[tokio::test]
async fn allow_all_auto_approves_only_when_managed_policy_does_not_require_another_path() {
    let requests = r#"      event auto permission.requested '{"requestId":"auto","permissionRequest":{"kind":"read","path":"auto.txt","intention":"Automatic"}}'
      event managed permission.requested '{"requestId":"managed","permissionRequest":{"kind":"read","path":"managed.txt","intention":"Managed user","managedSettingsEnabled":true}}'
      event both permission.requested '{"requestId":"both","permissionRequest":{"kind":"read","path":"both.txt","intention":"Managed settings win","managedSettingsEnabled":true,"managedApprovalRequired":true}}'
      event external permission.requested '{"requestId":"external","permissionRequest":{"kind":"read","path":"external.txt","intention":"Managed authority","managedApprovalRequired":true}}'
"#;
    let copilot = fixture(requests, "");
    let mut live = LiveTurn::start_configured(
        CopilotRuntime::new(copilot.executable()),
        "copilot-allow-all-managed",
        "Use managed tools",
        r#"{"provider":{"copilot":{"permissions":"allowAll"}}}"#,
    )
    .await;
    let pending = live
        .wait_for("managed settings requests reach the user", |snapshot| {
            snapshot.pending_approvals.len() == 2
        })
        .await;
    let auto = native_response(&copilot, "auto").await;
    assert_eq!(auto["result"]["kind"], "approve-once");
    assert!(
        copilot.requests().iter().all(|request| {
            request["method"] != "session.permissions.handlePendingPermissionRequest"
                || request["params"]["requestId"] != "external"
        }),
        "managedApprovalRequired is left for the managed authority"
    );
    for reason in ["Managed user", "Managed settings win"] {
        let id = approval(&pending, reason).0;
        live.client
            .submit_decision(live.session_id, id, Decision::Decline)
            .await
            .unwrap();
    }
    live.shutdown().await;
}

#[tokio::test]
async fn decline_and_interrupt_delivers_rejection_before_shaman_interrupts_the_turn() {
    let arms =
        conversation_arms().replace(&permission_decision_arm(), &permission_response_arm(""));
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}{}",
        arms,
        send_arm(
            r#"      event p permission.requested '{"requestId":"stop","permissionRequest":{"kind":"shell","toolCallId":"t-stop","fullCommandText":"danger","intention":"Stop this"}}'
"#
        ),
        abort_arm(
            r#"      event idle session.idle '{"aborted":true}'
"#
        ),
    ));
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-decline-interrupt",
        "Try then stop",
    )
    .await;
    let pending = live
        .wait_for("Approval is pending", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let id = pending.pending_approvals[0];
    live.client
        .submit_decision(live.session_id, id, Decision::DeclineAndInterrupt)
        .await
        .unwrap();
    let interrupted = live
        .wait_for("Turn is interrupted", |snapshot| {
            snapshot.turns[0].status != TurnStatus::Active
        })
        .await;
    assert_eq!(interrupted.turns[0].status, TurnStatus::Interrupted);
    assert!(interrupted.activities.iter().any(|activity| matches!(activity,
        Activity::Approval { approval, outcome: ApprovalOutcome::Decided, decision: Some(Decision::DeclineAndInterrupt), .. }
            if approval.id == id)));
    let methods = copilot
        .requests()
        .into_iter()
        .filter_map(|request| request["method"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let rejected = methods
        .iter()
        .position(|method| method == "session.permissions.handlePendingPermissionRequest")
        .unwrap();
    let aborted = methods
        .iter()
        .position(|method| method == "session.abort")
        .unwrap();
    assert!(
        rejected < aborted,
        "native rejection precedes Shaman's interrupt"
    );
    assert_eq!(
        native_response(&copilot, "stop").await["result"]["kind"],
        "reject"
    );
    live.shutdown().await;
}

#[tokio::test]
async fn bounded_history_does_not_change_the_native_session_approval() {
    let identifier = "native-secret-command".repeat(5_000);
    let request = format!(
        "      event p permission.requested '{}'\n",
        serde_json::json!({
            "requestId":"large",
            "permissionRequest":{
                "kind":"shell",
                "toolCallId":"large-tool",
                "fullCommandText":identifier,
                "intention":"Large command",
                "commands":[{"identifier":identifier,"readOnly":false}]
            }
        })
    );
    let copilot = fixture(&request, "");
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-bounded-native-approval",
        "Run large command",
    )
    .await;
    let pending = live
        .wait_for("bounded Approval arrives", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let (id, truncated) = pending
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Approval {
                approval,
                detail_truncated,
                ..
            } => Some((approval.id, *detail_truncated)),
            _ => None,
        })
        .unwrap();
    assert!(truncated);
    live.client
        .submit_decision(live.session_id, id, Decision::AcceptForSession)
        .await
        .unwrap();
    assert_eq!(
        native_response(&copilot, "large").await["result"]["approval"]["commandIdentifiers"][0],
        identifier
    );
    live.shutdown().await;
}

#[tokio::test]
async fn repeated_tool_identity_keeps_callbacks_distinct_and_native_completion_withdraws_one() {
    let copilot = fixture(
        r#"      event first permission.requested '{"requestId":"first","permissionRequest":{"kind":"read","toolCallId":"shared","path":"one","intention":"First"}}'
      event second permission.requested '{"requestId":"second","permissionRequest":{"kind":"read","toolCallId":"shared","path":"two","intention":"Second"}}'
      wait_for "$COPILOT_FIXTURE_RELEASE"
      event done permission.completed '{"requestId":"first","result":{"kind":"cancelled"},"toolCallId":"shared"}'
"#,
        "",
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-callback-identity",
        "Request twice",
    )
    .await;
    let pending = live
        .wait_for("both callbacks remain distinct", |snapshot| {
            snapshot.pending_approvals.len() == 2
        })
        .await;
    let first = approval(&pending, "First").0;
    let second = approval(&pending, "Second").0;
    assert_ne!(first, second);
    copilot.release();
    let withdrawn = live.wait_for("only completed callback is withdrawn", |snapshot| {
        snapshot.pending_approvals == [second]
            && snapshot.activities.iter().any(|activity| matches!(activity,
                Activity::Approval { approval, outcome: ApprovalOutcome::Withdrawn, .. } if approval.id == first))
    }).await;
    assert_eq!(withdrawn.pending_approvals, [second]);
    live.shutdown().await;
}

#[tokio::test]
async fn an_already_resolved_native_callback_withdraws_instead_of_becoming_retryable() {
    let false_arm = r#"    *'"method":"session.permissions.handlePendingPermissionRequest"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"success":false}}'
      ;;
"#;
    let arms = conversation_arms().replace(&permission_decision_arm(), false_arm);
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}",
        arms,
        send_arm(
            r#"      event p permission.requested '{"requestId":"stale","permissionRequest":{"kind":"read","path":"gone","intention":"Stale"}}'
"#
        ),
    ));
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-stale-approval",
        "Ask",
    )
    .await;
    let pending = live
        .wait_for("Approval is pending", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let id = pending.pending_approvals[0];
    let error = live
        .client
        .submit_decision(live.session_id, id, Decision::Accept)
        .await
        .expect_err("already-resolved native request is refused");
    assert!(
        error
            .to_string()
            .contains("Approval was already resolved and is no longer available"),
        "the public error reports the definite native outcome: {error}"
    );
    live.wait_for("stale native callback is unavailable", |snapshot| {
        snapshot.pending_approvals.is_empty()
            && snapshot.activities.iter().any(|activity| matches!(activity,
                Activity::Approval { approval, outcome: ApprovalOutcome::Withdrawn, .. } if approval.id == id))
    }).await;
    live.shutdown().await;
}

#[tokio::test]
async fn beginning_a_copilot_session_under_allow_all_approves_from_first_turn_and_survives_restart_until_reset()
 {
    use crate::copilot_integration::support::{connect, resume_session_arm, skills_reload_arm};
    use shaman::{
        protocol::{
            ApprovalPostureApplication, ExecutionDirectory, SessionApprovalPosture, SettingMutation,
        },
        server::ServerConfig,
    };
    use std::sync::Arc;

    let timeline = r#"      sends=$(( ${sends:-0} + 1 ))
      event "req-$sends" permission.requested '{"requestId":"req-'"$sends"'","permissionRequest":{"kind":"read","path":"file.txt","intention":"Read under posture"}}'
"#;
    let arms = format!(
        "{}{}{}{}",
        resume_session_arm(),
        skills_reload_arm(),
        conversation_arms().replace(
            &permission_decision_arm(),
            &permission_response_arm("      event \"idle-$sends\" session.idle '{}'\n"),
        ),
        send_arm(timeline),
    );
    let copilot = ScriptedCopilot::new(&arms);
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "copilot-begin-under-posture")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .unwrap();
    let client = connect(state.path(), "copilot-begin-under-posture").await;

    let pinned = ApprovalPosture::Copilot {
        permissions: CopilotPermissions::AllowAll,
    };
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "Start under allowAll".into(),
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

    // First turn auto-approves immediately under allowAll without waiting on a user decision.
    let first_response = native_response(&copilot, "req-1").await;
    assert_eq!(first_response["result"]["kind"], "approve-once");
    let first_settled = settled_session(&client, session_id, 0).await;
    assert!(first_settled.pending_approvals.is_empty());

    // Change Copilot Setting to Ask and restart; the resumed Session keeps allowAll.
    client
        .mutate_setting(SettingMutation::ProviderCopilotPermissions {
            value: Some(CopilotPermissions::Ask),
        })
        .await
        .unwrap();
    server.shutdown().await.unwrap();

    let restarted = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "copilot-begin-under-posture")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .unwrap();
    let client = connect(state.path(), "copilot-begin-under-posture").await;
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
                    text: "Second turn after restart".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    let resumed_settled = settled_session(&client, session_id, 1).await;
    assert!(
        resumed_settled.pending_approvals.is_empty(),
        "second turn after restart still auto-approved under allowAll"
    );

    // Resetting drops the override and follows Copilot's Ask Setting again.
    let reset = client
        .update_approval_posture(session_id, UpdateApprovalPostureRequest { posture: None })
        .await
        .unwrap();
    assert_eq!(
        reset,
        SessionApprovalPosture {
            value: ApprovalPosture::Copilot {
                permissions: CopilotPermissions::Ask,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        }
    );
    client
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Third turn after reset".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    let mut feed = client.subscribe_session(session_id).await.unwrap();
    let pending = session_where(
        &client,
        &mut feed,
        session_id,
        "pending approval",
        |snapshot| snapshot.pending_approvals.len() == 1,
    )
    .await;
    assert_eq!(pending.pending_approvals.len(), 1);
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn copilot_server_refuses_mismatched_or_unknown_posture_without_creating_a_session() {
    use serde_json::json;
    use shaman::protocol::{
        AgentSelection, ClaudePermissionMode, ExecutionDirectory, ModelId, ProviderId,
        SessionError, SessionErrorCode, TOO_OLD_FOR_THIS,
    };

    let copilot = ScriptedCopilot::new(&format!("{}{}", conversation_arms(), send_arm("")));
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (server, client) = hosting(&copilot, "copilot-begin-posture-refusal", state.path()).await;
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();
    let wrong = ApprovalPosture::Claude {
        permission_mode: ClaudePermissionMode::AcceptEdits,
    };

    for selection in [
        Some(AgentSelection {
            provider: ProviderId::new("copilot"),
            model: ModelId::new("gpt-5"),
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
                execution_directory: ExecutionDirectory {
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
            "approval_posture": { "provider": "copilot", "permissions": "yolo" },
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
        !copilot
            .methods()
            .iter()
            .any(|method| method == "session.create"),
        "Copilot never opened a Session"
    );
    server.shutdown().await.unwrap();
}

/// ADR-0085: a write Approval links to its File Change while that row already holds its proposed
/// diff; answering Accept for Session forwards `approve-once` to Copilot so every later write
/// still asks with its whole diff, Shaman auto-approves later writes (including a native
/// Subagent's) without surfacing an Approval, a cut completion preserves the proposed whole diff,
/// and non-write requests still ask the reader.
#[tokio::test]
async fn accept_for_session_on_write_keeps_approval_for_writes_and_subagents_and_preserves_whole_diffs()
 {
    let arms = conversation_arms().replace(
        &permission_decision_arm(),
        r#"    *'"method":"session.permissions.handlePendingPermissionRequest"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"success":true}}'
      case "$body" in
        *'"requestId":"req-w1"'*)
          event pc1 permission.completed '{"requestId":"req-w1","result":{"kind":"approved"},"toolCallId":"tw1"}'
          event tc1 tool.execution_complete '{"toolCallId":"tw1","success":true,"result":{"content":"Updated","detailedContent":"\ndiff --git a/notes.txt b/notes.txt\nindex 0000000..0000000 100644\n--- a/notes.txt\n+++ b/notes.txt\n@@ -1,3 +1,3 @@\n a\n-old\n+new\n c\n"}}'
          event ts2 tool.execution_start '{"toolCallId":"tw2","toolName":"create","arguments":{"path":"wide.txt","file_text":"line 1\nline 2\n"}}'
          event pr2 permission.requested '{"requestId":"req-w2","permissionRequest":{"kind":"write","toolCallId":"tw2","fileName":"wide.txt","intention":"Create file","diff":"\ndiff --git a/wide.txt b/wide.txt\ncreate file mode 100644\n--- a/dev/null\n+++ b/wide.txt\n@@ -1,0 +1,2 @@\n+line 1\n+line 2\n"}}'
          ;;
        *'"requestId":"req-w2"'*)
          event pc2 permission.completed '{"requestId":"req-w2","result":{"kind":"approved"},"toolCallId":"tw2"}'
          event tc2 tool.execution_complete '{"toolCallId":"tw2","success":true,"result":{"content":"Created","detailedContent":"\ndiff --git a/wide.txt b/wide.txt\n--- a/dev/null\n+++ b/wide.txt\n@@ -1,0 +1,2 @@\n+line 1\n\n[Truncated \u2014 full output (22.9 KB) temporarily saved to /tmp/fake-copilot-out.txt]"},"fileEdits":[{"path":"wide.txt","kind":"create"}],"toolTelemetry":{"metrics":{"linesAdded":2,"linesRemoved":0}}}'
          agent_event sub_s sub-1 subagent.started '{"toolCallId":"spawn-sub","agentName":"worker","agentDisplayName":"Worker","agentDescription":"Write child file"}'
          agent_event sub_ts sub-1 tool.execution_start '{"toolCallId":"sub-w1","toolName":"create","arguments":{"path":"sub.txt","file_text":"from sub\n"}}'
          agent_event sub_pr sub-1 permission.requested '{"requestId":"req-sub","permissionRequest":{"kind":"write","toolCallId":"sub-w1","fileName":"sub.txt","intention":"Create sub file","diff":"\ndiff --git a/sub.txt b/sub.txt\ncreate file mode 100644\n--- a/dev/null\n+++ b/sub.txt\n@@ -1,0 +1,1 @@\n+from sub\n"}}'
          ;;
        *'"requestId":"req-sub"'*)
          agent_event sub_pc sub-1 permission.completed '{"requestId":"req-sub","result":{"kind":"approved"},"toolCallId":"sub-w1"}'
          agent_event sub_tc sub-1 tool.execution_complete '{"toolCallId":"sub-w1","success":true,"result":{"content":"Created","detailedContent":"\ndiff --git a/sub.txt b/sub.txt\ncreate file mode 100644\n--- a/dev/null\n+++ b/sub.txt\n@@ -1,0 +1,1 @@\n+from sub\n"}}'
          agent_event sub_done sub-1 subagent.completed '{"toolCallId":"spawn-sub","agentName":"worker","agentDisplayName":"Worker","durationMs":1}'
          event ts_sh tool.execution_start '{"toolCallId":"tsh","toolName":"bash","arguments":{"command":"echo hi"}}'
          event pr_sh permission.requested '{"requestId":"req-sh","permissionRequest":{"kind":"shell","toolCallId":"tsh","fullCommandText":"echo hi","intention":"Run shell","commands":[{"identifier":"echo","readOnly":true}]}}'
          ;;
        *'"requestId":"req-sh"'*)
          event pc_sh permission.completed '{"requestId":"req-sh","result":{"kind":"rejected"},"toolCallId":"tsh"}'
          event tc_sh tool.execution_complete '{"toolCallId":"tsh","success":false,"result":{"content":"Denied"}}'
          event idle session.idle '{}'
          ;;
      esac
      ;;
"#,
    );
    let copilot = ScriptedCopilot::new(&format!(
        "{}{}",
        arms,
        send_arm(
            r#"      event ts1 tool.execution_start '{"toolCallId":"tw1","toolName":"edit","arguments":{"path":"notes.txt","old_str":"old","new_str":"new"}}'
      event pr1 permission.requested '{"requestId":"req-w1","permissionRequest":{"kind":"write","toolCallId":"tw1","fileName":"notes.txt","intention":"Edit file","diff":"\ndiff --git a/notes.txt b/notes.txt\nindex 0000000..0000000 100644\n--- a/notes.txt\n+++ b/notes.txt\n@@ -1,3 +1,3 @@\n a\n-old\n+new\n c\n"}}'
"#
        ),
    ));
    let mut live = LiveTurn::start_configured(
        CopilotRuntime::new(copilot.executable()),
        "copilot-kept-write-approval",
        "Edit files",
        r#"{"provider":{"copilot":{"permissions":"ask"}}}"#,
    )
    .await;

    let pending = live
        .wait_for("first write Approval is pending", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    let (write_approval_id, _) = approval(&pending, "Edit file");
    let first_fc_id =
        linked_activity(&pending, write_approval_id).expect("write Approval links to File Change");
    // Proposed diff is already stored before the reader answers the Approval.
    let proposed = live
        .client
        .file_change_diffs(live.session_id, first_fc_id)
        .await
        .unwrap();
    assert_eq!(proposed.files.len(), 1);
    assert_eq!(
        proposed.files[0].patch,
        "--- a/notes.txt\n+++ b/notes.txt\n@@ -1,3 +1,3 @@\n a\n-old\n+new\n c\n"
    );

    // Answer Accept for Session on the write.
    live.client
        .submit_decision(
            live.session_id,
            write_approval_id,
            Decision::AcceptForSession,
        )
        .await
        .unwrap();
    assert_eq!(
        native_response(&copilot, "req-w1").await["result"],
        serde_json::json!({"kind": "approve-once"}),
        "Accept for Session on a write reaches Copilot as approve-once"
    );

    // Both the second write and the native Subagent's write are auto-approved with no Approval
    // reaching the reader, while the shell command still asks.
    let shell_pending = live
        .wait_for(
            "shell request asks while later writes auto-approved",
            |snapshot| {
                snapshot.pending_approvals.len() == 1
                    && snapshot.activities.iter().any(|activity| {
                        matches!(
                            activity,
                            Activity::Approval { approval, outcome: ApprovalOutcome::Pending, .. }
                                if approval.reason.as_deref() == Some("Run shell")
                        )
                    })
            },
        )
        .await;
    assert_eq!(
        native_response(&copilot, "req-w2").await["result"]["kind"],
        "approve-once"
    );
    assert_eq!(
        native_response(&copilot, "req-sub").await["result"]["kind"],
        "approve-once"
    );
    let (shell_id, _) = approval(&shell_pending, "Run shell");
    live.client
        .submit_decision(live.session_id, shell_id, Decision::Decline)
        .await
        .unwrap();

    let settled = live
        .wait_for("Turn settles", |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
        })
        .await;

    // Only the initial write and the shell ever surfaced as Approvals on the parent Session.
    let approval_reasons: Vec<_> = settled
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Approval { approval, .. } => approval.reason.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(approval_reasons, ["Edit file", "Run shell"]);

    // The second write's cut completion preserved its whole proposed diff.
    let wide_fc_id = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::FileChange { id, changes, .. }
                if changes
                    == &[FileChange::Add {
                        path: "wide.txt".into(),
                    }] =>
            {
                Some(*id)
            }
            _ => None,
        })
        .expect("second write File Change exists");
    let wide_diffs = live
        .client
        .file_change_diffs(live.session_id, wide_fc_id)
        .await
        .unwrap();
    assert_eq!(wide_diffs.files.len(), 1);
    assert_eq!(
        wide_diffs.files[0].patch,
        "--- /dev/null\n+++ b/wide.txt\n@@ -1,0 +1,2 @@\n+line 1\n+line 2\n"
    );

    // The native Subagent had no Approval and kept its whole diff on its child Session.
    let child_id = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Subagent { session_id, .. } => Some(*session_id),
            _ => None,
        })
        .expect("native Subagent Session exists");
    let child = live.client.read_session(child_id).await.unwrap();
    assert!(
        !child
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Approval { .. })),
        "native Subagent write auto-approved with no Approval: {:?}",
        child.activities
    );
    let sub_fc_id = child
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::FileChange { id, changes, .. }
                if changes
                    == &[FileChange::Add {
                        path: "sub.txt".into(),
                    }] =>
            {
                Some(*id)
            }
            _ => None,
        })
        .expect("child File Change exists");
    let sub_diffs = live
        .client
        .file_change_diffs(child_id, sub_fc_id)
        .await
        .unwrap();
    assert_eq!(sub_diffs.files.len(), 1);
    assert_eq!(
        sub_diffs.files[0].patch,
        "--- /dev/null\n+++ b/sub.txt\n@@ -1,0 +1,1 @@\n+from sub\n"
    );

    live.shutdown().await;
}

/// ADR-0085: an Approval already pending when another write is accepted for the Session stays the
/// reader's, a managed policy demanding a person's decision still reaches the reader, and changing
/// the Approval Posture (including to Auto with a doubting judge and back to Ask) leaves the kept
/// write approval standing.
#[tokio::test]
async fn kept_write_approval_respects_managed_policy_pending_approvals_and_posture_changes() {
    let arms = conversation_arms().replace(
        &permission_decision_arm(),
        r#"    *'"method":"session.permissions.handlePendingPermissionRequest"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"success":true}}'
      case "$body" in
        *'"requestId":"req-w1"'*)
          event pr_mu permission.requested '{"requestId":"req-managed-user","permissionRequest":{"kind":"write","fileName":"m1.txt","intention":"Managed user write","managedSettingsEnabled":true}}'
          event pr_ma permission.requested '{"requestId":"req-managed-auth","permissionRequest":{"kind":"write","fileName":"m2.txt","intention":"Managed authority write","managedApprovalRequired":true}}'
          ;;
      esac
      ;;
"#,
    );
    let mode_arm = r#"    *'"method":"session.permissions.setMode"'*'"mode":"assisted"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"mode":"assisted","success":true}}'
      event pr_auto permission.requested '{"requestId":"req-under-auto","permissionRequest":{"kind":"write","fileName":"auto.txt","intention":"Write under Auto"},"assistedApprovalAssessment":{"status":"completed","recommendation":"requireApproval","rationale":"Judge doubts"}}'
      ;;
    *'"method":"session.permissions.setMode"'*'"mode":"manual"'*)
      manual_calls=$(( ${manual_calls:-0} + 1 ))
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"mode":"manual","success":true}}'
      if [ "$manual_calls" -ge 2 ]; then
        event pr_ask permission.requested '{"requestId":"req-back-under-ask","permissionRequest":{"kind":"write","fileName":"ask.txt","intention":"Write back under Ask"}}'
      fi
      ;;
"#;
    let copilot = ScriptedCopilot::new(&format!(
        "{mode_arm}{}{}",
        arms,
        send_arm(
            r#"      event pr1 permission.requested '{"requestId":"req-w1","permissionRequest":{"kind":"write","fileName":"a.txt","intention":"First write"}}'
      event pr2 permission.requested '{"requestId":"req-already-pending","permissionRequest":{"kind":"write","fileName":"b.txt","intention":"Already pending write"}}'
"#
        ),
    ));
    let mut live = LiveTurn::start_configured(
        CopilotRuntime::new(copilot.executable()),
        "copilot-kept-write-guards",
        "Write several files",
        r#"{"provider":{"copilot":{"permissions":"ask"}}}"#,
    )
    .await;

    let both_pending = live
        .wait_for("both initial writes are pending", |snapshot| {
            snapshot.pending_approvals.len() == 2
        })
        .await;
    let (first_id, _) = approval(&both_pending, "First write");
    let (already_pending_id, _) = approval(&both_pending, "Already pending write");

    // Accepting the first write for the Session must NOT retroactively decide the already-pending
    // write, and the subsequent managed-settings write must still reach the reader.
    live.client
        .submit_decision(live.session_id, first_id, Decision::AcceptForSession)
        .await
        .unwrap();

    let after_managed = live
        .wait_for(
            "already-pending and managed writes are both pending",
            |snapshot| {
                snapshot.pending_approvals.len() == 2
                    && snapshot.pending_approvals.contains(&already_pending_id)
                    && snapshot.activities.iter().any(|activity| {
                        matches!(
                            activity,
                            Activity::Approval { approval, outcome: ApprovalOutcome::Pending, .. }
                                if approval.reason.as_deref() == Some("Managed user write")
                        )
                    })
            },
        )
        .await;
    assert!(
        copilot.requests().iter().all(|request| {
            request["method"] != "session.permissions.handlePendingPermissionRequest"
                || request["params"]["requestId"] != "req-managed-auth"
        }),
        "managedApprovalRequired write is never auto-approved"
    );

    let (managed_id, _) = approval(&after_managed, "Managed user write");
    live.client
        .submit_decision(live.session_id, already_pending_id, Decision::Accept)
        .await
        .unwrap();
    live.client
        .submit_decision(live.session_id, managed_id, Decision::Decline)
        .await
        .unwrap();

    // Switching to Auto (where the judge says requireApproval) leaves the kept write approval
    // standing and auto-approves the write.
    live.client
        .update_approval_posture(
            live.session_id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::Auto,
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        native_response(&copilot, "req-under-auto").await["result"]["kind"],
        "approve-once"
    );

    // Switching back to Ask still leaves the kept write approval standing.
    live.client
        .update_approval_posture(
            live.session_id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Copilot {
                    permissions: CopilotPermissions::Ask,
                }),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        native_response(&copilot, "req-back-under-ask").await["result"]["kind"],
        "approve-once"
    );

    let current = live.client.read_session(live.session_id).await.unwrap();
    assert!(
        current.pending_approvals.is_empty(),
        "no Approval reached the reader for writes after posture changes"
    );
    live.shutdown().await;
}

/// ADR-0085: the kept write approval lasts only while the Server holds that Copilot session open
/// and is not persisted; after a Server restart and session resume, the next write asks again.
#[tokio::test]
async fn kept_write_approval_is_not_stored_and_asks_again_after_restart() {
    use crate::copilot_integration::support::{connect, resume_session_arm, skills_reload_arm};
    use shaman::{
        protocol::{ExecutionDirectory, SettingMutation},
        server::ServerConfig,
    };
    use std::sync::Arc;

    let arms = format!(
        "{}{}{}{}",
        resume_session_arm(),
        skills_reload_arm(),
        conversation_arms().replace(
            &permission_decision_arm(),
            r#"    *'"method":"session.permissions.handlePendingPermissionRequest"'*)
      reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"success":true}}'
      case "$body" in
        *'"requestId":"req-1"'*)
          event p2 permission.requested '{"requestId":"req-2","permissionRequest":{"kind":"write","fileName":"second.txt","intention":"Second write"}}'
          ;;
        *'"requestId":"req-2"'*)
          event idle1 session.idle '{}'
          ;;
      esac
      ;;
"#,
        ),
        send_arm(
            r#"      case "$body" in
        *'"Second turn after restart"'*)
          event p3 permission.requested '{"requestId":"req-after-restart","permissionRequest":{"kind":"write","fileName":"third.txt","intention":"Write after restart"}}'
          ;;
        *)
          event p1 permission.requested '{"requestId":"req-1","permissionRequest":{"kind":"write","fileName":"first.txt","intention":"First write"}}'
          ;;
      esac
"#
        ),
    );
    let copilot = ScriptedCopilot::new(&arms);
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();

    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "copilot-write-approval-restart")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .unwrap();
    let client = connect(state.path(), "copilot-write-approval-restart").await;
    client
        .mutate_setting(SettingMutation::ProviderCopilotPermissions {
            value: Some(CopilotPermissions::Ask),
        })
        .await
        .unwrap();

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "First turn".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let session_id = created.session.id;
    let mut feed = client.subscribe_session(session_id).await.unwrap();
    let pending = session_where(
        &client,
        &mut feed,
        session_id,
        "first write asks",
        |snapshot| snapshot.pending_approvals.len() == 1,
    )
    .await;
    let (first_id, _) = approval(&pending, "First write");
    client
        .submit_decision(session_id, first_id, Decision::AcceptForSession)
        .await
        .unwrap();
    let settled = settled_session(&client, session_id, 0).await;
    assert!(
        settled.pending_approvals.is_empty(),
        "second write in the same open session was auto-approved"
    );
    drop(feed);
    server.shutdown().await.unwrap();

    // Restart the Server: the resumed Copilot session starts fresh with no kept write approval.
    let restarted = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "copilot-write-approval-restart")
            .unwrap()
            .with_config_dir(config.path()),
        Arc::new(CopilotRuntime::new(copilot.executable())),
    )
    .await
    .unwrap();
    let client = connect(state.path(), "copilot-write-approval-restart").await;
    let mut feed = client.subscribe_session(session_id).await.unwrap();
    client
        .admit_prompt(
            session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Second turn after restart".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    let asked_again = session_where(
        &client,
        &mut feed,
        session_id,
        "write after restart asks again",
        |snapshot| snapshot.pending_approvals.len() == 1,
    )
    .await;
    approval(&asked_again, "Write after restart");
    drop(feed);
    restarted.shutdown().await.unwrap();
}

/// ADR-0085: an unasked write whose completion ends in Copilot's `[Truncated — …]` line gives no
/// file a patch and no "too large" reason; a single-file call keeps line counts from telemetry,
/// and a multi-file call keeps neither patch nor counts.
#[tokio::test]
async fn unasked_cut_completion_keeps_telemetry_counts_for_single_file_and_nothing_for_multiple() {
    let copilot = fixture(
        r#"      event s1 tool.execution_start '{"toolCallId":"cut-one","toolName":"apply_patch","arguments":"*** Begin Patch\n*** Delete File: over.txt\n*** End Patch\n"}'
      event c1 tool.execution_complete '{"toolCallId":"cut-one","success":true,"fileEdits":[{"path":"over.txt","kind":"delete"}],"toolTelemetry":{"metrics":{"linesAdded":0,"linesRemoved":420}},"result":{"content":"Deleted 1 file(s)","detailedContent":"\ndiff --git a/over.txt b/dev/null\n--- a/over.txt\n+++ b/dev/null\n@@ -1,420 +0,0 @@\n-row 1\n\n[Truncated \u2014 full output (21.2 KB) temporarily saved to /tmp/unasked-cut-1.txt]"}}'
      event s2 tool.execution_start '{"toolCallId":"cut-many","toolName":"apply_patch","arguments":"*** Begin Patch\n*** Delete File: part-a.txt\n*** Delete File: part-b.txt\n*** End Patch\n"}'
      event c2 tool.execution_complete '{"toolCallId":"cut-many","success":true,"fileEdits":[{"path":"part-a.txt","kind":"delete"},{"path":"part-b.txt","kind":"delete"}],"toolTelemetry":{"metrics":{"linesAdded":0,"linesRemoved":480}},"result":{"content":"Deleted 2 file(s)","detailedContent":"\ndiff --git a/part-a.txt b/dev/null\n--- a/part-a.txt\n+++ b/dev/null\n@@ -1,2 +0,0 @@\n-a\n-b\n\n[Truncated \u2014 full output (24.9 KB) temporarily saved to /tmp/unasked-cut-2.txt]"}}'
      event idle session.idle '{}'
"#,
        "",
    );
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-unasked-cut-completions",
        "Delete files",
    )
    .await;

    let settled = live
        .wait_for("Turn settles", |snapshot| {
            snapshot.turns[0].status == TurnStatus::Completed
        })
        .await;

    let (one_id, one_summary) = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::FileChange {
                id,
                changes,
                diff_summary,
                ..
            } if changes
                == &[FileChange::Delete {
                    path: "over.txt".into(),
                }] =>
            {
                Some((*id, diff_summary.clone()))
            }
            _ => None,
        })
        .expect("single-file cut File Change exists");
    let one_summary = one_summary.expect("single-file cut keeps telemetry counts");
    assert_eq!(one_summary.files.len(), 1);
    let file_summary = &one_summary.files[0];
    assert_eq!(file_summary.path(), std::path::Path::new("over.txt"));
    assert!(!file_summary.is_kept());
    assert_eq!(file_summary.reason_not_kept(), None);
    assert_eq!((file_summary.added(), file_summary.removed()), (0, 420));
    assert!(
        live.client
            .file_change_diffs(live.session_id, one_id)
            .await
            .unwrap()
            .files
            .is_empty()
    );

    let (many_id, many_summary) = settled
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::FileChange {
                id,
                changes,
                diff_summary,
                ..
            } if changes.len() == 2 => Some((*id, diff_summary.clone())),
            _ => None,
        })
        .expect("multi-file cut File Change exists");
    assert_eq!(
        many_summary, None,
        "multi-file cut completion keeps no diff and no counts"
    );
    assert!(
        live.client
            .file_change_diffs(live.session_id, many_id)
            .await
            .unwrap()
            .files
            .is_empty()
    );

    live.shutdown().await;
}
