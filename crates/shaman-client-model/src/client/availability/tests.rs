use std::time::Duration;

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, Approval, ApprovalId, ApprovalOutcome, ApprovalPosture,
    ApprovalSubject, ClaudePermissionMode, ClientKind, EffectiveSettings, FoldPosture,
    GroupPosture, ModelAvailability, ModelDescriptor, ModelDetails, ModelId, ModelOptionChoice,
    ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole,
    Outlook, PromptDelivery, ProviderCapabilities, ProviderId, Questionnaire, QuestionnaireId,
    QuestionnaireOutcome, SessionApprovalPosture, SessionId, SessionListItem, SessionStatus,
    SessionSummary, SessionTimestamp, SettingsSnapshot, TurnId, TurnStatus, UnreachableReason,
};

use super::*;
use crate::{
    commands::{SemanticCommandId, SemanticReach, listed_commands, tui_slash_commands},
    entrance::{ClientEvent, CommandContext, CommandSubject, ReaderAct, SemanticSessionCommand},
    events::{ManagedEvent, RecoveryStatus},
    fixtures::{
        acp, act, apply, hear_catalog, model, moment, on_provider, open_on, snapshot, submit, turn,
        write,
    },
};

fn provisional_model() -> ClientModel {
    let mut m = model();
    write(&mut m, "Start work");
    submit(&mut m, PromptDelivery::Steer);
    assert!(m.provisional().is_some());
    m
}

fn turn_to_remote(m: &mut ClientModel, name: &str) -> Outlook {
    let remote = Outlook::Remote(name.to_owned());
    act(m, ReaderAct::TurnOutlook(remote.clone()));
    remote
}

fn make_remote_unreachable(
    m: &mut ClientModel,
    remote: &Outlook,
    reason: Option<UnreachableReason>,
) {
    apply(
        m,
        ClientEvent::Catalog {
            origin: remote.clone(),
            event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 2,
                retry_in: Duration::from_millis(5),
                unreachable: reason,
            })),
            moment: moment(),
        },
    );
}

fn reasoning_model(choices: Vec<(&str, ModelAvailability)>, default: &str) -> ModelDescriptor {
    ModelDescriptor {
        id: ModelId::new("gpt-test"),
        provider: ProviderId::new("codex"),
        display_name: "GPT Test".to_owned(),
        description: String::new(),
        availability: ModelAvailability::Available,
        is_default: true,
        details: ModelDetails::default(),
        options: vec![ModelOptionDescriptor {
            id: ModelOptionId::new("reasoning_effort"),
            label: "Reasoning".to_owned(),
            description: None,
            role: ModelOptionRole::ReasoningEffort,
            kind: ModelOptionKind::Select {
                choices: choices
                    .into_iter()
                    .map(|(id, availability)| ModelOptionChoice {
                        id: ModelOptionChoiceId::new(id),
                        label: id.to_owned(),
                        description: None,
                        availability,
                    })
                    .collect(),
                default: ModelOptionChoiceId::new(default),
            },
        }],
    }
}

fn set_settings(m: &mut ClientModel, settings: EffectiveSettings) {
    apply(
        m,
        ClientEvent::SettingsReported(Box::new(SettingsSnapshot {
            settings,
            pinned: Default::default(),
            diagnostics: Vec::new(),
        })),
    );
}

fn with_pending_approval(session: &mut shaman_protocol::SessionSnapshot) {
    let active_turn = turn(None, TurnStatus::Active);
    let turn_id = active_turn.id;
    let approval_id = ApprovalId::new();
    session.turns.push(active_turn);
    session.pending_approvals.push(approval_id);
    session.activities.push(Activity::Approval {
        id: ActivityId::new(),
        turn_id,
        approval: Approval {
            id: approval_id,
            subject: ApprovalSubject::Command {
                command: "ls".to_owned(),
                cwd: None,
                actions: Vec::new(),
            },
            reason: None,
        },
        tool_activity_id: None,
        detail_truncated: false,
        outcome: ApprovalOutcome::Pending,
        decision: None,
        follow_up_error: None,
        asked_at: Some(SessionTimestamp(1_500)),
    });
}

fn with_pending_questionnaire(session: &mut shaman_protocol::SessionSnapshot) {
    let active_turn = turn(None, TurnStatus::Active);
    let turn_id = active_turn.id;
    session.turns.push(active_turn);
    session.activities.push(Activity::Questionnaire {
        id: ActivityId::new(),
        turn_id,
        questionnaire: Questionnaire {
            id: QuestionnaireId::new(),
            questions: Vec::new(),
        },
        outcome: QuestionnaireOutcome::Pending,
        answer: None,
        author: None,
        asked_at: Some(SessionTimestamp(1_500)),
        settled_at: None,
    });
}

#[test]
fn always_available_commands_act_whenever_reachable() {
    let m = model();
    let ctx = AvailabilityContext::for_desktop();
    for id in [
        SemanticCommandId::SessionNew,
        SemanticCommandId::SessionSidekick,
        SemanticCommandId::SessionList,
        SemanticCommandId::WorkspaceList,
        SemanticCommandId::WorkspaceBrowse,
        SemanticCommandId::CommandPaletteOpen,
        SemanticCommandId::SidebarToggle,
        SemanticCommandId::AsideToggle,
        SemanticCommandId::SidebarScopeChoose,
        SemanticCommandId::TranscriptFocus,
        SemanticCommandId::SettingsOpen,
        SemanticCommandId::ServerRestart,
        SemanticCommandId::ApplicationExit,
    ] {
        assert_eq!(
            m.command_availability(id, &ctx),
            CommandAvailability::Available,
            "{}",
            id.as_str()
        );
    }
}

#[test]
fn settle_unsettle_and_rename_require_an_open_session() {
    let landing = model();
    let provisional = provisional_model();
    let open = open_on(&snapshot());
    let ctx = AvailabilityContext::for_desktop();

    for (id, landing_reason, provisional_reason) in [
        (
            SemanticCommandId::SessionSettle,
            "Open a session to settle it",
            "This session has not started yet, so it cannot be settled",
        ),
        (
            SemanticCommandId::SessionUnsettle,
            "Open a session to unsettle it",
            "This session has not started yet, so it cannot be unsettled",
        ),
        (
            SemanticCommandId::SessionRename,
            "Open a session to rename it",
            "This session has not started yet, so it cannot be renamed",
        ),
    ] {
        assert_eq!(
            landing.command_availability(id, &ctx),
            CommandAvailability::Unavailable(landing_reason.to_owned())
        );
        assert_eq!(
            provisional.command_availability(id, &ctx),
            CommandAvailability::Unavailable(provisional_reason.to_owned())
        );
        assert_eq!(
            open.command_availability(id, &ctx),
            CommandAvailability::Available
        );
    }
}

#[test]
fn move_compact_and_context_keep_the_tuis_exact_sentences() {
    let landing = model();
    let provisional = provisional_model();
    let ctx = AvailabilityContext::for_desktop();

    // /move
    assert_eq!(
        landing.command_availability(SemanticCommandId::SessionMove, &ctx),
        CommandAvailability::Unavailable("Open a session to move it".to_owned())
    );
    assert_eq!(
        provisional.command_availability(SemanticCommandId::SessionMove, &ctx),
        CommandAvailability::Unavailable(
            "This session has not started yet, so it has nowhere to move from".to_owned()
        )
    );
    let open = open_on(&snapshot());
    assert_eq!(
        open.command_availability(SemanticCommandId::SessionMove, &ctx),
        CommandAvailability::Available
    );
    let sidekick_ctx = AvailabilityContext {
        in_sidekick_workspace: true,
        ..AvailabilityContext::for_desktop()
    };
    assert_eq!(
        open.command_availability(SemanticCommandId::SessionMove, &sidekick_ctx),
        CommandAvailability::Unavailable(
            "A sidekick's session never moves: the sidekick workspace is what makes it one"
                .to_owned()
        )
    );

    // /compact
    assert_eq!(
        landing.command_availability(SemanticCommandId::SessionCompact, &ctx),
        CommandAvailability::Unavailable("Open a session to compact its context".to_owned())
    );
    assert_eq!(
        provisional.command_availability(SemanticCommandId::SessionCompact, &ctx),
        CommandAvailability::Unavailable(
            "This session has not started yet, so there is nothing to compact".to_owned()
        )
    );
    let mut subagent = snapshot();
    subagent.session.parent = Some(SessionId::new());
    let open_subagent = open_on(&subagent);
    assert_eq!(
        open_subagent.command_availability(SemanticCommandId::SessionCompact, &ctx),
        CommandAvailability::Unavailable(
            "A subagent's context is compacted only when its provider chooses to".to_owned()
        )
    );
    // A Provider its catalog says compacts only when it chooses to is
    // refused by name; one taking a Compaction without instructions is
    // offered `/compact`, which is asked with none.
    let mut unsupported = open_on(&on_provider(snapshot(), "gemini"));
    hear_catalog(
        &mut unsupported,
        &Outlook::Local,
        vec![acp("gemini", "Gemini", ProviderCapabilities::default())],
    );
    assert_eq!(
        unsupported.command_availability(SemanticCommandId::SessionCompact, &ctx),
        CommandAvailability::Unavailable(
            "Gemini compacts only when it chooses to, so it can't be asked to compact now"
                .to_owned()
        )
    );
    let codex = open_on(&on_provider(snapshot(), "codex"));
    assert_eq!(
        codex.command_availability(SemanticCommandId::SessionCompact, &ctx),
        CommandAvailability::Available
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::SessionCompact, &ctx),
        CommandAvailability::Available
    );

    // /context
    assert_eq!(
        landing.command_availability(SemanticCommandId::SessionContext, &ctx),
        CommandAvailability::Unavailable("Open a session to see what fills its context".to_owned())
    );
    assert_eq!(
        provisional.command_availability(SemanticCommandId::SessionContext, &ctx),
        CommandAvailability::Unavailable(
            "This session has not started yet, so nothing fills its context".to_owned()
        )
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::SessionContext, &ctx),
        CommandAvailability::Available
    );
}

#[test]
fn delete_session_is_unavailable_on_landing_provisional_subagent_and_working_sessions() {
    let ctx = AvailabilityContext::for_desktop();

    assert_eq!(
        model().command_availability(SemanticCommandId::SessionDelete, &ctx),
        CommandAvailability::Unavailable("Open a session to delete it".to_owned())
    );
    assert_eq!(
        provisional_model().command_availability(SemanticCommandId::SessionDelete, &ctx),
        CommandAvailability::Unavailable(
            "This session has not started yet, so there is nothing to delete".to_owned()
        )
    );

    let mut subagent = snapshot();
    subagent.session.parent = Some(SessionId::new());
    assert_eq!(
        open_on(&subagent).command_availability(SemanticCommandId::SessionDelete, &ctx),
        CommandAvailability::Unavailable(
            "A subagent's session is deleted with its parent".to_owned()
        )
    );

    let mut working = snapshot();
    working.session.status = SessionStatus::Active;
    working.session.working_since = Some(SessionTimestamp(10));
    assert_eq!(
        open_on(&working).command_availability(SemanticCommandId::SessionDelete, &ctx),
        CommandAvailability::Unavailable("Stop this session before deleting it".to_owned())
    );

    // Subagent working beneath an idle Turn still makes the Session Working.
    let mut subtree_working = snapshot();
    subtree_working.session.working_since = Some(SessionTimestamp(10));
    assert_eq!(
        open_on(&subtree_working).command_availability(SemanticCommandId::SessionDelete, &ctx),
        CommandAvailability::Unavailable("Stop this session before deleting it".to_owned())
    );

    // Idle top-level Session can be deleted.
    assert_eq!(
        open_on(&snapshot()).command_availability(SemanticCommandId::SessionDelete, &ctx),
        CommandAvailability::Available
    );
}

#[test]
fn delete_session_refusal_covers_listed_working_idle_and_unreadable_rows() {
    use shaman_protocol::{
        Session, SessionListItem, SessionReference, SessionSummary, UnreadableSessionSummary,
        Workspace,
    };

    let mut m = model();
    m.sidebar_mut().ask_for_sessions();
    let request = m.sidebar_mut().take_listing_requests().remove(0);

    let ws = Workspace::directory(crate::fixtures::root().to_path_buf());
    let idle_session = Session::for_tests(ws.clone());
    let idle_ref = SessionReference::new(Outlook::Local, idle_session.id);

    let mut working_session = Session::for_tests(ws.clone());
    working_session.working_since = Some(SessionTimestamp(42));
    let working_ref = SessionReference::new(Outlook::Local, working_session.id);

    let unreadable_id = SessionId::new();
    let unreadable_ref = SessionReference::new(Outlook::Local, unreadable_id);

    let make_summary = |session: Session, title: &str| {
        SessionListItem::Readable(Box::new(SessionSummary {
            checkout_state: None,
            session,
            title: title.to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            remote_subsessions: Vec::new(),
            created_at: SessionTimestamp(1),
            updated_at: SessionTimestamp(1),
        }))
    };

    m.sidebar_mut().load(
        &request,
        vec![
            make_summary(idle_session, "Idle"),
            make_summary(working_session, "Working"),
            SessionListItem::Unreadable(UnreadableSessionSummary {
                id: unreadable_id,
                title: "Corrupt".to_owned(),
                workspace: Some(ws),
                created_at: SessionTimestamp(1),
                updated_at: SessionTimestamp(1),
            }),
        ],
    );

    assert_eq!(m.delete_session_refusal(&idle_ref), None);
    assert_eq!(
        m.delete_session_refusal(&working_ref).as_deref(),
        Some("Stop this session before deleting it")
    );
    assert_eq!(m.delete_session_refusal(&unreadable_ref), None);

    // A Session that begins working via a catalog event becomes refused live.
    m.sidebar_mut().take_catalog_event(
        &Outlook::Local,
        &ManagedEvent::SessionWorkingChanged(shaman_protocol::SessionWorkingChanged {
            session_id: idle_ref.session_id,
            working_since: Some(SessionTimestamp(100)),
        }),
        true,
    );
    assert_eq!(
        m.delete_session_refusal(&idle_ref).as_deref(),
        Some("Stop this session before deleting it")
    );
}

#[test]
fn delete_session_refusal_clears_when_working_session_with_active_status_finishes_or_restarts() {
    use shaman_protocol::{Session, SessionListItem, SessionReference, SessionSummary, Workspace};

    let mut m = model();
    m.sidebar_mut().ask_for_sessions();
    let request = m.sidebar_mut().take_listing_requests().remove(0);

    let ws = Workspace::directory(crate::fixtures::root().to_path_buf());
    let mut finishing = Session::for_tests(ws.clone());
    finishing.status = SessionStatus::Active;
    finishing.working_since = Some(SessionTimestamp(42));
    let finishing_ref = SessionReference::new(Outlook::Local, finishing.id);

    let mut restarted = Session::for_tests(ws);
    restarted.status = SessionStatus::Active;
    restarted.working_since = Some(SessionTimestamp(43));
    let restarted_ref = SessionReference::new(Outlook::Local, restarted.id);

    let make_summary = |session: Session, title: &str| {
        SessionListItem::Readable(Box::new(SessionSummary {
            checkout_state: None,
            session,
            title: title.to_owned(),
            title_pending: false,
            icon: None,
            settled_at: None,
            standing_inputs: Default::default(),
            total_usage: None,
            own_cost: None,
            remote_subsessions: Vec::new(),
            created_at: SessionTimestamp(1),
            updated_at: SessionTimestamp(1),
        }))
    };

    m.sidebar_mut().load(
        &request,
        vec![
            make_summary(finishing, "Finishing"),
            make_summary(restarted, "Restarted"),
        ],
    );

    assert_eq!(
        m.delete_session_refusal(&finishing_ref).as_deref(),
        Some("Stop this session before deleting it")
    );
    assert_eq!(
        m.delete_session_refusal(&restarted_ref).as_deref(),
        Some("Stop this session before deleting it")
    );

    // Settling via SessionWorkingChanged clears refusal even though cached session.status is still Active.
    m.sidebar_mut().take_catalog_event(
        &Outlook::Local,
        &ManagedEvent::SessionWorkingChanged(shaman_protocol::SessionWorkingChanged {
            session_id: finishing_ref.session_id,
            working_since: None,
        }),
        true,
    );
    assert_eq!(m.delete_session_refusal(&finishing_ref), None);

    // Clearing working state on Server replacement clears refusal too.
    m.sidebar_mut().clear_working(&Outlook::Local);
    assert_eq!(m.delete_session_refusal(&restarted_ref), None);
}

#[test]
fn queued_prompts_intervention_and_subagent_browse_dim_when_empty() {
    let desktop = AvailabilityContext::for_desktop();
    let tui = AvailabilityContext::for_tui();

    let mut m = open_on(&snapshot());
    assert_eq!(
        m.command_availability(SemanticCommandId::QueuedPromptsOpen, &desktop),
        CommandAvailability::Unavailable("No prompts are queued".to_owned())
    );
    write(&mut m, "queued follow-up");
    submit(&mut m, PromptDelivery::Queue);
    assert_eq!(
        m.command_availability(SemanticCommandId::QueuedPromptsOpen, &desktop),
        CommandAvailability::Available
    );

    // Interventions: none pending.
    let idle = open_on(&snapshot());
    assert_eq!(
        idle.command_availability(SemanticCommandId::ApprovalOpen, &desktop),
        CommandAvailability::Unavailable("No intervention is pending".to_owned())
    );
    assert_eq!(
        idle.command_availability(SemanticCommandId::ApprovalOpen, &tui),
        CommandAvailability::Unavailable("No approval is pending".to_owned())
    );
    assert_eq!(
        idle.command_availability(SemanticCommandId::QuestionnaireOpen, &tui),
        CommandAvailability::Unavailable("No questionnaire is pending".to_owned())
    );

    // Questionnaire alone enables desktop's unified intervention command and TUI's QuestionnaireOpen,
    // while TUI's ApprovalOpen still requires an approval.
    let mut with_q = snapshot();
    with_pending_questionnaire(&mut with_q);
    let open_q = open_on(&with_q);
    assert_eq!(
        open_q.command_availability(SemanticCommandId::ApprovalOpen, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        open_q.command_availability(SemanticCommandId::QuestionnaireOpen, &tui),
        CommandAvailability::Available
    );
    assert_eq!(
        open_q.command_availability(SemanticCommandId::ApprovalOpen, &tui),
        CommandAvailability::Unavailable("No approval is pending".to_owned())
    );

    // Pending approval enables ApprovalOpen on both Clients.
    let mut with_a = snapshot();
    with_pending_approval(&mut with_a);
    let open_a = open_on(&with_a);
    assert_eq!(
        open_a.command_availability(SemanticCommandId::ApprovalOpen, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        open_a.command_availability(SemanticCommandId::ApprovalOpen, &tui),
        CommandAvailability::Available
    );

    // Browse subagents: none working -> dimmed; active subagent or working sessions beneath -> available.
    assert_eq!(
        idle.command_availability(SemanticCommandId::SubagentBrowse, &desktop),
        CommandAvailability::Unavailable("No subagents are working".to_owned())
    );
    let beneath = AvailabilityContext {
        sessions_beneath_working: true,
        ..AvailabilityContext::for_desktop()
    };
    assert_eq!(
        idle.command_availability(SemanticCommandId::SubagentBrowse, &beneath),
        CommandAvailability::Available
    );
    let mut with_sub = snapshot();
    with_sub.activities.push(Activity::Subagent {
        id: ActivityId::new(),
        turn_id: TurnId::new(),
        status: ActivityStatus::Active,
        name: "worker".to_owned(),
        description: "working".to_owned(),
        model: None,
        session_id: SessionId::new(),
        brokered: true,
        duration_ms: None,
        delegated_at: None,
    });
    assert_eq!(
        open_on(&with_sub).command_availability(SemanticCommandId::SubagentBrowse, &desktop),
        CommandAvailability::Available
    );
}

#[test]
fn worktree_model_reasoning_and_posture_availability_cases() {
    let desktop = AvailabilityContext::for_desktop();
    let tui = AvailabilityContext::for_tui();
    let landing = model();
    let open = open_on(&snapshot());

    // Choose worktree: available on Landing, dimmed when a Session is open.
    assert_eq!(
        landing.command_availability(SemanticCommandId::WorktreeList, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::WorktreeList, &desktop),
        CommandAvailability::Unavailable(
            "Start a new session before choosing a worktree".to_owned()
        )
    );

    // Choose model and posture: dimmed in a Subagent's Session.
    let mut subagent = snapshot();
    subagent.session.parent = Some(SessionId::new());
    let open_subagent = open_on(&subagent);
    assert_eq!(
        open.command_availability(SemanticCommandId::ModelList, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        open_subagent.command_availability(SemanticCommandId::ModelList, &desktop),
        CommandAvailability::Unavailable(
            "A subagent's model and posture cannot be changed".to_owned()
        )
    );
    assert_eq!(
        open_subagent.command_availability(SemanticCommandId::ModelList, &tui),
        CommandAvailability::Unavailable("A subagent's model cannot be changed".to_owned())
    );

    // Cycle reasoning effort: no model, no option, single available choice, available choices, subagent.
    assert_eq!(
        landing.command_availability(SemanticCommandId::ModelOptionReasoningCycle, &desktop),
        CommandAvailability::Unavailable(
            "No concrete model is loaded yet; use /models to choose one".to_owned()
        )
    );
    let mut no_reasoning = reasoning_model(vec![], "medium");
    no_reasoning.options.clear();
    let no_reasoning_ctx = AvailabilityContext {
        current_model: Some(&no_reasoning),
        ..AvailabilityContext::for_desktop()
    };
    assert_eq!(
        landing.command_availability(
            SemanticCommandId::ModelOptionReasoningCycle,
            &no_reasoning_ctx
        ),
        CommandAvailability::Unavailable("GPT Test has no reasoning effort option".to_owned())
    );
    let single_choice = reasoning_model(
        vec![
            ("medium", ModelAvailability::Available),
            ("high", ModelAvailability::Unavailable),
        ],
        "medium",
    );
    let single_ctx = AvailabilityContext {
        current_model: Some(&single_choice),
        ..AvailabilityContext::for_desktop()
    };
    assert_eq!(
        landing.command_availability(SemanticCommandId::ModelOptionReasoningCycle, &single_ctx),
        CommandAvailability::Unavailable(
            "GPT Test has no alternate reasoning effort choice".to_owned()
        )
    );
    let multi_choice = reasoning_model(
        vec![
            ("low", ModelAvailability::Available),
            ("high", ModelAvailability::Available),
        ],
        "low",
    );
    let multi_ctx = AvailabilityContext {
        current_model: Some(&multi_choice),
        ..AvailabilityContext::for_desktop()
    };
    assert_eq!(
        landing.command_availability(SemanticCommandId::ModelOptionReasoningCycle, &multi_ctx),
        CommandAvailability::Available
    );
    assert_eq!(
        open_subagent
            .command_availability(SemanticCommandId::ModelOptionReasoningCycle, &multi_ctx),
        CommandAvailability::Unavailable(
            "A subagent's reasoning effort cannot be changed".to_owned()
        )
    );

    // Cycle approval posture: Desktop shares one model decision (`plan_approval_posture_cycle`)
    // across palette, menu bar, and chord; TUI requires an open session with a posture.
    assert_eq!(
        landing.command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop),
        CommandAvailability::Unavailable(
            "No provider is selected to change its approval posture".to_owned()
        )
    );
    let mut landing_claude = model();
    act(
        &mut landing_claude,
        ReaderAct::ChooseAgentSelection(AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("claude-sonnet-4-6"),
            options: Vec::new(),
        }),
    );
    assert_eq!(
        landing_claude.command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        provisional_model().command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop),
        CommandAvailability::Unavailable(
            "This session has not started yet, so its approval posture cannot be changed"
                .to_owned()
        )
    );
    let mut older_remote = model();
    let legacy = turn_to_remote(&mut older_remote, "legacy");
    act(
        &mut older_remote,
        ReaderAct::ChooseAgentSelection(AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("claude-sonnet-4-6"),
            options: Vec::new(),
        }),
    );
    let mut legacy_health = crate::fixtures::health(SessionId::new());
    legacy_health.identity.protocol_version =
        shaman_protocol::NEW_SESSION_APPROVAL_POSTURE_SINCE - 1;
    older_remote
        .model_picker_mut()
        .note_server_health(&legacy, &legacy_health);
    let legacy_reason = older_remote
        .command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop)
        .reason()
        .expect("older Remote Landing posture cycle must be unavailable")
        .to_owned();
    assert!(
        legacy_reason.contains("legacy"),
        "older Remote refusal names the Remote: {legacy_reason}"
    );
    assert!(
        !legacy_reason.to_lowercase().contains("version")
            && !legacy_reason.to_lowercase().contains("floor"),
        "older Remote refusal never says version or floor: {legacy_reason}"
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop),
        CommandAvailability::Unavailable(
            "This session's provider does not report an approval posture".to_owned()
        )
    );
    assert_eq!(
        open_subagent.command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop),
        CommandAvailability::Unavailable(
            "A subagent's approval posture cannot be changed".to_owned()
        )
    );
    assert_eq!(
        landing.command_availability(SemanticCommandId::ApprovalPostureCycle, &tui),
        CommandAvailability::Unavailable(
            "Open a session to change its approval posture".to_owned()
        )
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::ApprovalPostureCycle, &tui),
        CommandAvailability::Unavailable(
            "This session's provider does not report an approval posture".to_owned()
        )
    );
    let mut with_posture = snapshot();
    with_posture.session.approval_posture = Some(SessionApprovalPosture {
        value: ApprovalPosture::Claude {
            permission_mode: ClaudePermissionMode::Default,
        },
        pinned: false,
        application: shaman_protocol::ApprovalPostureApplication::Applied,
    });
    assert_eq!(
        open_on(&with_posture)
            .command_availability(SemanticCommandId::ApprovalPostureCycle, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        open_on(&with_posture).command_availability(SemanticCommandId::ApprovalPostureCycle, &tui),
        CommandAvailability::Available
    );
}

#[test]
fn folds_groups_paste_and_retry_remote_availability_cases() {
    let desktop = AvailabilityContext::for_desktop();
    let landing = model();
    let mut open = open_on(&snapshot());

    // Folds and groups require an open Session; groups also requires grouping enabled.
    assert_eq!(
        landing.command_availability(SemanticCommandId::TranscriptFoldsToggle, &desktop),
        CommandAvailability::Unavailable("Open a session to toggle transcript folds".to_owned())
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::TranscriptFoldsToggle, &desktop),
        CommandAvailability::Available
    );
    assert_eq!(
        landing.command_availability(SemanticCommandId::TranscriptGroupsToggle, &desktop),
        CommandAvailability::Unavailable("Open a session to toggle transcript groups".to_owned())
    );
    assert_eq!(
        open.command_availability(SemanticCommandId::TranscriptGroupsToggle, &desktop),
        CommandAvailability::Available
    );

    let mut groups_off = EffectiveSettings::default();
    groups_off.transcript.groups = GroupPosture::Off;
    set_settings(&mut open, groups_off);
    assert_eq!(
        open.command_availability(SemanticCommandId::TranscriptGroupsToggle, &desktop),
        CommandAvailability::Unavailable(
            "Transcript grouping is turned off in settings".to_owned()
        )
    );

    // Invoking TranscriptGroupsToggle through the entrance sets the composer line too.
    act(
        &mut open,
        ReaderAct::Command(SemanticSessionCommand {
            id: SemanticCommandId::TranscriptGroupsToggle,
            subject: CommandSubject::View,
            context: CommandContext::default(),
        }),
    );
    assert_eq!(
        open.composer_line(),
        Some("Transcript grouping is turned off in settings")
    );

    // Expand paste: dimmed when draft has no Collapsed Paste or in a Subagent's Session.
    let mut paste_model = model();
    assert_eq!(
        paste_model.command_availability(SemanticCommandId::ComposerPasteExpand, &desktop),
        CommandAvailability::Unavailable("The draft has no collapsed paste to expand".to_owned())
    );
    let key = paste_model.draft_in_view();
    paste_model
        .drafts_mut()
        .draft_mut(key)
        .insert_paste(0..0, "one\ntwo\nthree");
    assert_eq!(
        paste_model.command_availability(SemanticCommandId::ComposerPasteExpand, &desktop),
        CommandAvailability::Available
    );
    let mut subagent = snapshot();
    subagent.session.parent = Some(SessionId::new());
    assert_eq!(
        open_on(&subagent).command_availability(SemanticCommandId::ComposerPasteExpand, &desktop),
        CommandAvailability::Unavailable("A subagent's session has no composer".to_owned())
    );

    // Retry remote: dimmed unless the Outlook's Remote is Unreachable.
    let mut remote_model = model();
    assert_eq!(
        remote_model.command_availability(SemanticCommandId::RemoteRetry, &desktop),
        CommandAvailability::Unavailable("No remote is unreachable".to_owned())
    );
    let studio = Outlook::Remote("studio".to_owned());
    make_remote_unreachable(&mut remote_model, &studio, None);
    assert_eq!(
        remote_model.command_availability(SemanticCommandId::RemoteRetry, &desktop),
        CommandAvailability::Unavailable("Switch to an unreachable remote to retry it".to_owned())
    );
    turn_to_remote(&mut remote_model, "studio");
    assert_eq!(
        remote_model.command_availability(SemanticCommandId::RemoteRetry, &desktop),
        CommandAvailability::Available
    );
    apply(
        &mut remote_model,
        ClientEvent::Catalog {
            origin: studio,
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: moment(),
        },
    );
    assert_eq!(
        remote_model.command_availability(SemanticCommandId::RemoteRetry, &desktop),
        CommandAvailability::Unavailable("studio is already answering".to_owned())
    );
}

#[test]
fn commands_reaching_an_unreachable_remote_fail_with_the_tuis_exact_sentence() {
    let mut m = model();
    let studio = turn_to_remote(&mut m, "studio");
    make_remote_unreachable(&mut m, &studio, None);
    let ctx = AvailabilityContext::for_desktop();

    for command in listed_commands() {
        let availability = m.command_availability(command.id, &ctx);
        if command.reach == SemanticReach::Origin {
            assert_eq!(
                availability,
                CommandAvailability::Unavailable(
                    "studio is unreachable; this waits until it answers".to_owned()
                ),
                "{} reaches the Origin and must dim on an Unreachable Remote",
                command.id.as_str()
            );
        } else {
            assert_ne!(
                availability.reason(),
                Some("studio is unreachable; this waits until it answers"),
                "{} is Client-local and must not dim for Unreachable Remote",
                command.id.as_str()
            );
        }
    }

    // With an UnreachableReason, the brief reason is woven into the sentence identically to the TUI.
    make_remote_unreachable(
        &mut m,
        &studio,
        Some(UnreachableReason::RelayLoginNeeded {
            relay: "https://relay.example".to_owned(),
        }),
    );
    assert_eq!(
        m.command_availability(SemanticCommandId::SessionNew, &ctx),
        CommandAvailability::Unavailable(
            "studio is unreachable · login needed at https://relay.example; this waits until it answers"
                .to_owned()
        )
    );
}

#[test]
fn client_specific_commands_are_unavailable_on_the_other_client() {
    let m = model();
    let desktop = AvailabilityContext::for_desktop();
    let tui = AvailabilityContext::for_tui();

    for command in tui_slash_commands() {
        let availability = m.command_availability(command.id, &desktop);
        let reason = availability
            .reason()
            .expect("TUI slash command is unavailable on desktop");
        assert!(
            reason.contains("isn't in the desktop app yet"),
            "{}: {reason}",
            command.id.as_str()
        );
    }

    for id in [
        SemanticCommandId::CommandPaletteOpen,
        SemanticCommandId::SidebarScopeChoose,
        SemanticCommandId::ServerRestart,
        SemanticCommandId::TranscriptFocus,
    ] {
        let availability = m.command_availability(id, &tui);
        let reason = availability
            .reason()
            .expect("desktop command is unavailable in the TUI");
        assert!(reason.contains("desktop app"), "{}: {reason}", id.as_str());
    }
}

#[test]
fn toggle_titles_follow_state_and_window_titles_follow_client() {
    let session = snapshot();
    let mut m = open_on(&session);
    let hidden = PaneVisibility {
        sidebar_shown: false,
        aside_shown: false,
    };
    let shown = PaneVisibility {
        sidebar_shown: true,
        aside_shown: true,
    };

    assert_eq!(
        m.command_title(
            SemanticCommandId::SessionSettle,
            ClientKind::Desktop,
            hidden
        ),
        "Settle session"
    );
    // Load the open Session into the Sidebar listing as settled.
    m.sidebar_mut().ask_for_sessions();
    let requests = m.sidebar_mut().take_listing_requests();
    let summary = SessionSummary {
        checkout_state: None,
        session: session.session.clone(),
        title: "Settled".to_owned(),
        title_pending: false,
        icon: None,
        settled_at: Some(SessionTimestamp(42)),
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        remote_subsessions: Vec::new(),
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(42),
    };
    m.sidebar_mut().load(
        &requests[0],
        vec![SessionListItem::Readable(Box::new(summary))],
    );
    assert_eq!(
        m.command_title(
            SemanticCommandId::SessionSettle,
            ClientKind::Desktop,
            hidden
        ),
        "Unsettle session"
    );

    assert_eq!(
        m.command_title(
            SemanticCommandId::SidebarToggle,
            ClientKind::Desktop,
            hidden
        ),
        "Show sidebar"
    );
    assert_eq!(
        m.command_title(SemanticCommandId::SidebarToggle, ClientKind::Desktop, shown),
        "Hide sidebar"
    );
    assert_eq!(
        m.command_title(SemanticCommandId::AsideToggle, ClientKind::Desktop, hidden),
        "Show aside"
    );
    assert_eq!(
        m.command_title(SemanticCommandId::AsideToggle, ClientKind::Desktop, shown),
        "Hide aside"
    );

    // Fold and group postures flip from Expand to Collapse after toggling.
    let mut closed_defaults = EffectiveSettings::default();
    closed_defaults.transcript.default_fold_posture = FoldPosture::Folded;
    closed_defaults.transcript.groups = GroupPosture::Collapsed;
    set_settings(&mut m, closed_defaults);

    assert_eq!(
        m.command_title(
            SemanticCommandId::TranscriptFoldsToggle,
            ClientKind::Desktop,
            hidden
        ),
        "Expand all folds"
    );
    assert_eq!(
        m.command_title(
            SemanticCommandId::TranscriptGroupsToggle,
            ClientKind::Desktop,
            hidden
        ),
        "Expand all groups"
    );

    act(
        &mut m,
        ReaderAct::Command(SemanticSessionCommand::on_view(
            SemanticCommandId::TranscriptFoldsToggle,
        )),
    );
    act(
        &mut m,
        ReaderAct::Command(SemanticSessionCommand::on_view(
            SemanticCommandId::TranscriptGroupsToggle,
        )),
    );
    assert_eq!(
        m.command_title(
            SemanticCommandId::TranscriptFoldsToggle,
            ClientKind::Desktop,
            hidden
        ),
        "Collapse all folds"
    );
    assert_eq!(
        m.command_title(
            SemanticCommandId::TranscriptGroupsToggle,
            ClientKind::Desktop,
            hidden
        ),
        "Collapse all groups"
    );

    // Window-specific titles vs TUI titles.
    assert_eq!(
        m.command_title(
            SemanticCommandId::ApplicationExit,
            ClientKind::Desktop,
            hidden
        ),
        "Quit Shaman"
    );
    assert_eq!(
        m.command_title(SemanticCommandId::ApplicationExit, ClientKind::Tui, hidden),
        "Exit Shaman"
    );
    assert_eq!(
        m.command_title(SemanticCommandId::ApprovalOpen, ClientKind::Desktop, hidden),
        "Open the pending intervention"
    );
    assert_eq!(
        m.command_title(SemanticCommandId::ModelList, ClientKind::Desktop, hidden),
        "Choose model and posture"
    );
}
