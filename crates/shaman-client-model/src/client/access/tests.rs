use shaman_protocol::{
    AcpPermissions, Activity, ActivityId, AgentSelection, Approval, ApprovalId, ApprovalOutcome,
    ApprovalPosture, ApprovalPostureApplication, ApprovalSubject, ClaudePermissionMode,
    CodexApprovalPolicy, CodexSandboxMode, CopilotPermissions, ModelId, NotificationEvents, Origin,
    PathStyle, PeerCapability, PeerGrant, PeerGrantPreset, PeerRefusal, PostureCeiling,
    PromptDelivery, ProviderId, Remote, SessionApprovalPosture, SessionCatalogRevision,
    SessionCatalogSnapshot, SessionErrorCode, SessionId, SessionListItem, SessionReference,
    SessionSnapshot, SessionStandingInputs, SessionSummary, SessionTimestamp, TurnStatus,
    Workspace, WorkspacePaths,
};

use crate::{
    client::{AvailabilityContext, ClientModel, CommandAvailability},
    commands::SemanticCommandId,
    entrance::{Applied, ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{
        act, apply, catalog, hear_catalog, landing, listed, moment, own_lifecycle, paired,
        queued_prompt, snapshot, studio, submit, turn, write,
    },
    keys::ComposerAct,
    listing::{ListingScope, SessionListSurface},
    model_picker::PostureCycle,
    notifications::NotificationChange,
    session::AttachFailure,
    submission::ProvisionalSession,
};

const READ_ONLY: &str = "Read-only access on studio — ask its owner to allow operating sessions";

#[test]
fn reverse_wsl_pairing_has_no_windows_supervision_to_remove() {
    use crate::access::{RemoteTarget, RemovalTarget};

    let mut model = crate::fixtures::model();
    let mut windows = paired("windows", "windows-fp");
    windows.ways = vec![shaman_protocol::Way::Wsl { port: 1234 }];
    own_lifecycle(&mut model, ManagedEvent::Remotes(vec![windows.clone()]));
    let target = RemoteTarget::from(&windows);
    let words = target.words();
    let effects = model.removal_effects(&RemovalTarget::Remote(target), "Ubuntu", &words);
    assert!(effects.contains("Ubuntu loses access to windows"));
    assert!(!effects.contains("supervising"));
    assert!(!effects.contains("distribution"));
}

fn granting(grant: PeerGrant) -> Remote {
    Remote {
        capabilities: Some(grant.capabilities().to_vec()),
        posture_ceiling: Some(grant.posture_ceiling()),
        ..paired("studio", "studio-fp")
    }
}

/// This machine's Server says the Remote "studio" now grants `grant`.
fn grants(model: &mut ClientModel, grant: PeerGrant) -> Applied {
    own_lifecycle(model, ManagedEvent::Remotes(vec![granting(grant)]))
}

fn operating_to(ceiling: PostureCeiling) -> PeerGrant {
    PeerGrant::new(
        PeerGrantPreset::Operate.capabilities().iter().copied(),
        ceiling,
    )
}

/// A model whose Landing stands on "studio", which grants `grant`.
fn toward_studio(grant: PeerGrant) -> ClientModel {
    let mut model = crate::fixtures::model();
    grants(&mut model, grant);
    act(&mut model, ReaderAct::MoveLanding(studio()));
    model
}

/// A model with `session` of "studio"'s open, which grants `grant`.
fn open_there(session: &SessionSnapshot, grant: PeerGrant) -> ClientModel {
    let mut model = toward_studio(grant);
    act(
        &mut model,
        ReaderAct::OpenSession(
            SessionReference::new(studio(), session.session.id),
            moment(),
        ),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttached {
            snapshot: Box::new(session.clone()),
            moment: moment(),
        },
    );
    model
}

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

fn codex(approval_policy: CodexApprovalPolicy, sandbox_mode: CodexSandboxMode) -> ApprovalPosture {
    ApprovalPosture::Codex {
        approval_policy,
        sandbox_mode,
    }
}

fn under(posture: ApprovalPosture) -> SessionSnapshot {
    let mut session = snapshot();
    session.session.agent_selection = Some(AgentSelection {
        provider: posture.provider(),
        model: ModelId::new("model"),
        options: Vec::new(),
    });
    session.session.approval_posture = Some(SessionApprovalPosture {
        value: posture,
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    });
    session
}

/// A Session at work, which waits on a command's Approval.
fn waiting_on_an_approval() -> SessionSnapshot {
    let mut session = snapshot();
    let working = turn(None, TurnStatus::Active);
    let id = ApprovalId::new();
    session.pending_approvals.push(id);
    session.activities.push(Activity::Approval {
        id: ActivityId::new(),
        turn_id: working.id,
        approval: Approval {
            id,
            subject: ApprovalSubject::Command {
                command: "cargo test".to_owned(),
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
    session.turns.push(working);
    session
}

fn unavailable(model: &ClientModel, id: SemanticCommandId) -> Option<String> {
    match model.command_availability(id, &AvailabilityContext::for_desktop()) {
        CommandAvailability::Available => None,
        CommandAvailability::Unavailable(why) => Some(why),
    }
}

#[test]
fn a_command_its_remote_does_not_allow_says_why_and_the_rest_stand() {
    use SemanticCommandId as Id;
    let reading = PeerGrantPreset::Observe.grant();
    let model = open_there(&snapshot(), reading.clone());
    for id in [
        Id::SessionSettle,
        Id::SessionRename,
        Id::SessionMove,
        Id::SessionDelete,
        Id::SessionCompact,
        Id::ModelList,
        Id::ApprovalPostureCycle,
        Id::ApprovalPostureLowerToCeiling,
        Id::WorktreeRemove,
        Id::WorkspaceIconChoose,
        Id::WorkspaceDescriptionSave,
    ] {
        assert_eq!(
            unavailable(&model, id).as_deref(),
            Some(READ_ONLY),
            "{id:?}"
        );
    }
    assert_eq!(
        unavailable(&model, Id::WorkspaceBrowse).as_deref(),
        Some("Directory browsing is not allowed on studio")
    );
    assert_eq!(
        model
            .why_metrics_not_allowed(&Origin::Remote("studio".to_owned()))
            .as_deref(),
        Some("Usage metrics are not allowed on studio")
    );
    for id in [
        // The Landing is gone to, and says itself that none begins there.
        Id::SessionNew,
        Id::SessionList,
        Id::WorkspaceList,
        Id::SessionContext,
        // The view opens, and says itself what its machine does not allow.
        Id::MetricsShow,
        Id::MetricsRefresh,
    ] {
        assert_eq!(unavailable(&model, id), None, "{id:?}");
    }

    for (id, operates) in [
        (Id::SessionDelete, true),
        (Id::SubagentStop, true),
        (Id::WorkspaceIconChoose, true),
        (Id::RemoteIconChoose, false),
        (Id::SubagentOpen, false),
        (Id::WorkspaceBrowse, false),
    ] {
        assert_eq!(super::operates_sessions(id), operates, "{id:?}");
    }

    let model = open_there(&snapshot(), PeerGrantPreset::Full.grant());
    for id in [Id::SessionNew, Id::SessionRename, Id::WorkspaceBrowse] {
        assert_eq!(unavailable(&model, id), None, "{id:?}");
    }
}

#[test]
fn nothing_is_sent_where_sessions_may_only_be_read_and_the_draft_stays() {
    let mut model = open_there(&snapshot(), PeerGrantPreset::Observe.grant());
    write(&mut model, "carry on");
    let applied = submit(&mut model, PromptDelivery::Steer);
    assert_eq!(applied.transition, ClientTransition::Continue);
    assert_eq!(model.drafts().text(&model.draft_in_view()), "carry on");
    assert!(!model.composer_button().enabled);
    assert!(!model.composer_agent_reading().interactive);

    grants(&mut model, PeerGrantPreset::Operate.grant());
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::AdmitPrompt { .. }
    ));
}

#[test]
fn what_a_read_only_session_waits_on_is_seen_and_never_presented() {
    let mut model = open_there(&waiting_on_an_approval(), PeerGrantPreset::Observe.grant());
    assert!(model.interventions_are_read_only());
    assert!(
        !model.interventions_are_held(),
        "it is shown, unlike one whose Remote does not answer"
    );
    assert!(model.present_intervention(false, moment()).is_none());
    assert!(!model.has_open_intervention());
    assert_eq!(model.pending_intervention_count(), 0);
    assert!(model.interrupt_target().is_none());

    // Allowed meanwhile, it is asked of its reader; narrowed again, it goes.
    grants(&mut model, PeerGrantPreset::Operate.grant());
    model.present_intervention(false, moment());
    assert!(model.has_open_intervention());
    grants(&mut model, PeerGrantPreset::Observe.grant());
    assert!(!model.has_open_intervention());
}

#[test]
fn a_session_above_the_ceiling_takes_no_prompt_until_it_is_lowered() {
    let session = under(claude(ClaudePermissionMode::BypassPermissions));
    let mut model = open_there(&session, PeerGrantPreset::Operate.grant());
    write(&mut model, "carry on");

    let above = model.open_above_ceiling().expect("it is above the limit");
    assert_eq!(
        above.words,
        "This session's approval posture (Allow everything) exceeds your routine limit on \
         studio. Lower it to send prompts."
    );
    assert_eq!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::Continue
    );
    assert_eq!(model.drafts().text(&model.draft_in_view()), "carry on");
    assert!(!model.composer_button().enabled);
    assert_eq!(
        unavailable(&model, SemanticCommandId::SessionCompact),
        Some(above.words)
    );
    assert_eq!(unavailable(&model, SemanticCommandId::ModelList), None);

    let (asked_of, request) = model.lower_posture_request().expect("it can be lowered");
    assert_eq!(asked_of.session_id, session.session.id);
    assert_eq!(
        request.posture,
        Some(claude(ClaudePermissionMode::AcceptEdits))
    );
    model.note_posture_update_started(asked_of, request);
    assert_eq!(
        model.lower_posture_request(),
        None,
        "it is being asked already"
    );
}

#[test]
fn work_above_the_ceiling_can_still_be_stopped() {
    let mut session = under(claude(ClaudePermissionMode::BypassPermissions));
    session.turns.push(turn(None, TurnStatus::Active));
    let model = open_there(&session, PeerGrantPreset::Operate.grant());
    assert!(model.interrupt_target().is_some());
    let button = model.composer_button();
    assert!(matches!(button.act, ComposerAct::Stop { .. }) && button.enabled);
}

/// Whether it is picked by the pointer or selected by the keys.
#[test]
fn a_queued_prompt_is_not_promoted_above_the_ceiling() {
    let mut session = under(claude(ClaudePermissionMode::BypassPermissions));
    session.turns.push(turn(None, TurnStatus::Active));
    let queued = queued_prompt("wait your turn", 9);
    let id = queued.id;
    session.prompts.push(queued);
    for act_by in [
        ReaderAct::PromoteQueuedPrompt(id),
        ReaderAct::PromoteSelectedPrompt,
    ] {
        let mut model = open_there(&session, PeerGrantPreset::Operate.grant());
        act(&mut model, ReaderAct::OpenQueuedPrompts);
        assert_eq!(
            act(&mut model, act_by.clone()).transition,
            ClientTransition::Continue
        );
        assert!(
            model
                .composer_line()
                .is_some_and(|said| said.contains("exceeds your routine limit on studio"))
        );

        let mut model = open_there(&session, PeerGrantPreset::Full.grant());
        act(&mut model, ReaderAct::OpenQueuedPrompts);
        assert!(matches!(
            act(&mut model, act_by).transition,
            ClientTransition::PromotePrompt { .. }
        ));
    }
}

/// Above the ceiling a queued Prompt is still taken back, which sends nothing.
#[test]
fn a_queued_prompt_is_cancelled_and_edited_above_the_ceiling() {
    let mut session = under(claude(ClaudePermissionMode::BypassPermissions));
    session.turns.push(turn(None, TurnStatus::Active));
    let queued = queued_prompt("wait your turn", 9);
    let id = queued.id;
    session.prompts.push(queued);
    for act_by in [
        ReaderAct::CancelQueuedPrompt(id),
        ReaderAct::CancelSelectedPrompt,
        ReaderAct::EditQueuedPrompt(id),
        ReaderAct::EditSelectedPrompt,
    ] {
        let mut model = open_there(&session, PeerGrantPreset::Operate.grant());
        act(&mut model, ReaderAct::OpenQueuedPrompts);
        assert!(
            matches!(
                act(&mut model, act_by.clone()).transition,
                ClientTransition::CancelPrompt { prompt_id, .. } if prompt_id == id
            ),
            "{act_by:?}"
        );
    }
}

/// Whether it is picked by the pointer or selected by the keys, and whether the
/// queue was opened before the Remote narrowed what it allows or not.
#[test]
fn nothing_is_asked_of_a_queued_prompt_where_sessions_may_only_be_read() {
    let mut session = snapshot();
    session.turns.push(turn(None, TurnStatus::Active));
    let queued = queued_prompt("wait your turn", 9);
    let id = queued.id;
    session.prompts.push(queued);
    for act_by in [
        ReaderAct::PromoteQueuedPrompt(id),
        ReaderAct::PromoteSelectedPrompt,
        ReaderAct::CancelQueuedPrompt(id),
        ReaderAct::CancelSelectedPrompt,
        ReaderAct::EditQueuedPrompt(id),
        ReaderAct::EditSelectedPrompt,
    ] {
        let mut model = open_there(&session, PeerGrantPreset::Operate.grant());
        act(&mut model, ReaderAct::OpenQueuedPrompts);
        grants(&mut model, PeerGrantPreset::Observe.grant());
        assert_eq!(
            act(&mut model, act_by.clone()).transition,
            ClientTransition::Continue,
            "{act_by:?}"
        );
        assert_eq!(model.composer_line(), Some(READ_ONLY), "{act_by:?}");

        // Allowed again, it is asked as ever, nothing having been given up.
        grants(&mut model, PeerGrantPreset::Operate.grant());
        assert_ne!(
            act(&mut model, act_by.clone()).transition,
            ClientTransition::Continue,
            "{act_by:?}"
        );
    }
}

#[test]
fn cycling_the_posture_stays_within_the_ceiling() {
    let mut at = claude(ClaudePermissionMode::AcceptEdits);
    let mut seen = Vec::new();
    for _ in 0..3 {
        let model = open_there(&under(at.clone()), operating_to(PostureCeiling::Routine));
        let PostureCycle::Session { request, .. } = model.plan_approval_posture_cycle() else {
            panic!("another posture is allowed");
        };
        at = request.posture.expect("a posture");
        assert!(PostureCeiling::Routine.allows(&at), "{at:?}");
        seen.push(at.clone());
    }
    assert_ne!(seen[0], claude(ClaudePermissionMode::AcceptEdits));

    let only_one = open_there(
        &under(claude(ClaudePermissionMode::Default)),
        operating_to(PostureCeiling::Ask),
    );
    assert_eq!(
        only_one.plan_approval_posture_cycle(),
        PostureCycle::Unavailable("Capped at ask by studio".to_owned())
    );
}

/// What a Remote's Setting gives may be past the ceiling for all this side knows
/// until that Remote tells it one this build reads, so the picker offers no
/// following of it, and takes none, until then.
#[test]
fn a_setting_a_remote_has_not_told_is_followed_only_where_nothing_limits_this_side() {
    let follow = |grant: PeerGrant, pinned: bool, told: Option<ApprovalPosture>| {
        let mut session = under(claude(ClaudePermissionMode::AcceptEdits));
        session.session.approval_posture.as_mut().unwrap().pinned = pinned;
        let mut model = open_there(&session, grant);
        let mut provider = listed("claude", "Claude", None, None);
        provider.approval_posture = told;
        hear_catalog(&mut model, &studio(), vec![provider]);
        let settings = shaman_protocol::EffectiveSettings::default();
        let _ = model.model_picker_mut().open(
            session.session.agent_selection.as_ref(),
            None,
            session.session.approval_posture.clone(),
            true,
        );
        let section = model
            .model_picker()
            .posture_section(&settings)
            .expect("claude takes a posture");
        let drawn = section.groups[0]
            .follow_setting
            .clone()
            .expect("a row that follows the setting")
            .why_not_allowed;
        assert_eq!(
            drawn,
            model.why_open_session_may_not_follow_its_setting(),
            "the pickers agree"
        );
        assert_eq!(
            model.model_picker_mut().choose_posture_follow_setting(),
            drawn.is_none(),
            "what is drawn is what is taken"
        );
        drawn
    };
    let routine = || operating_to(PostureCeiling::Routine);
    let unknown = "Not known to be within studio's limit";
    assert_eq!(follow(routine(), true, None).as_deref(), Some(unknown));
    let unread = claude(ClaudePermissionMode::Unknown);
    assert_eq!(
        follow(routine(), true, Some(unread)).as_deref(),
        Some(unknown)
    );
    assert_eq!(
        follow(
            routine(),
            true,
            Some(claude(ClaudePermissionMode::BypassPermissions))
        )
        .as_deref(),
        Some("Capped at routine by studio")
    );
    assert_eq!(
        follow(operating_to(PostureCeiling::Unknown), true, None).as_deref(),
        Some("Update Shaman here to read this remote's posture limit")
    );
    let within = claude(ClaudePermissionMode::Default);
    assert_eq!(follow(routine(), true, Some(within)), None);
    assert_eq!(
        follow(routine(), false, None),
        None,
        "a session following it shows what it gives"
    );
    assert_eq!(follow(PeerGrantPreset::Full.grant(), true, None), None);
}

/// A posture a newer Remote holds and this build does not know is one no cycle leads back to.
#[test]
fn a_posture_this_build_does_not_know_is_cycled_from_for_every_provider() {
    let unknown = [
        codex(
            CodexApprovalPolicy::Unknown,
            CodexSandboxMode::DangerFullAccess,
        ),
        codex(CodexApprovalPolicy::Unknown, CodexSandboxMode::ReadOnly),
        codex(CodexApprovalPolicy::Never, CodexSandboxMode::Unknown),
        claude(ClaudePermissionMode::Unknown),
        ApprovalPosture::Copilot {
            permissions: CopilotPermissions::Unknown,
        },
        ApprovalPosture::Acp {
            provider_id: ProviderId::new("gemini"),
            permissions: AcpPermissions::Unknown,
        },
        ApprovalPosture::Unknown,
    ];
    for posture in unknown {
        for ceiling in PostureCeiling::ALL
            .into_iter()
            .chain([PostureCeiling::Unknown])
        {
            let model = open_there(&under(posture.clone()), operating_to(ceiling));
            match model.plan_approval_posture_cycle() {
                PostureCycle::Session { request, .. } => {
                    let next = request.posture.expect("a posture");
                    assert!(ceiling.allows(&next), "{next:?} under {ceiling:?}");
                }
                PostureCycle::Unavailable(why) => assert!(!why.is_empty()),
                PostureCycle::Landing(_) => panic!("a session is open"),
            }
        }
    }
    let capped = open_there(
        &under(codex(
            CodexApprovalPolicy::Unknown,
            CodexSandboxMode::DangerFullAccess,
        )),
        operating_to(PostureCeiling::Contained),
    );
    assert_eq!(
        capped.plan_approval_posture_cycle(),
        PostureCycle::Unavailable("Capped at contained by studio".to_owned())
    );
}

#[test]
fn the_landing_says_the_posture_the_ceiling_leaves() {
    let mut model = toward_studio(operating_to(PostureCeiling::Ask));
    let mut provider = listed("claude", "Claude", None, None);
    provider.approval_posture = Some(claude(ClaudePermissionMode::AcceptEdits));
    hear_catalog(&mut model, &studio(), vec![provider]);
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("model"),
            options: Vec::new(),
        }),
    );
    let reading = model.composer_agent_reading();
    assert_eq!(
        reading.posture_words.as_deref(),
        Some("Ask each time (capped)")
    );
    assert!(reading.interactive);

    grants(&mut model, operating_to(PostureCeiling::Unrestricted));
    model.set_landing_approval_posture(Some(claude(ClaudePermissionMode::BypassPermissions)));
    grants(&mut model, operating_to(PostureCeiling::Ask));
    assert_eq!(
        model.landing_approval_posture(),
        None,
        "one chosen before the limit is let go of rather than refused"
    );
}

/// Codex's two dimensions would otherwise each keep the other past the ceiling.
#[test]
fn a_posture_row_is_disabled_by_its_own_dimension_alone() {
    let mut model = open_there(
        &under(codex(
            CodexApprovalPolicy::Never,
            CodexSandboxMode::DangerFullAccess,
        )),
        operating_to(PostureCeiling::Routine),
    );
    let posture = model
        .open()
        .snapshot()
        .and_then(|open| open.session.approval_posture.clone());
    let selection = model.agent_selection();
    let scope = selection.as_ref().map(|chosen| chosen.provider.clone());
    model
        .model_picker_mut()
        .open(selection.as_ref(), scope, posture, true);
    let settings = model.settings().clone();
    let section = model
        .model_picker()
        .posture_section(&settings)
        .expect("Codex has a posture");
    let why = |group: usize| {
        section.groups[group]
            .rows
            .iter()
            .map(|row| (row.native, row.why_not_allowed.clone()))
            .collect::<Vec<_>>()
    };
    let capped = Some("Capped at routine by studio".to_owned());
    assert_eq!(
        why(0),
        [
            ("untrusted", None),
            ("on-request", None),
            ("never", capped.clone())
        ]
    );
    assert_eq!(
        why(1),
        [
            ("read-only", None),
            ("workspace-write", None),
            ("danger-full-access", capped)
        ]
    );
    assert!(!model.model_picker().can_apply(), "nothing was chosen yet");

    let on_request = section.groups[0].rows[1].value.clone();
    assert!(model.model_picker_mut().choose_posture_override(on_request));
    assert!(!model.model_picker_mut().choose_posture_override(codex(
        CodexApprovalPolicy::Never,
        CodexSandboxMode::WorkspaceWrite
    )));
    let applied = model.model_picker_mut().apply().expect("it may be used");
    assert_eq!(
        applied.posture.and_then(|request| request.posture),
        Some(codex(
            CodexApprovalPolicy::OnRequest,
            CodexSandboxMode::WorkspaceWrite
        ))
    );
}

fn listed_item(pending: bool) -> SessionListItem {
    let session = snapshot().session;
    SessionListItem::Readable(Box::new(SessionSummary {
        checkout_state: None,
        title: "Plan".to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: SessionStandingInputs {
            pending_approvals: pending.then(ApprovalId::new).into_iter().collect(),
            ..SessionStandingInputs::default()
        },
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(1),
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        session,
    }))
}

/// Answers whatever the Sidebar asks of "studio" with `sessions`, and how many
/// listings that was.
fn answer_sidebar(model: &mut ClientModel, sessions: &[SessionListItem]) -> usize {
    let asked = model.sidebar_mut().take_listing_requests();
    answer(model, asked, sessions)
}

/// Answers each of `asked` made of "studio" with `sessions`, and this
/// machine's with none.
fn answer(
    model: &mut ClientModel,
    asked: Vec<crate::listing::SessionListRequest>,
    sessions: &[SessionListItem],
) -> usize {
    let mut of_studio = 0;
    for request in &asked {
        let held = if request.origin() == &studio() {
            of_studio += 1;
            sessions.to_vec()
        } else {
            Vec::new()
        };
        model.sidebar_mut().load(request, held);
    }
    of_studio
}

#[test]
fn rows_of_a_remote_that_is_paused_go_and_come_back_once_it_allows_them() {
    let mut model = toward_studio(PeerGrantPreset::Full.grant());
    let joined = model
        .sidebar_mut()
        .take_remotes(&[granting(PeerGrantPreset::Full.grant())]);
    assert_eq!(answer(&mut model, joined, &[listed_item(false)]), 1);
    assert_eq!(model.sidebar().sessions().len(), 1);

    grants(&mut model, PeerGrant::new([], PostureCeiling::Routine));
    assert!(!model.access_on(&studio()).reads());
    assert!(model.sidebar().sessions().is_empty());
    model
        .sidebar_mut()
        .choose_scope(ListingScope::Origin(studio()));
    assert_eq!(model.sidebar().empty_reading(false), None);
    model.sidebar_mut().ask_for_sessions();
    assert_eq!(answer_sidebar(&mut model, &[]), 0, "nothing is asked of it");
    assert!(!model.sidebar().is_loading());

    grants(&mut model, PeerGrantPreset::Full.grant());
    assert_eq!(answer_sidebar(&mut model, &[listed_item(false)]), 1);
    assert_eq!(model.sidebar().sessions().len(), 1);
}

/// "studio"'s catalog, read whole, holding `sessions`.
fn read_whole(sessions: &[&SessionListItem]) -> ManagedEvent {
    ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
        workspace_paths: WorkspacePaths {
            home: None,
            style: PathStyle::Unix,
            sidekick_workspace: None,
        },
        revision: SessionCatalogRevision(1),
        session_ids: sessions.iter().map(|item| item.id()).collect(),
        checkout_states: Vec::new(),
    })
}

fn refusal(required: Option<PeerCapability>) -> PeerRefusal {
    PeerRefusal {
        code: SessionErrorCode::PeerCapabilityRequired,
        message: "Not today.".to_owned(),
        required,
        posture_ceiling: None,
    }
}

/// A Remote may refuse its catalog before this machine's Server has said what
/// it now allows, and one older than that saying says nothing at all.
#[test]
fn a_catalog_refused_withholds_its_sessions_until_it_is_read_again() {
    let mut model = crate::fixtures::model();
    own_lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![paired("studio", "studio-fp")]),
    );
    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert_eq!(model.access_in_view().tag(), None);

    catalog(
        &mut model,
        &studio(),
        ManagedEvent::RemoteForbidden(refusal(Some(PeerCapability::SessionsRead))),
    );
    assert_eq!(
        model.access_in_view().tag().as_deref(),
        Some("sessions not allowed")
    );
    assert!(!model.access_on(&studio()).reads());
    assert!(!model.connection().is_unreachable(&studio()));

    catalog(&mut model, &studio(), read_whole(&[]));
    assert_eq!(model.access_in_view().tag(), None);
    assert!(model.access_on(&studio()).reads());
}

#[test]
fn a_grant_that_comes_to_allow_reading_ends_what_was_refused_before_it() {
    let mut model = toward_studio(PeerGrantPreset::Operate.grant());
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::RemoteForbidden(refusal(None)),
    );
    grants(&mut model, PeerGrantPreset::Operate.grant());
    assert!(
        !model.access_on(&studio()).reads(),
        "a listing saying nothing new does not lift it"
    );
    grants(&mut model, PeerGrant::new([], PostureCeiling::Routine));
    assert_eq!(model.access_in_view().tag().as_deref(), Some("paused"));
    grants(&mut model, PeerGrantPreset::Operate.grant());
    assert!(model.access_on(&studio()).reads());
}

#[test]
fn an_open_transcript_stays_and_says_it_is_kept_up_no_more() {
    let mut model = open_there(&snapshot(), PeerGrantPreset::Full.grant());
    assert_eq!(model.transcript_is_stale(), None);
    grants(&mut model, PeerGrant::new([], PostureCeiling::Routine));
    assert!(model.open().snapshot().is_some());
    assert_eq!(
        model.transcript_is_stale().as_deref(),
        Some("Access to studio is paused, so this session is no longer kept up to date here")
    );
    grants(&mut model, PeerGrantPreset::Full.grant());
    assert_eq!(model.transcript_is_stale(), None);
}

#[test]
fn a_session_that_could_not_be_opened_is_attached_once_it_may_be_read() {
    let mut model = toward_studio(PeerGrant::new([], PostureCeiling::Ask));
    let session = SessionReference::new(studio(), SessionId::new());
    act(
        &mut model,
        ReaderAct::OpenSession(session.clone(), moment()),
    );
    apply(
        &mut model,
        ClientEvent::SessionAttachFailed(AttachFailure::other("403 Forbidden")),
    );
    assert_eq!(
        model.open().opening_error(),
        Some("Could not load session: Access to studio is paused. Its owner can resume it there.")
    );
    let applied = grants(&mut model, PeerGrantPreset::Observe.grant());
    assert_eq!(applied.reattach, Some(session));
    assert_eq!(model.open().opening_error(), None);
    assert!(model.open().is_loading());
}

#[test]
fn a_read_only_remotes_interventions_call_nobody_until_they_may_be_answered() {
    let mut model = crate::fixtures::model();
    assert_eq!(
        model.settings().notifications.events,
        NotificationEvents::All
    );
    apply(&mut model, ClientEvent::AttentionChanged(false));
    grants(&mut model, PeerGrantPreset::Operate.grant());
    model.hold_paired_remote_catalogs(true);
    let waiting = listed_item(true);
    let quiet = {
        let mut item = waiting.clone();
        if let SessionListItem::Readable(summary) = &mut item {
            summary.standing_inputs.pending_approvals.clear();
        }
        item
    };
    let list = |model: &mut ClientModel, sessions: Vec<SessionListItem>| {
        let mut notifications = Vec::new();
        for request in model.take_notification_listing_requests() {
            assert_eq!(request.surface(), SessionListSurface::Notifications);
            notifications.extend(
                apply(
                    model,
                    ClientEvent::SessionsListed {
                        request,
                        sessions: sessions.clone(),
                        moment: moment(),
                    },
                )
                .notifications,
            );
        }
        notifications
    };
    assert_eq!(list(&mut model, vec![quiet]), []);
    let moved = || read_whole(&[&waiting]);
    catalog(&mut model, &studio(), moved());
    assert!(matches!(
        list(&mut model, vec![waiting.clone()])[..],
        [NotificationChange::Raise(_)]
    ));

    let narrowed = grants(&mut model, PeerGrantPreset::Observe.grant());
    assert!(matches!(
        narrowed.notifications[..],
        [NotificationChange::Withdraw(_)]
    ));
    catalog(&mut model, &studio(), moved());
    assert_eq!(list(&mut model, vec![waiting.clone()]), []);

    let allowed = grants(&mut model, PeerGrantPreset::Operate.grant());
    assert!(matches!(
        allowed.notifications[..],
        [NotificationChange::Raise(_)]
    ));
}

#[test]
fn a_session_a_remote_refuses_to_begin_offers_no_retry_and_gives_its_prompt_back() {
    let mut model = toward_studio(PeerGrantPreset::Operate.grant());
    write(&mut model, "begin");
    let ClientTransition::CreateSession { attempt, request } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("a Session is asked for");
    };
    apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: Some(SessionErrorCode::PeerCapabilityRequired),
            error: READ_ONLY.to_owned(),
        },
    );
    let claim = model.provisional().expect("it keeps the view");
    assert!(claim.refused() && claim.is_forbidden() && !claim.can_manual_retry());
    assert_eq!(model.drafts().text(&model.draft_in_view()), "begin");
    assert_eq!(model.composer_button().act, ComposerAct::Send);
    assert_eq!(
        act(&mut model, ReaderAct::RetryClaim { landing: landing() }).transition,
        ClientTransition::Continue
    );

    // Sent again, as it stands or changed, it is the same claim's Prompt.
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::CreateSession { .. }
    ));
    assert!(!model.provisional().is_some_and(ProvisionalSession::refused));
}

#[test]
fn this_machines_own_sessions_are_limited_by_nothing() {
    let mut model = crate::fixtures::open_on(&waiting_on_an_approval());
    grants(&mut model, PeerGrant::new([], PostureCeiling::Ask));
    assert_eq!(model.landing_origin(), &Origin::Local);
    assert!(!model.interventions_are_read_only());
    assert_eq!(model.pending_intervention_count(), 1);
    assert_eq!(unavailable(&model, SemanticCommandId::SessionNew), None);
    assert_eq!(model.access_in_view().why_not_operated(), None);
}

/// What changes a Session from its row, or from a Subagent's, is refused before it is asked, as it is from the
/// composer.
#[test]
fn a_session_that_may_only_be_read_is_neither_settled_stopped_moved_nor_deleted() {
    let mut model = toward_studio(PeerGrantPreset::Observe.grant());
    let there = SessionReference::new(studio(), SessionId::new());
    let here = SessionReference::new(Origin::Local, SessionId::new());
    for refused in [
        ReaderAct::Settle {
            session: there.clone(),
            settled: true,
        },
        ReaderAct::StopSubagent(there.clone()),
        ReaderAct::MoveTo {
            session: there.clone(),
            destination: shaman_protocol::MoveDestination::Directory {
                path: "there".into(),
            },
        },
    ] {
        let applied = act(&mut model, refused);
        assert!(matches!(applied.transition, ClientTransition::Continue));
        assert_eq!(model.composer_line(), Some(READ_ONLY));
    }
    assert!(!model.is_moving(&there));
    assert_eq!(
        model.delete_session_refusal(&there).as_deref(),
        Some(READ_ONLY)
    );
    assert_eq!(model.delete_session_refusal(&here), None);
    let applied = act(
        &mut model,
        ReaderAct::Settle {
            session: here,
            settled: true,
        },
    );
    assert!(matches!(
        applied.transition,
        ClientTransition::SettleSession { .. }
    ));
}

/// The one settled map goes by a Remote's new name everywhere at once, its words with it, and nothing is asked again.
#[test]
fn what_a_remote_allows_goes_with_it_as_it_is_renamed() {
    let mut model = toward_studio(PeerGrant::new([], PostureCeiling::Ask));
    let joined = model
        .sidebar_mut()
        .take_remotes(&[granting(PeerGrant::new([], PostureCeiling::Ask))]);
    assert!(
        joined.is_empty(),
        "nothing is asked of a Remote that is paused"
    );
    let renamed = Remote {
        name: "atelier".to_owned(),
        ..granting(PeerGrant::new([], PostureCeiling::Ask))
    };
    own_lifecycle(&mut model, ManagedEvent::Remotes(vec![renamed]));
    let atelier = Origin::Remote("atelier".to_owned());
    assert_eq!(model.landing_origin(), &atelier);
    assert_eq!(
        model.access_in_view().why_unreadable().as_deref(),
        Some("Access to atelier is paused. Its owner can resume it there.")
    );
    assert!(model.access_on(&studio()).reads(), "nothing goes by it now");
    model.sidebar_mut().ask_for_sessions();
    let asked = model.sidebar_mut().take_listing_requests();
    assert!(asked.iter().all(|ask| ask.origin() == &Origin::Local));
}

#[test]
fn a_landing_where_directories_may_not_be_browsed_says_to_choose_a_workspace() {
    let mut model = toward_studio(PeerGrant::new(
        [
            PeerCapability::SessionsRead,
            PeerCapability::SessionsOperate,
        ],
        PostureCeiling::Unrestricted,
    ));
    crate::landing::finding::tests::list(&mut model, &studio(), Vec::new());
    crate::landing::finding::tests::list_sessions(&mut model, &studio(), Vec::new());
    assert!(model.next_landing_step().is_none());
    assert!(model.landing_stands_nowhere());
    assert!(model.why_browsing_not_allowed(&studio()).is_some());
    write(&mut model, "Begin there");
    act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing: crate::submission::LandingPlace {
                execution_directory: None,
                ..landing()
            },
        },
    );
    assert_eq!(
        model.composer_line(),
        Some(crate::landing::CHOOSE_WORKSPACE)
    );

    let workspace = Workspace::directory(std::path::PathBuf::from("work"));
    let place = model.workspace_as_listed(workspace.clone());
    assert_eq!(
        place.execution_directory.map(|directory| directory.path),
        Some(workspace.path)
    );
}

#[test]
fn a_remote_can_allow_listing_and_stopping_watches_without_starting_one() {
    let mut model = open_there(&snapshot(), PeerGrantPreset::Observe.grant());
    assert_eq!(unavailable(&model, SemanticCommandId::WatchesOpen), None);
    assert_eq!(
        unavailable(&model, SemanticCommandId::PullRequestUnwatch).as_deref(),
        Some(READ_ONLY)
    );
    grants(
        &mut model,
        PeerGrant::new(
            [
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ],
            PostureCeiling::Routine,
        ),
    );
    assert_eq!(
        unavailable(&model, SemanticCommandId::PullRequestUnwatch),
        None
    );
    assert_eq!(
        unavailable(&model, SemanticCommandId::Watch).as_deref(),
        Some("Reading GitHub is not allowed on studio")
    );
}

#[test]
fn a_composer_with_only_session_access_never_asks_for_reference_suggestions() {
    let mut model = open_there(
        &snapshot(),
        PeerGrant::new(
            [
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ],
            PostureCeiling::Routine,
        ),
    );
    assert!(model.reference_completions("#42").is_empty());
    assert!(!model.take_work_asks().iter().any(|ask| matches!(
        ask.request,
        crate::pull_request_work::WorkRequest::References(_)
    )));
}
