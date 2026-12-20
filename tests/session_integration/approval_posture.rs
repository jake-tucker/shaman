//! Public Session Approval Posture mutation, runtime delivery, and durability.

use crate::session_integration::{
    provider_support::ControlledProvider,
    support::{hosted_model, hosted_selection, receive_managed_client_initial_state},
};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Activity, AdmitPromptRequest, AgentId, AgentIdentity, Approval, ApprovalId,
        ApprovalOutcome, ApprovalPosture, ApprovalPostureApplication, ApprovalSubject,
        CodexApprovalPolicy, CodexSandboxMode, CreateSessionRequest, Decision, InitialPrompt,
        PromptDelivery, PromptId, ProviderId, SessionApprovalPosture, SettingMutation,
        UpdateApprovalPostureRequest,
    },
    provider::{ProviderEvent, ProviderSubagentId},
    server::ServerConfig,
};

#[tokio::test]
async fn active_posture_update_reports_next_turn_and_leaves_existing_approval_answerable() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "approval-posture-live").unwrap(),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "approval-posture-live").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let mut native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    native.next_turn().await.succeed();
    let approval = Approval {
        id: ApprovalId::new(),
        subject: ApprovalSubject::Command {
            command: "cargo nextest run".into(),
            cwd: None,
            actions: Vec::new(),
        },
        reason: Some("run checks".into()),
    };
    native
        .emit_and_wait_until_observed(ProviderEvent::ApprovalRequested {
            approval: approval.clone(),
            tool_activity_id: None,
        })
        .await;
    native.gate_posture_updates();
    let automatic = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::DangerFullAccess,
    };
    let update = client.update_approval_posture(
        created.session.id,
        UpdateApprovalPostureRequest {
            posture: Some(automatic.clone()),
        },
    );
    let native_update = async {
        let update = native.next_posture_update().await;
        assert_eq!(update.posture, automatic);
        assert!(update.has_active_work);
        assert_eq!(
            crate::session_integration::support::read_session(
                server.descriptor(),
                created.session.id
            )
            .await
            .session
            .approval_posture
            .unwrap()
            .application,
            ApprovalPostureApplication::Applying,
            "the requested posture is not advertised as applied before native acknowledgement"
        );
        update.next_turn();
    };
    let (updated, ()) = tokio::join!(update, native_update);
    assert_eq!(
        updated.unwrap().application,
        ApprovalPostureApplication::NextTurn
    );
    let snapshot = client.read_session(created.session.id).await.unwrap();
    assert!(snapshot.pending_approvals.contains(&approval.id));
    assert!(snapshot.activities.iter().any(|activity| matches!(
        activity,
        Activity::Approval { approval: stored, outcome: ApprovalOutcome::Pending, .. }
            if stored.id == approval.id
    )));

    let decision = client.submit_decision(created.session.id, approval.id, Decision::Accept);
    let delivered = async {
        let (id, value) = native.next_decision().await;
        assert_eq!((id, value), (approval.id, Decision::Accept));
    };
    let (decided, ()) = tokio::join!(decision, delivered);
    decided.unwrap();

    native
        .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
        .await;
    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "next".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    let next = native.next_turn().await;
    assert_eq!(next.approval_posture(), Some(&automatic));
    next.succeed();
    assert_eq!(
        client
            .read_session(created.session.id)
            .await
            .unwrap()
            .session
            .approval_posture
            .unwrap()
            .application,
        ApprovalPostureApplication::Applied
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_unpinned_active_session_adopts_server_posture_without_losing_its_delay_on_reads() {
    let state = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "approval-posture-setting-live")
            .unwrap()
            .with_config_dir(config_dir.path()),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "approval-posture-setting-live").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let mut native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    native.next_turn().await.succeed();
    native.gate_posture_updates();

    let setting = client.mutate_setting(SettingMutation::ProviderCodexSandboxMode {
        value: Some(CodexSandboxMode::ReadOnly),
    });
    let apply = async {
        let update = native.next_posture_update().await;
        assert_eq!(
            update.posture,
            ApprovalPosture::Codex {
                approval_policy: CodexApprovalPolicy::OnRequest,
                sandbox_mode: CodexSandboxMode::ReadOnly,
            }
        );
        assert!(update.has_active_work);
        update.next_turn();
    };
    let (setting, ()) = tokio::join!(setting, apply);
    setting.unwrap();
    let delayed = client.read_session(created.session.id).await.unwrap();
    assert_eq!(
        delayed.session.approval_posture.unwrap().application,
        ApprovalPostureApplication::NextTurn
    );

    client
        .mutate_setting(SettingMutation::AppearanceShowIcons { value: Some(false) })
        .await
        .unwrap();
    assert_eq!(
        client
            .read_session(created.session.id)
            .await
            .unwrap()
            .session
            .approval_posture
            .unwrap()
            .application,
        ApprovalPostureApplication::NextTurn,
        "unrelated Settings adoption and hydration preserve the delayed native state"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_late_settings_batch_ack_cannot_restore_a_delay_after_the_next_turn_applies() {
    let state = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let channel = "approval-posture-ordered-ack";
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), channel)
            .unwrap()
            .with_config_dir(config_dir.path()),
        runtime,
    )
    .await
    .unwrap();
    let config = ManagedClientConfig::new(state.path(), channel).unwrap();
    let mut settings_client = ManagedClient::connect(config.clone()).await.unwrap();
    receive_managed_client_initial_state(&mut settings_client).await;
    let mut turn_client = ManagedClient::connect(config).await.unwrap();
    receive_managed_client_initial_state(&mut turn_client).await;

    let create = |text: &str| CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: Some(hosted_selection("codex", "gpt-test")),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().into(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: text.into(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    };
    let first = turn_client.create_session(create("first")).await.unwrap();
    let mut first_native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    first_native.next_turn().await.succeed();
    let second = turn_client.create_session(create("second")).await.unwrap();
    let mut second_native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    second_native.next_turn().await.succeed();
    first_native.drain_posture_updates();
    second_native.drain_posture_updates();
    first_native.gate_posture_updates();
    second_native.gate_posture_updates();

    let setting = settings_client.mutate_setting(SettingMutation::ProviderCodexSandboxMode {
        value: Some(CodexSandboxMode::ReadOnly),
    });
    let actors = async {
        let first_update = tokio::time::timeout(
            crate::support::PROGRESS_DEADLINE,
            first_native.next_posture_update(),
        )
        .await
        .expect("first Session receives its Settings posture update");
        let second_update = tokio::time::timeout(
            crate::support::PROGRESS_DEADLINE,
            second_native.next_posture_update(),
        )
        .await
        .expect("second Session receives its Settings posture update");
        first_update.next_turn();
        first_native
            .emit_and_wait_until_observed(ProviderEvent::TurnCompleted)
            .await;
        turn_client
            .admit_prompt(
                first.session.id,
                AdmitPromptRequest {
                    prompt: InitialPrompt {
                        id: PromptId::new(),
                        text: "apply now".into(),
                        references: Vec::new(),
                        skill_invocations: Vec::new(),
                        attachments: Vec::new(),
                    },
                    delivery: PromptDelivery::Queue,
                },
            )
            .await
            .unwrap();
        first_native.next_turn().await.succeed();
        tokio::time::timeout(crate::support::PROGRESS_DEADLINE, async {
            loop {
                let posture = crate::session_integration::support::read_session(
                    server.descriptor(),
                    first.session.id,
                )
                .await
                .session
                .approval_posture
                .unwrap();
                if posture.application == ApprovalPostureApplication::Applied {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the first Session records its successfully applied next Turn");
        second_update.next_turn();
    };
    let (setting, ()) = tokio::join!(setting, actors);
    setting.unwrap();
    assert_eq!(
        turn_client
            .read_session(first.session.id)
            .await
            .unwrap()
            .session
            .approval_posture
            .unwrap()
            .application,
        ApprovalPostureApplication::Applied,
        "the other Session's late Settings acknowledgement cannot restore NextTurn"
    );
    assert_eq!(
        turn_client
            .read_session(second.session.id)
            .await
            .unwrap()
            .session
            .approval_posture
            .unwrap()
            .application,
        ApprovalPostureApplication::NextTurn
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn approval_posture_pins_resets_follows_settings_and_reaches_session_and_turn_starts() {
    let state = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let channel = "approval-posture-public";
    let config = ServerConfig::new(state.path(), channel)
        .unwrap()
        .with_data_dir(data.path())
        .with_config_dir(config_dir.path());
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(config.clone(), runtime)
        .await
        .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), channel)
            .unwrap()
            .with_data_dir(data.path()),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;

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
                text: "first".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let default = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::OnRequest,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
    };
    assert_eq!(created.session.approval_posture, None);
    let start = provider.next_start().await;
    assert_eq!(start.approval_posture(), Some(&default));
    let mut native = start.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    let turn = native.next_turn().await;
    assert_eq!(
        client
            .read_session(created.session.id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: default.clone(),
            pinned: false,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        }),
        "native Provider selection publishes its effective posture before the Turn"
    );
    assert_eq!(turn.approval_posture(), Some(&default));
    turn.succeed();
    native.emit(ProviderEvent::TurnCompleted);

    let pinned = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Untrusted,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    };
    assert_eq!(
        client
            .update_approval_posture(
                created.session.id,
                UpdateApprovalPostureRequest {
                    posture: Some(pinned.clone()),
                },
            )
            .await
            .unwrap(),
        SessionApprovalPosture {
            value: pinned.clone(),
            pinned: true,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        }
    );
    client
        .mutate_setting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Never),
        })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ProviderCodexSandboxMode {
            value: Some(CodexSandboxMode::DangerFullAccess),
        })
        .await
        .unwrap();
    assert_eq!(
        client
            .read_session(created.session.id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: pinned.clone(),
            pinned: true,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );

    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "second".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    let turn = native.next_turn().await;
    assert_eq!(turn.approval_posture(), Some(&pinned));
    turn.succeed();
    native.emit(ProviderEvent::TurnCompleted);

    let followed = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::DangerFullAccess,
    };
    assert_eq!(
        client
            .update_approval_posture(
                created.session.id,
                UpdateApprovalPostureRequest { posture: None },
            )
            .await
            .unwrap(),
        SessionApprovalPosture {
            value: followed.clone(),
            pinned: false,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        }
    );
    drop(native);
    drop(client);
    server.shutdown().await.unwrap();

    let (runtime, _provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let restarted = crate::support::enabled_server::spawn_with_provider(config, runtime)
        .await
        .unwrap();
    let restored = crate::session_integration::support::read_session(
        restarted.descriptor(),
        created.session.id,
    )
    .await;
    assert_eq!(
        restored.session.approval_posture,
        Some(SessionApprovalPosture {
            value: followed,
            pinned: false,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_override_for_another_provider_is_rejected() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, _provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "approval-posture-conflict").unwrap(),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "approval-posture-conflict").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    assert!(
        client
            .update_approval_posture(
                created.session.id,
                UpdateApprovalPostureRequest {
                    posture: Some(ApprovalPosture::Copilot {
                        permissions: shaman::protocol::CopilotPermissions::AllowAll
                    })
                },
            )
            .await
            .is_err()
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_pinned_approval_posture_survives_server_restart() {
    let state = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let channel = "approval-posture-pinned-restart";
    let config = ServerConfig::new(state.path(), channel)
        .unwrap()
        .with_data_dir(data.path());
    let model = hosted_model("codex", "gpt-test");
    let (runtime, mut provider) =
        ControlledProvider::with_provider(ProviderId::new("codex"), vec![model.clone()]);
    let server = crate::support::enabled_server::spawn_with_provider(config.clone(), runtime)
        .await
        .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), channel)
            .unwrap()
            .with_data_dir(data.path()),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "persist".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let mut native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    native.next_turn().await.succeed();
    native.emit(ProviderEvent::TurnCompleted);
    let pinned = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Untrusted,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    };
    client
        .update_approval_posture(
            created.session.id,
            UpdateApprovalPostureRequest {
                posture: Some(pinned.clone()),
            },
        )
        .await
        .unwrap();
    drop(native);
    drop(client);
    server.shutdown().await.unwrap();

    let (runtime, _provider) =
        ControlledProvider::with_provider(ProviderId::new("codex"), vec![model]);
    let restarted = crate::support::enabled_server::spawn_with_provider(config, runtime)
        .await
        .unwrap();
    let restored = crate::session_integration::support::read_session(
        restarted.descriptor(),
        created.session.id,
    )
    .await;
    assert_eq!(
        restored.session.approval_posture,
        Some(SessionApprovalPosture {
            value: pinned,
            pinned: true,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn subagent_posture_is_inherited_and_cannot_be_independently_mutated() {
    let state = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let channel = "approval-posture-subagent-inheritance";
    let config = ServerConfig::new(state.path(), channel)
        .unwrap()
        .with_data_dir(data.path())
        .with_config_dir(config_dir.path());
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(config, runtime)
        .await
        .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), channel)
            .unwrap()
            .with_data_dir(data.path()),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "delegate".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let mut native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    native.next_turn().await.succeed();
    let pinned = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Untrusted,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    };
    client
        .update_approval_posture(
            created.session.id,
            UpdateApprovalPostureRequest {
                posture: Some(pinned.clone()),
            },
        )
        .await
        .unwrap();
    native
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("child"),
            name: "Child".into(),
            description: "Inherited posture".into(),
            delegation: None,
        })
        .await;
    let parent = client.read_session(created.session.id).await.unwrap();
    let child_id = parent
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Subagent { session_id, .. } => Some(*session_id),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        client
            .read_session(child_id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: pinned.clone(),
            pinned: true,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    let error = client
        .update_approval_posture(
            child_id,
            UpdateApprovalPostureRequest {
                posture: Some(ApprovalPosture::Codex {
                    approval_policy: CodexApprovalPolicy::Never,
                    sandbox_mode: CodexSandboxMode::DangerFullAccess,
                }),
            },
        )
        .await
        .expect_err("a child cannot pin a posture its shared Provider actor will not receive");
    assert!(
        error.to_string().contains("inherited from its parent"),
        "{error}"
    );
    assert!(
        client
            .update_approval_posture(child_id, UpdateApprovalPostureRequest { posture: None },)
            .await
            .is_err(),
        "a child cannot reset away from its parent's pin"
    );

    client
        .mutate_setting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Never),
        })
        .await
        .unwrap();
    assert_eq!(
        client
            .read_session(child_id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: pinned,
            pinned: true,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        }),
        "global Settings do not overwrite a native posture inherited from a pinned parent"
    );
    let followed = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
    };
    client
        .update_approval_posture(
            created.session.id,
            UpdateApprovalPostureRequest { posture: None },
        )
        .await
        .unwrap();
    assert_eq!(
        client
            .read_session(child_id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: followed,
            pinned: false,
            application: shaman::protocol::ApprovalPostureApplication::Applied,
            clamped: false,
        }),
        "resetting the owning Session refreshes every child's inherited reading"
    );
    server.shutdown().await.unwrap();
}

/// What a newer side asks naming a kind of value this Server does not know —
/// a Decision, an Approval Posture, a Prompt's delivery — is refused as asked
/// of a Server too old for it, and nothing is done.
#[tokio::test]
async fn a_request_naming_a_kind_this_server_does_not_know_is_refused_as_too_old() {
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "unknown-kinds-refused").unwrap(),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "unknown-kinds-refused").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let _native = provider.next_start().await;
    let session_id = created.session.id;
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();
    for (path, body) in [
        (
            format!(
                "/v1/sessions/{session_id}/approvals/{}/decision",
                ApprovalId::new()
            ),
            serde_json::json!("accept_with_edits"),
        ),
        (
            format!("/v1/sessions/{session_id}/approval-posture"),
            serde_json::json!({ "posture": { "provider": "claude", "permission_mode": "sometimes" } }),
        ),
        (
            format!("/v1/sessions/{session_id}/approval-posture"),
            serde_json::json!({ "posture": { "provider": "gemini" } }),
        ),
        (format!("/v1/sessions/{session_id}/prompts"), {
            let mut admitted = serde_json::to_value(AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "later".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            })
            .unwrap();
            admitted["delivery"] = serde_json::json!("after_lunch");
            admitted
        }),
    ] {
        let response = http
            .post(format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "{path}"
        );
        let refused: shaman::protocol::SessionError = response.json().await.unwrap();
        assert_eq!(
            (refused.code, refused.message.as_str()),
            (
                shaman::protocol::SessionErrorCode::ServerTooOld,
                shaman::protocol::TOO_OLD_FOR_THIS
            ),
            "{path} {body}"
        );
    }
}

#[tokio::test]
async fn a_session_begun_under_an_approval_posture_pins_it_before_opening_and_survives_restart_until_reset()
 {
    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let pinned = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::DangerFullAccess,
    };

    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "begin-under-posture")
            .unwrap()
            .with_config_dir(config.path()),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "begin-under-posture").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work under override".into(),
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
        }),
        "the Session holds the posture as a pinned override from its first moment"
    );

    let start = provider.next_start().await;
    assert_eq!(
        start.approval_posture(),
        Some(&pinned),
        "the Provider opens directly under the pinned posture"
    );
    let mut native = start.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    let first_turn = native.next_turn().await;
    assert_eq!(
        first_turn.approval_posture(),
        Some(&pinned),
        "the first Turn runs under the pinned posture"
    );
    first_turn.succeed();
    native.emit(ProviderEvent::TurnCompleted);

    // Changing the Server Setting does not overwrite the pinned posture.
    client
        .mutate_setting(SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Untrusted),
        })
        .await
        .unwrap();
    assert_eq!(
        client
            .read_session(created.session.id)
            .await
            .unwrap()
            .session
            .approval_posture,
        Some(SessionApprovalPosture {
            value: pinned.clone(),
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    server.shutdown().await.unwrap();

    // Restart the Server and verify the override survives restart and resume until reset.
    let (restarted_runtime, mut restarted_provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let restarted = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "begin-under-posture")
            .unwrap()
            .with_config_dir(config.path()),
        restarted_runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "begin-under-posture").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;

    let restored = client.read_session(created.session.id).await.unwrap();
    assert_eq!(
        restored.session.approval_posture,
        Some(SessionApprovalPosture {
            value: pinned.clone(),
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        }),
        "the override survives Server restart"
    );
    client
        .admit_prompt(
            created.session.id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "continue after restart".into(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .unwrap();
    let resumed_start = restarted_provider.next_start().await;
    assert_eq!(
        resumed_start.approval_posture(),
        Some(&pinned),
        "resuming after restart opens the Provider under the pinned posture"
    );
    let mut resumed_native = resumed_start.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    let second_turn = resumed_native.next_turn().await;
    assert_eq!(second_turn.approval_posture(), Some(&pinned));
    second_turn.succeed();
    resumed_native.emit(ProviderEvent::TurnCompleted);

    // Resetting returns the Session to following the Provider's Setting.
    let reset = client
        .update_approval_posture(
            created.session.id,
            UpdateApprovalPostureRequest { posture: None },
        )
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
async fn beginning_a_session_with_unknown_or_mismatched_posture_is_refused_and_makes_no_session() {
    use shaman::protocol::{
        ClaudePermissionMode, SessionError, SessionErrorCode, TOO_OLD_FOR_THIS,
    };

    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (codex_runtime, _codex_provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let (claude_runtime, _claude_provider) = ControlledProvider::with_provider(
        ProviderId::new("claude"),
        vec![hosted_model("claude", "claude-test")],
    );
    let server = crate::support::enabled_server::spawn_with_providers(
        ServerConfig::new(state.path(), "begin-posture-refusals").unwrap(),
        vec![codex_runtime, claude_runtime],
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "begin-posture-refusals").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();

    // 1. Unknown posture provider & unknown inner value -> 400 ServerTooOld, no Session.
    for unknown_posture in [
        serde_json::json!({ "provider": "gemini" }),
        serde_json::json!({ "provider": "claude", "permission_mode": "sometimes" }),
        serde_json::json!({
            "provider": "codex",
            "approval_policy": "always",
            "sandbox_mode": "workspace-write"
        }),
    ] {
        let response = http
            .post(format!("{}/v1/sessions", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&serde_json::json!({
                "agent_selection": hosted_selection("codex", "gpt-test"),
                "execution_directory": { "path": workspace.path() },
                "prompt": {
                    "id": PromptId::new(),
                    "text": "unknown posture",
                    "skill_invocations": [],
                },
                "approval_posture": unknown_posture,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        let refused: SessionError = response.json().await.unwrap();
        assert_eq!(
            (refused.code, refused.message.as_str()),
            (SessionErrorCode::ServerTooOld, TOO_OLD_FOR_THIS)
        );
    }

    // 2. Posture of another Provider with explicit Agent Selection -> 409 InvalidCommand.
    let response = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "wrong provider explicit".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            }),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        response.json::<SessionError>().await.unwrap().code,
        SessionErrorCode::InvalidCommand
    );

    // 3. Posture of another Provider when request names NO Agent Selection (defaults to codex).
    let response = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "wrong provider default".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: Some(ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            }),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        response.json::<SessionError>().await.unwrap().code,
        SessionErrorCode::InvalidCommand
    );

    // None of the refused beginnings created a Session.
    assert!(
        client.list_sessions(None).await.unwrap().is_empty(),
        "no Session is made on any refused posture"
    );

    // 4. Matching posture with NO Agent Selection (defaults to codex) succeeds and pins it.
    let matching = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Untrusted,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    };
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "matching default provider".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: Some(matching.clone()),
        })
        .await
        .unwrap();
    assert_eq!(
        created.session.approval_posture,
        Some(SessionApprovalPosture {
            value: matching,
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn retrying_a_session_beginning_under_a_posture_answers_with_the_existing_session() {
    use shaman::protocol::{SessionError, SessionErrorCode, SessionId, SessionSnapshot};

    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "begin-posture-retry").unwrap(),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "begin-posture-retry").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;

    let session_id = SessionId::new();
    let prompt_id = PromptId::new();
    let initial_posture = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Never,
        sandbox_mode: CodexSandboxMode::DangerFullAccess,
    };
    let request = CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: Some(session_id),
        preparation_id: None,
        agent_selection: Some(hosted_selection("codex", "gpt-test")),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().into(),
        },
        prompt: InitialPrompt {
            id: prompt_id,
            text: "begin with retry".into(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: Some(initial_posture.clone()),
    };
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();

    let first = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), reqwest::StatusCode::CREATED);
    let created: SessionSnapshot = first.json().await.unwrap();
    assert_eq!(created.session.id, session_id);
    assert_eq!(
        created.session.approval_posture,
        Some(SessionApprovalPosture {
            value: initial_posture,
            pinned: true,
            application: ApprovalPostureApplication::Applied,
            clamped: false,
        })
    );
    let mut native = provider.next_start().await.succeed(AgentIdentity {
        agent: AgentId::new("codex"),
        selection: hosted_selection("codex", "gpt-test"),
    });
    native.next_turn().await.succeed();
    native.emit(ProviderEvent::TurnCompleted);

    // Change the Session's posture, then retry the original creation request:
    // it answers 200 OK with the existing Session as it stands.
    let updated_posture = ApprovalPosture::Codex {
        approval_policy: CodexApprovalPolicy::Untrusted,
        sandbox_mode: CodexSandboxMode::ReadOnly,
    };
    client
        .update_approval_posture(
            session_id,
            UpdateApprovalPostureRequest {
                posture: Some(updated_posture.clone()),
            },
        )
        .await
        .unwrap();
    let expected = client.read_session(session_id).await.unwrap();

    let retry = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(retry.status(), reqwest::StatusCode::OK);
    let retried: SessionSnapshot = retry.json().await.unwrap();
    assert_eq!(retried, expected);
    assert_eq!(client.list_sessions(None).await.unwrap().len(), 1);

    // Reusing the same Prompt identity with a different posture is a PromptConflict.
    let conflicting = CreateSessionRequest {
        approval_posture: Some(updated_posture),
        ..request
    };
    let conflict = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&conflicting)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        conflict.json::<SessionError>().await.unwrap().code,
        SessionErrorCode::PromptConflict
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn changing_a_posture_setting_broadcasts_the_model_catalog_with_the_new_posture() {
    use shaman::protocol::{ClaudePermissionMode, CopilotPermissions};
    use tokio::time::{Duration, timeout};

    let state = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let (codex_runtime, _codex_provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let (claude_runtime, _claude_provider) = ControlledProvider::with_provider(
        ProviderId::new("claude"),
        vec![hosted_model("claude", "claude-test")],
    );
    let (copilot_runtime, _copilot_provider) = ControlledProvider::with_provider(
        ProviderId::new("copilot"),
        vec![hosted_model("copilot", "copilot-test")],
    );
    let server = crate::support::enabled_server::spawn_with_providers(
        ServerConfig::new(state.path(), "model-catalog-posture-updates")
            .unwrap()
            .with_config_dir(config.path()),
        vec![codex_runtime, claude_runtime, copilot_runtime],
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "model-catalog-posture-updates").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let initial_models = client.list_models().await.unwrap();
    let posture_of = |catalog: &shaman::protocol::ModelCatalog, provider: &str| {
        catalog
            .providers
            .iter()
            .find(|entry| entry.provider.as_str() == provider)
            .and_then(|entry| entry.approval_posture.clone())
    };
    assert_eq!(
        posture_of(&initial_models, "codex"),
        Some(ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        })
    );
    assert_eq!(
        posture_of(&initial_models, "claude"),
        Some(ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Auto,
        })
    );
    assert_eq!(
        posture_of(&initial_models, "copilot"),
        Some(ApprovalPosture::Copilot {
            permissions: CopilotPermissions::Auto,
        })
    );

    let next_catalog_posture = async |client: &mut ManagedClient,
                                      mutation: SettingMutation,
                                      provider: &str,
                                      expected: ApprovalPosture| {
        client.mutate_setting(mutation).await.unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(shaman::managed_client::ManagedEvent::ModelCatalog(catalog)) =
                    crate::support::next_event(client).await
                    && posture_of(&catalog, provider) == Some(expected.clone())
                {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("ModelCatalog update for {provider} -> {expected:?}"));
    };

    next_catalog_posture(
        &mut client,
        SettingMutation::ProviderCodexApprovalPolicy {
            value: Some(CodexApprovalPolicy::Never),
        },
        "codex",
        ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::Never,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        },
    )
    .await;
    next_catalog_posture(
        &mut client,
        SettingMutation::ProviderCodexSandboxMode {
            value: Some(CodexSandboxMode::DangerFullAccess),
        },
        "codex",
        ApprovalPosture::Codex {
            approval_policy: CodexApprovalPolicy::Never,
            sandbox_mode: CodexSandboxMode::DangerFullAccess,
        },
    )
    .await;
    next_catalog_posture(
        &mut client,
        SettingMutation::ProviderClaudePermissionMode {
            value: Some(ClaudePermissionMode::BypassPermissions),
        },
        "claude",
        ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::BypassPermissions,
        },
    )
    .await;
    next_catalog_posture(
        &mut client,
        SettingMutation::ProviderCopilotPermissions {
            value: Some(CopilotPermissions::AllowAll),
        },
        "copilot",
        ApprovalPosture::Copilot {
            permissions: CopilotPermissions::AllowAll,
        },
    )
    .await;

    server.shutdown().await.unwrap();
}

/// A posture its sender could only have read as a fallback — spelled as one
/// — is refused as the sender's to update, on beginning a Session and on
/// changing one's posture alike, while one a newer side chose is still this
/// Server's.
#[tokio::test]
async fn a_posture_sent_back_unread_is_refused_as_the_clients_to_update() {
    use shaman::protocol::{
        CLIENT_TOO_OLD_FOR_THIS_POSTURE, PROTOCOL_VERSION, SessionError, SessionErrorCode,
        TOO_OLD_FOR_THIS,
    };
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "posture-sent-back-unread").unwrap(),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "posture-sent-back-unread").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(hosted_selection("codex", "gpt-test")),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().into(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: "work".into(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await
        .unwrap();
    let _native = provider.next_start().await;
    let session_id = created.session.id;
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();

    let fallback = serde_json::json!({ "provider": "unknown" });
    let newer = serde_json::json!({ "provider": "gemini_native", "mode": "careful" });
    let current_peer = Some(PROTOCOL_VERSION);
    let client_too_old = (
        SessionErrorCode::ClientTooOld,
        CLIENT_TOO_OLD_FOR_THIS_POSTURE.to_owned(),
    );
    let server_too_old = (SessionErrorCode::ServerTooOld, TOO_OLD_FOR_THIS.to_owned());
    for (posture, peer, expected) in [
        (&fallback, None, &client_too_old),
        (&fallback, current_peer, &client_too_old),
        (&newer, current_peer, &server_too_old),
        (&newer, None, &server_too_old),
    ] {
        let beginning = serde_json::json!({
            "agent_selection": hosted_selection("codex", "gpt-test"),
            "execution_directory": { "path": workspace.path() },
            "prompt": {
                "id": PromptId::new(),
                "text": "begun under a posture",
                "skill_invocations": [],
            },
            "approval_posture": posture,
        });
        for (path, body) in [
            ("/v1/sessions".to_owned(), beginning),
            (
                format!("/v1/sessions/{session_id}/approval-posture"),
                serde_json::json!({ "posture": posture }),
            ),
        ] {
            let mut request = http
                .post(format!("{}{path}", descriptor.base_url))
                .bearer_auth(&descriptor.token)
                .json(&body);
            if let Some(peer) = peer {
                request = request.header("x-shaman-protocol-version", peer);
            }
            let response = request.send().await.unwrap();
            assert_eq!(
                response.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "{path} {posture} {peer:?}"
            );
            let refused: SessionError = response.json().await.unwrap();
            assert_eq!(
                &(refused.code, refused.message),
                expected,
                "{path} {posture} {peer:?}"
            );
        }
    }
    assert_eq!(
        client.list_sessions(None).await.unwrap().len(),
        1,
        "no refused beginning makes a Session"
    );
}

/// An ACP posture naming a Native Provider is no posture that Provider runs
/// under, Native IDs being reserved: it is refused on beginning a Session and
/// on changing one's posture, and nothing is pinned.
#[tokio::test]
async fn an_acp_posture_naming_a_native_provider_is_refused_as_another_providers() {
    use shaman::protocol::{AcpPermissions, SessionError, SessionErrorCode};
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (runtime, mut provider) = ControlledProvider::with_provider(
        ProviderId::new("codex"),
        vec![hosted_model("codex", "gpt-test")],
    );
    let server = crate::support::enabled_server::spawn_with_provider(
        ServerConfig::new(state.path(), "acp-posture-native-id").unwrap(),
        runtime,
    )
    .await
    .unwrap();
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), "acp-posture-native-id").unwrap(),
    )
    .await
    .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let posing = ApprovalPosture::Acp {
        provider_id: ProviderId::new("codex"),
        permissions: AcpPermissions::AllowAll,
    };
    let beginning = |posture: Option<ApprovalPosture>| CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: Some(hosted_selection("codex", "gpt-test")),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().into(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: "work".into(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: posture,
    };
    let descriptor = server.descriptor();
    let http = crate::support::loopback_client();
    let response = http
        .post(format!("{}/v1/sessions", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&beginning(Some(posing.clone())))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        response.json::<SessionError>().await.unwrap().code,
        SessionErrorCode::InvalidCommand
    );
    assert!(
        client.list_sessions(None).await.unwrap().is_empty(),
        "no Session is begun under it"
    );

    let created = client.create_session(beginning(None)).await.unwrap();
    let _native = provider.next_start().await;
    let session_id = created.session.id;
    let response = http
        .post(format!(
            "{}/v1/sessions/{session_id}/approval-posture",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .json(&UpdateApprovalPostureRequest {
            posture: Some(posing),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(
        response.json::<SessionError>().await.unwrap().code,
        SessionErrorCode::InvalidCommand
    );
    let held = client
        .read_session(session_id)
        .await
        .unwrap()
        .session
        .approval_posture
        .map(|posture| (posture.value, posture.pinned));
    assert!(
        held.as_ref().is_none_or(|(_, pinned)| !pinned),
        "nothing is pinned: {held:?}"
    );
    server.shutdown().await.unwrap();
}

/// Whether a Provider takes an ACP Provider's posture is what kind the
/// Server hosts it as, not the shape of its ID (ADR-0091): a Provider hosted
/// as Native under an ID an ACP Provider could take starts and runs under no
/// posture, and records none, while one hosted as an ACP Provider takes its
/// `provider.<id>.permissions`, `ask` where nothing pins it.
#[tokio::test]
async fn a_provider_takes_the_posture_of_the_kind_it_is_hosted_as_not_of_its_id() {
    use shaman::protocol::AcpPermissions;
    let state = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let (acp_runtime, mut acp) =
        ControlledProvider::with_provider(ProviderId::new("gemini"), Vec::new());
    acp_runtime.declare_acp(shaman::protocol::ProviderSource::Manual, "Gemini");
    let (native_runtime, mut native) =
        ControlledProvider::with_provider(ProviderId::new("alpha"), Vec::new());
    let server = crate::support::enabled_server::spawn_with_providers(
        ServerConfig::new(state.path(), "posture-by-kind").unwrap(),
        vec![acp_runtime, native_runtime],
    )
    .await
    .unwrap();
    let mut client =
        ManagedClient::connect(ManagedClientConfig::new(state.path(), "posture-by-kind").unwrap())
            .await
            .unwrap();
    receive_managed_client_initial_state(&mut client).await;
    let begin = |provider: &str| CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session_id: None,
        preparation_id: None,
        agent_selection: Some(hosted_selection(provider, "model")),
        execution_directory: shaman::protocol::ExecutionDirectory {
            path: workspace.path().into(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: "work".into(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        approval_posture: None,
    };

    let on_native = client.create_session(begin("alpha")).await.unwrap();
    let start = native.next_start().await;
    assert_eq!(
        start.approval_posture(),
        None,
        "a Provider hosted as Native under a non-Native ID starts under no posture"
    );
    let mut connected = start.succeed(AgentIdentity {
        agent: AgentId::new("alpha"),
        selection: hosted_selection("alpha", "model"),
    });
    let turn = connected.next_turn().await;
    assert_eq!(turn.approval_posture(), None);
    turn.succeed();
    assert_eq!(
        crate::session_integration::support::read_session(
            server.descriptor(),
            on_native.session.id
        )
        .await
        .session
        .approval_posture,
        None,
        "and its Session records none"
    );

    let on_acp = client.create_session(begin("gemini")).await.unwrap();
    let acp_posture = ApprovalPosture::Acp {
        provider_id: ProviderId::new("gemini"),
        permissions: AcpPermissions::Ask,
    };
    let start = acp.next_start().await;
    assert_eq!(start.approval_posture(), Some(&acp_posture));
    let mut connected = start.succeed(AgentIdentity {
        agent: AgentId::new("gemini"),
        selection: hosted_selection("gemini", "model"),
    });
    connected.next_turn().await.succeed();
    assert_eq!(
        crate::session_integration::support::read_session(server.descriptor(), on_acp.session.id)
            .await
            .session
            .approval_posture
            .map(|posture| posture.value),
        Some(acp_posture),
        "a Provider hosted as an ACP Provider holds its ACP posture"
    );
}
