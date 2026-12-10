use crate::tui_rendering::support::{
    connected_application, left_click_at, point_at, rendered_application_buffer,
    rendered_application_rows_at, rendered_row, selected_session_snapshot, text_position,
    type_terminal_text, workspace_dir,
};
use shaman::{
    protocol::{
        AgentSelection, ApprovalPosture, CodexApprovalPolicy, CodexSandboxMode, ModelId,
        ProviderId, SessionApprovalPosture, SessionId,
    },
    tui::{ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId},
};

#[test]
fn cycle_and_picker_use_the_typed_approval_posture_without_losing_the_draft() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let session_id = SessionId::new();
    let mut snapshot = selected_session_snapshot(
        session_id,
        workspace.path(),
        AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-test"),
            options: Vec::new(),
        },
    );
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        },
        pinned: true,
        application: shaman::protocol::ApprovalPostureApplication::Applied,
        clamped: false,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    type_terminal_text(&mut application, "draft survives posture changes");

    let frame = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(!frame.contains("Approval posture:"), "{frame}");
    assert!(!frame.contains("on-request"), "{frame}");
    assert!(!frame.contains("workspace-write"), "{frame}");

    let transition = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ApprovalPostureCycle,
        )))
        .unwrap();
    assert_eq!(
        transition,
        ApplicationTransition::UpdateApprovalPosture {
            session: shaman::protocol::SessionReference::new(
                shaman::protocol::Outlook::Local,
                session_id
            ),
            request: shaman::protocol::UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::Never,
                    sandbox_mode: CodexSandboxMode::WorkspaceWrite,
                }),
            },
        }
    );

    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ApprovalPostureOpen,
        )))
        .unwrap();
    let picker = rendered_application_rows_at(&application, 80, 24).join("\n");
    for choice in [
        "Approval policy: untrusted",
        "Approval policy: on-request",
        "Approval policy: never",
        "Sandbox: read-only",
        "Sandbox: workspace-write",
        "Sandbox: danger-full-access",
        "Follow server settings (reset)",
    ] {
        assert!(picker.contains(choice), "missing {choice}: {picker}");
    }
    assert!(
        picker.contains("draft survives posture changes"),
        "{picker}"
    );

    for _ in 0..5 {
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::ApprovalPostureNext,
            )))
            .unwrap();
    }
    let short_picker = rendered_application_rows_at(&application, 80, 12).join("\n");
    assert!(
        short_picker.contains("Follow server settings (reset)"),
        "the focused reset remains visible in a short picker: {short_picker}"
    );
    assert_eq!(
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::ApprovalPostureSelect,
            )))
            .unwrap(),
        ApplicationTransition::UpdateApprovalPosture {
            session: shaman::protocol::SessionReference::new(
                shaman::protocol::Outlook::Local,
                session_id
            ),
            request: shaman::protocol::UpdateApprovalPostureRequest { posture: None },
        }
    );
    let frame = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(frame.contains("draft survives posture changes"), "{frame}");
}

#[test]
fn a_subagents_inherited_posture_has_no_independent_controls() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let session_id = SessionId::new();
    let mut snapshot = selected_session_snapshot(
        session_id,
        workspace.path(),
        AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("claude-test"),
            options: Vec::new(),
        },
    );
    snapshot.session.parent = Some(SessionId::new());
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: shaman::protocol::ClaudePermissionMode::DontAsk,
        },
        pinned: true,
        application: shaman::protocol::ApprovalPostureApplication::Applied,
        clamped: false,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    for command in [
        SemanticCommandId::ApprovalPostureCycle,
        SemanticCommandId::ApprovalPostureOpen,
    ] {
        assert_eq!(
            application
                .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                    command
                )))
                .unwrap(),
            ApplicationTransition::Continue,
            "a subagent cannot issue an independent posture mutation"
        );
    }
    let frame = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(!frame.contains("Claude dontAsk"), "{frame}");
    assert!(!frame.contains("inherited"), "{frame}");
    assert!(!frame.contains("pinned"), "{frame}");
    assert!(!frame.contains("Follow server settings (reset)"), "{frame}");
}

#[test]
fn codex_posture_delay_is_absent_from_the_composer() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let session_id = SessionId::new();
    let mut snapshot = selected_session_snapshot(
        session_id,
        workspace.path(),
        AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-test"),
            options: Vec::new(),
        },
    );
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::Never,
            sandbox_mode: CodexSandboxMode::DangerFullAccess,
        },
        pinned: true,
        application: shaman::protocol::ApprovalPostureApplication::NextTurn,
        clamped: false,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();

    let frame = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(!frame.contains("takes effect next turn"), "{frame}");
}

#[test]
fn outstanding_native_posture_application_is_absent_from_the_composer() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let session_id = SessionId::new();
    let mut snapshot = selected_session_snapshot(
        session_id,
        workspace.path(),
        AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("claude-test"),
            options: Vec::new(),
        },
    );
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: shaman::protocol::ClaudePermissionMode::DontAsk,
        },
        pinned: true,
        application: shaman::protocol::ApprovalPostureApplication::Applying,
        clamped: false,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();

    let frame = rendered_application_rows_at(&application, 80, 24).join("\n");
    assert!(!frame.contains("Approval posture: applying"), "{frame}");
}

#[test]
fn the_pointer_focuses_a_posture_and_pressing_one_chooses_it() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    let session_id = SessionId::new();
    let mut snapshot = selected_session_snapshot(
        session_id,
        workspace.path(),
        AgentSelection {
            provider: ProviderId::new("codex"),
            model: ModelId::new("gpt-test"),
            options: Vec::new(),
        },
    );
    snapshot.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        },
        pinned: true,
        application: shaman::protocol::ApprovalPostureApplication::Applied,
        clamped: false,
    });
    application
        .handle_event(ApplicationEvent::SessionAttached(snapshot))
        .unwrap();
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::ApprovalPostureOpen,
        )))
        .unwrap();
    assert!(application.wants_pointer_motion());
    let cell = |application: &shaman::tui::Application, label: &str| {
        text_position(&rendered_application_buffer(application, 80, 24), label)
    };

    let read_only = cell(&application, "Sandbox: read-only");
    assert!(point_at(&mut application, read_only));
    let rows = rendered_application_rows_at(&application, 80, 24);
    assert!(rows[rendered_row(&rows, "Sandbox: read-only")].contains('›'));

    let untrusted = cell(&application, "Approval policy: untrusted");
    assert_eq!(
        left_click_at(&mut application, untrusted),
        ApplicationTransition::UpdateApprovalPosture {
            session: shaman::protocol::SessionReference::new(
                shaman::protocol::Outlook::Local,
                session_id
            ),
            request: shaman::protocol::UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::Untrusted,
                    sandbox_mode: CodexSandboxMode::WorkspaceWrite,
                }),
            },
        }
    );
}
