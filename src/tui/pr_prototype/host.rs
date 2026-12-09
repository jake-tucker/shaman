//! Populates and synchronizes a **100% real** Shaman `Application` (`TuiState` +
//! `render_with_slots`) offline with realistic fixture Sessions, Transcript, Checkout States,
//! Watches, and Subagent Tree so the PR UX prototype (#1063) renders inside the actual Shaman TUI.

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use shaman_client_model::events::{ManagedEvent, SubagentTreeEvent};

use crate::{
    protocol::{
        Activity, ActivityId, ActivityStatus, AgentSelection, AppearanceSettings, AsideSettings,
        AsideVisibility, CheckoutAssociation, CheckoutId, CheckoutKind, CheckoutRevision,
        CheckoutSummary, ContextFill, EffectiveSettings, ExecutionDirectory, Health,
        LifecycleState, Message, MessageId, MessageRole, MessageStatus, ModelAvailability,
        ModelCatalog, ModelDescriptor, ModelId, Outlook, Prompt, PromptDelivery, PromptId,
        PromptOrder, PromptStatus, ProviderCatalogStatus, ProviderId, ProviderKind,
        ProviderModelCatalog, RepositoryId, ServerIdentity, Session, SessionCatalogRevision, SessionCatalogSnapshot, SessionId, SessionListItem,
        SessionReference, SessionRevision, SessionSnapshot, SessionStandingInputs, SessionStatus,
        SessionSummary, SessionTimestamp, SettingsSnapshot, SidebarSettings, SidebarVisibility,
        SourceControlAvailability, SubagentTreeEntry, SubagentTreeRevision, SubagentTreeSnapshot,
        SubagentTreeTopLevel, TranscriptItem, Turn, TurnId, TurnStatus, WatchSummary, Workspace,
        WorkspacePaths,
    },
    terminal::TerminalFacts,
    tui::state::{Application, ApplicationEvent, ApplicationTransition},
};

use super::state::{ProtoState, SessionActivity, SidebarSession};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1_765_000_000_000)
}

fn checkout_summary(workspace: &Path, branch: &str, seed: u128) -> CheckoutSummary {
    let cid = CheckoutId(format!("proto-co-{seed}"));
    let rid = RepositoryId("proto-repo-shaman".to_owned());
    CheckoutSummary {
        association: CheckoutAssociation {
            recovery_revision: None,
            reclaim: None,
            id: cid,
            repository: rid,
            root: workspace.to_owned(),
            kind: if seed == 1 {
                CheckoutKind::Main
            } else {
                CheckoutKind::Linked
            },
        },
        revision: Some(CheckoutRevision::Branch {
            name: branch.to_owned(),
            commit: Some("9c4e21a".to_owned()),
        }),
        availability: SourceControlAvailability::Available,
    }
}

fn age_offset_ms(age: &str) -> u64 {
    if let Some(m) = age.strip_suffix('m').and_then(|s| s.parse::<u64>().ok()) {
        m * 60_000
    } else if let Some(h) = age.strip_suffix('h').and_then(|s| s.parse::<u64>().ok()) {
        h * 3_600_000
    } else if let Some(d) = age.strip_suffix('d').and_then(|s| s.parse::<u64>().ok()) {
        d * 86_400_000
    } else {
        120_000
    }
}

fn build_session_list(proto: &ProtoState, workspace: &Path) -> Vec<SessionListItem> {
    let now = now_ms();
    let icons = [
        Some("git-pull-request"),
        Some("refresh-cw"),
        Some("database"),
        Some("shield"),
        Some("wrench"),
        Some("check"),
    ];

    proto
        .sessions
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let offset = age_offset_ms(&s.age);
            let ts = SessionTimestamp(now.saturating_sub(offset));
            let checkout = checkout_summary(workspace, &s.branch, (i + 1) as u128);
            let (status, working_since, monitoring_since, settled_at) = match s.activity {
                SessionActivity::Working => (SessionStatus::Active, Some(ts), None, None),
                SessionActivity::Monitoring => (SessionStatus::Idle, None, Some(ts), None),
                SessionActivity::Idle => (SessionStatus::Idle, None, None, None),
                SessionActivity::Settled => (SessionStatus::Idle, None, None, Some(ts)),
            };
            SessionListItem::Readable(Box::new(SessionSummary {
                checkout_state: Some(checkout.clone()),
                session: Session {
                    pending_move: None,
                    checkout: Some(checkout.association),
                    context_fill: Some(ContextFill {
                        occupied_tokens: 46_200,
                        capacity_tokens: Some(200_000),
                    }),
                    prompt_cache: None,
                    id: s.session_id,
                    execution_directory: ExecutionDirectory {
                        path: workspace.to_owned(),
                    },
                    workspace: Workspace::directory(workspace.to_owned()),
                    agent_selection: Some(AgentSelection {
                        provider: ProviderId::new("claude"),
                        model: ModelId::new("claude-sonnet-4-6"),
                        options: Vec::new(),
                    }),
                    agent_selection_availability: ModelAvailability::Available,
                    approval_posture: None,
                    status,
                    working_since,
                    monitoring_since,
                    parent: None,
                    remote_parent: None,
                },
                title: s.title.clone(),
                title_pending: false,
                icon: icons.get(i).and_then(|x| *x).map(str::to_owned),
                settled_at,
                standing_inputs: SessionStandingInputs::default(),
                total_usage: None,
                own_cost: None,
                created_at: SessionTimestamp(now.saturating_sub(offset + 300_000)),
                updated_at: ts,
            }))
        })
        .collect()
}

fn build_active_snapshot(proto: &ProtoState, workspace: &Path) -> SessionSnapshot {
    let now = now_ms();
    let sess: &SidebarSession = proto.active_session();
    let checkout = checkout_summary(workspace, &sess.branch, (proto.active_session_idx + 1) as u128);

    let prompt1_id = PromptId::new();
    let turn1_id = TurnId::new();
    let user_msg_id = MessageId::new();
    let cmd_act_id = ActivityId::new();
    let asst_msg_id = MessageId::new();

    let holding_pr = proto
        .linked_prs
        .iter()
        .find(|p| p.watch.active && p.watch.holding);
    let monitoring_since = holding_pr.map(|_| SessionTimestamp(now.saturating_sub(120_000)));
    let watches = holding_pr
        .map(|pr| {
            vec![WatchSummary {
                description: format!(
                    "Pull request #{} (until: {})",
                    pr.number,
                    pr.watch.until.label()
                ),
                started_at: SessionTimestamp(now.saturating_sub(120_000)),
            }]
        })
        .unwrap_or_default();

    let mut assistant_md = String::from(
        "Updated the TUI sidebar row formatter and header layout to show compact pull request status across **Detailed**, **Balanced**, and **Compact** densities without crowding session titles.\n\n\
        ### What changed\n\
        - `src/tui/sidebar.rs`: renders `#142`, check glyph, and holding vs quiet watch indicator beside checkout state.\n\
        - `src/tui/render.rs`: fits the conditional Links pill and smart git action chip beside the branch without colliding with the centered title.\n\
        - `crates/shaman-client-model/src/pr.rs`: shared state machine for stacked git actions and PR checkout.",
    );
    if let Some(ref busy) = proto.busy_sibling_session {
        assistant_md.push_str(&format!(
            "\n\n> **Shared worktree note**: \"{busy}\" is currently working in this checkout, so `commit` and `feature_branch` are paused until it settles (`push` and `create_pr` remain available)."
        ));
    }

    let prompt = Prompt {
        id: prompt1_id,
        text: "Wire up compact PR status badges in the sidebar and watch PR #142 until checks settle."
            .to_owned(),
        delivery: PromptDelivery::Steer,
        admission_order: PromptOrder::INITIAL,
        status: PromptStatus::Delivered,
        withdrawal: None,
        taken: None,
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
        refused_in: None,
    };

    let turn = Turn {
        id: turn1_id,
        prompt_id: Some(prompt1_id),
        compaction_requested: None,
        agent: None,
        status: TurnStatus::Completed,
        started_at: Some(SessionTimestamp(now.saturating_sub(240_000))),
        settled_at: Some(SessionTimestamp(now.saturating_sub(120_000))),
        last_output_at: Some(SessionTimestamp(now.saturating_sub(120_000))),
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    };

    let user_msg = Message {
        id: user_msg_id,
        turn_id: turn1_id,
        role: MessageRole::User,
        status: MessageStatus::Completed,
        content: prompt.text.clone(),
        pictures: Vec::new(),
        truncated: false,
        model: None,
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
    };

    let cmd_activity = Activity::Command {
        id: cmd_act_id,
        turn_id: turn1_id,
        status: ActivityStatus::Completed,
        command: "cargo clippy --all-targets -- -D warnings && cargo nextest run -p shaman-client-model".to_owned(),
        cwd: Some(workspace.to_owned()),
        output: "    Finished `dev` profile in 4.21s\n     Summary [   1.842s] 42 tests run: 42 passed, 0 skipped\n".to_owned(),
        output_truncated: false,
        exit_status: Some(0),
        read: None,
    };

    let asst_msg = Message {
        id: asst_msg_id,
        turn_id: turn1_id,
        role: MessageRole::Agent,
        status: MessageStatus::Completed,
        content: assistant_md,
        pictures: Vec::new(),
        truncated: false,
        model: None,
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        author: None,
    };

    SessionSnapshot {
        title: sess.title.clone(),
        title_pending: false,
        icon: Some("git-pull-request".to_owned()),
        session: Session {
            pending_move: None,
            checkout: Some(checkout.association),
            context_fill: Some(ContextFill {
                occupied_tokens: 46_200,
                capacity_tokens: Some(200_000),
            }),
            prompt_cache: None,
            id: sess.session_id,
            execution_directory: ExecutionDirectory {
                path: workspace.to_owned(),
            },
            workspace: Workspace::directory(workspace.to_owned()),
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("claude-sonnet-4-6"),
                options: Vec::new(),
            }),
            agent_selection_availability: ModelAvailability::Available,
            approval_posture: None,
            status: SessionStatus::Idle,
            working_since: None,
            monitoring_since,
            parent: None,
            remote_parent: None,
        },
        revision: SessionRevision(proto.tick as u64 + 1),
        prompts: vec![prompt],
        turns: vec![turn],
        messages: vec![user_msg, asst_msg],
        activities: vec![cmd_activity],
        transcript: vec![
            TranscriptItem::Message {
                message_id: user_msg_id,
            },
            TranscriptItem::Activity {
                activity_id: cmd_act_id,
            },
            TranscriptItem::Message {
                message_id: asst_msg_id,
            },
        ],
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(0),
        watches,
        waiting_on_subagents: None,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        queued_delegations: 0,
        attachments: Vec::new(),
    }
}

fn build_subagent_tree(proto: &ProtoState, workspace: &Path) -> SubagentTreeSnapshot {
    let now = now_ms();
    let sess = proto.active_session();
    let sa1_id = SessionId::from_uuid(uuid::Uuid::from_u128(
        0x1063_5000_0000_0000_0000_0000_0000_0001,
    ));
    let sa2_id = SessionId::from_uuid(uuid::Uuid::from_u128(
        0x1063_5000_0000_0000_0000_0000_0000_0002,
    ));

    SubagentTreeSnapshot {
        revision: SubagentTreeRevision(1),
        top_level: SubagentTreeTopLevel {
            session_id: sess.session_id,
            title: sess.title.clone(),
            title_pending: false,
            working_since: None,
            monitoring_since: proto
                .is_holding_monitoring()
                .then(|| SessionTimestamp(now.saturating_sub(120_000))),
            status: Some(ActivityStatus::Completed),
            worked_ms: Some(48_000),
            own_working_since: None,
            needs_intervention: false,
            waiting: Default::default(),
            remote_parent: None,
            workspace_path: workspace.to_owned(),
            workspace_icon: Some("folder".to_owned()),
            provider: Some(ProviderId::new("claude")),
            model: Some(ModelId::new("claude-sonnet-4-6")),
        },
        subagents: vec![
            SubagentTreeEntry {
                session_id: sa1_id,
                origin: None,
                origin_fingerprint: None,
                unanswered: false,
                parent_session_id: sess.session_id,
                parent_origin: None,
                spawn_order: 0,
                name: "Codebase researcher".to_owned(),
                title: "Inspect sidebar.rs and render_session_header".to_owned(),
                model: Some(ModelId::new("claude-sonnet-4-6")),
                status: ActivityStatus::Completed,
                worked_ms: Some(42_000),
                working_since: None,
                monitoring_since: None,
                needs_intervention: false,
                waiting: Default::default(),
                workspace_path: workspace.to_owned(),
                workspace_icon: Some("folder".to_owned()),
                brokered: true,
                provider: Some(ProviderId::new("claude")),
                queued_delegations: 0,
            },
            SubagentTreeEntry {
                session_id: sa2_id,
                origin: None,
                origin_fingerprint: None,
                unanswered: false,
                parent_session_id: sess.session_id,
                parent_origin: None,
                spawn_order: 1,
                name: "Wire verifier".to_owned(),
                title: "Check pairing-wire.json additive schema".to_owned(),
                model: Some(ModelId::new("gpt-5.4")),
                status: ActivityStatus::Active,
                worked_ms: Some(18_000),
                working_since: Some(SessionTimestamp(now.saturating_sub(18_000))),
                monitoring_since: None,
                needs_intervention: false,
                waiting: Default::default(),
                workspace_path: workspace.to_owned(),
                workspace_icon: Some("folder".to_owned()),
                brokered: true,
                provider: Some(ProviderId::new("codex")),
                queued_delegations: 0,
            },
        ],
    }
}

fn default_config_root() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("shaman"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("shaman"))
}

pub(super) fn build_host_application(proto: &ProtoState) -> (Application, PathBuf) {
    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/Users/jake/Projects/shaman"));
    let mut facts = TerminalFacts::unprobed(true);
    facts.truecolor = true;

    let mut app = Application::new(&workspace, facts);
    if let Some(root) = default_config_root() {
        app = app.with_config_root(root);
    }

    let instance_id = uuid::Uuid::from_u128(0x1063_F000_0000_0000_0000_0000_0000_0001);
    let health = Health::new(
        ServerIdentity {
            instance_id,
            pid: std::process::id(),
            protocol_version: crate::protocol::PROTOCOL_VERSION,
            build_identity: "shaman@prototype-pr".to_owned(),
        },
        LifecycleState::Ready,
    )
    .with_onboarded(true);

    let _ = app.handle_event(ApplicationEvent::Managed(ManagedEvent::Connected(health)));

    let model_catalog = ModelCatalog {
        providers: vec![ProviderModelCatalog {
            provider: ProviderId::new("claude"),
            display_name: "Claude".to_owned(),
            models: vec![ModelDescriptor {
                provider: ProviderId::new("claude"),
                id: ModelId::new("claude-sonnet-4-6"),
                display_name: "Sonnet 4.6".to_owned(),
                description: String::new(),
                is_default: true,
                availability: ModelAvailability::Available,
                options: Vec::new(),
                details: Default::default(),
            }],
            status: ProviderCatalogStatus::Fresh,
            approval_posture: None,
            kind: Some(ProviderKind::Native),
            capabilities: None,
        }],
    };
    let _ = app.handle_event(ApplicationEvent::Managed(ManagedEvent::ModelCatalog(
        model_catalog,
    )));

    // Configure Sidebar + Aside visible + icons enabled so the real Shaman frame shines.
    let mut effective = EffectiveSettings::default();
    effective.sidebar = SidebarSettings {
        initial_visibility: SidebarVisibility::Shown,
        ..SidebarSettings::default()
    };
    effective.aside = AsideSettings {
        initial_visibility: AsideVisibility::Shown,
        ..AsideSettings::default()
    };
    effective.appearance = AppearanceSettings {
        show_icons: true,
        ..AppearanceSettings::default()
    };
    // Preserve user's real configured theme from disk if present.
    if let Some(root) = default_config_root() {
        let config_file = root.join("shaman.jsonc");
        if let Ok(raw) = std::fs::read_to_string(&config_file) {
            for line in raw.lines() {
                if let Some(rest) = line.split("\"theme\"").nth(1)
                    && let Some(val) = rest.split('"').nth(1)
                    && !val.is_empty()
                {
                    effective.appearance.theme = val.to_owned();
                }
            }
        }
    }

    let transition = app
        .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
            SettingsSnapshot {
                settings: effective,
                pinned: Default::default(),
                diagnostics: Vec::new(),
            },
        )))
        .ok();

    let sessions = build_session_list(proto, &workspace);
    if let Some(ApplicationTransition::ListSessions(request)) = transition {
        let _ = app.handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: sessions.clone(),
        });
    }

    sync_host_application(&mut app, proto, &workspace);
    (app, workspace)
}

pub(super) fn sync_host_application(app: &mut Application, proto: &ProtoState, workspace: &Path) {
    let checkout_states: Vec<CheckoutSummary> = proto
        .sessions
        .iter()
        .enumerate()
        .map(|(i, s)| checkout_summary(workspace, &s.branch, (i + 1) as u128))
        .collect();
    let session_ids: Vec<SessionId> = proto.sessions.iter().map(|s| s.session_id).collect();
    let mut workspace_paths = WorkspacePaths::default();
    workspace_paths.home = std::env::var("HOME").ok();

    let _ = app.handle_event(ApplicationEvent::Managed(
        ManagedEvent::SessionCatalogReconciled(SessionCatalogSnapshot {
            workspace_paths,
            revision: SessionCatalogRevision(proto.tick as u64 + 1),
            session_ids,
            checkout_states,
        }),
    ));

    let sessions = build_session_list(proto, workspace);
    // Refresh the real Sidebar listing directly via a fresh ListSessions transition if needed,
    // or hydrate through the catalog.
    let active_snapshot = build_active_snapshot(proto, workspace);
    let active_id = active_snapshot.session.id;
    let _ = app.handle_event(ApplicationEvent::SessionAttached(active_snapshot));
    let _ = app.handle_event(ApplicationEvent::SubagentTree {
        through: SessionReference::new(Outlook::Local, active_id),
        event: SubagentTreeEvent::Snapshot(build_subagent_tree(proto, workspace)),
    });

    // Ensure the sidebar has the updated session statuses (Monitoring / Working / Idle / Settled).
    app.replace_sidebar_sessions_for_prototype(sessions);
}
